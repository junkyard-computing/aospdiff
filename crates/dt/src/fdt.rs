//! Pure-Rust flattened-FDT (`.dtb`) reader.
//!
//! Reading a flattened device tree is trivial and owning it is what makes label fallback and diffs
//! golden-file testable — so this is in-tree, not a libfdt binding. It parses the structure block
//! into a node tree, then derives the two maps the rest of `dt` needs: phandle→node-path (from
//! each node's `phandle`/`linux,phandle` cell) and the `__symbols__` label→path table that renders
//! `0x1dd`→`gpa9`. A missing `__symbols__` node is *reported* ([`Fdt::has_symbols`]), never papered
//! over — without it, refs can only fall back to paths and the caller must say so.

use anyhow::{Context, Result, anyhow, bail};
use std::collections::BTreeMap;

/// The flattened-device-tree magic, big-endian, at the start of every `.dtb`/overlay blob.
pub const FDT_MAGIC: u32 = 0xd00d_feed;
const FDT_BEGIN_NODE: u32 = 0x1;
const FDT_END_NODE: u32 = 0x2;
const FDT_PROP: u32 = 0x3;
const FDT_NOP: u32 = 0x4;
const FDT_END: u32 = 0x9;

/// One property: a name and its raw big-endian bytes (decoded on demand).
#[derive(Debug, Clone)]
pub struct Prop {
    pub name: String,
    pub value: Vec<u8>,
}

impl Prop {
    /// Interpret the value as a list of big-endian u32 cells (`reg`, `clocks`, phandles, …).
    /// Returns `None` if the byte length isn't a multiple of 4.
    pub fn as_cells(&self) -> Option<Vec<u32>> {
        if !self.value.len().is_multiple_of(4) {
            return None;
        }
        Some(
            self.value
                .chunks_exact(4)
                .map(|c| u32::from_be_bytes([c[0], c[1], c[2], c[3]]))
                .collect(),
        )
    }

    /// Interpret the value as a single big-endian u32 (`phandle`, `#clock-cells`, …).
    pub fn as_u32(&self) -> Option<u32> {
        match self.as_cells()?.as_slice() {
            [v] => Some(*v),
            _ => None,
        }
    }

    /// Interpret the value as a NUL-terminated string (`compatible`, a `__symbols__` path, …).
    pub fn as_str(&self) -> Option<&str> {
        let end = self.value.iter().position(|&b| b == 0)?;
        std::str::from_utf8(&self.value[..end]).ok()
    }

    /// Interpret the value as a NUL-separated string list (`compatible`, `clock-names`, …).
    pub fn as_str_list(&self) -> Option<Vec<&str>> {
        if self.value.is_empty() {
            return Some(Vec::new());
        }
        // Must end with a NUL to be a well-formed stringlist.
        if *self.value.last().unwrap() != 0 {
            return None;
        }
        self.value[..self.value.len() - 1]
            .split(|&b| b == 0)
            .map(|s| std::str::from_utf8(s).ok())
            .collect()
    }
}

/// A node in the tree: its name (`hsi2c@10d60000`, `""` for root), properties, and children.
#[derive(Debug, Clone)]
pub struct Node {
    pub name: String,
    pub props: Vec<Prop>,
    pub children: Vec<Node>,
}

impl Node {
    /// The named property, if present.
    pub fn prop(&self, name: &str) -> Option<&Prop> {
        self.props.iter().find(|p| p.name == name)
    }

    /// This node's phandle, from `phandle` or the legacy `linux,phandle`.
    pub fn phandle(&self) -> Option<u32> {
        self.prop("phandle")
            .or_else(|| self.prop("linux,phandle"))
            .and_then(Prop::as_u32)
    }

    /// The base address from `reg`'s first `#address-cells` words. `addr_cells` is the parent's
    /// `#address-cells` (1 or 2); other widths aren't meaningful for matching and return `None`.
    pub fn reg_base(&self, addr_cells: u32) -> Option<u64> {
        let cells = self.prop("reg")?.as_cells()?;
        match addr_cells {
            1 => cells.first().map(|&w| w as u64),
            2 => match cells.as_slice() {
                [hi, lo, ..] => Some(((*hi as u64) << 32) | (*lo as u64)),
                _ => None,
            },
            _ => None,
        }
    }
}

/// A parsed flattened device tree, plus the derived lookup maps.
#[derive(Debug, Clone)]
pub struct Fdt {
    pub root: Node,
    /// phandle → absolute node path, for resolving `<&ref>`/`<0xNN>`.
    phandles: BTreeMap<u32, String>,
    /// `__symbols__` label → absolute path, present only when the blob was built with `dtc -@`.
    symbols: Option<BTreeMap<String, String>>,
}

impl Fdt {
    /// Parse a flattened device tree from raw `.dtb` bytes.
    pub fn parse(blob: &[u8]) -> Result<Fdt> {
        let hdr = Header::parse(blob)?;
        let root = parse_struct_block(blob, &hdr)?;

        let mut phandles = BTreeMap::new();
        collect_phandles(&root, "", &mut phandles);

        let symbols = extract_symbols(&root);

        Ok(Fdt {
            root,
            phandles,
            symbols,
        })
    }

    /// Whether the blob carries a `__symbols__` node (built with `dtc -@`). When false, refs can
    /// only render as paths and output must be annotated accordingly.
    pub fn has_symbols(&self) -> bool {
        self.symbols.is_some()
    }

    /// The absolute path of the node owning `phandle`, if any.
    pub fn path_for_phandle(&self, phandle: u32) -> Option<&str> {
        self.phandles.get(&phandle).map(String::as_str)
    }

    /// The label for an absolute node `path`, via `__symbols__` (reverse lookup). `None` when
    /// symbols are absent or no label points at this path.
    pub fn label_for_path(&self, path: &str) -> Option<&str> {
        let syms = self.symbols.as_ref()?;
        syms.iter()
            .find(|(_, p)| p.as_str() == path)
            .map(|(label, _)| label.as_str())
    }

    /// The absolute path a `__symbols__` label points at, if symbols are present.
    pub fn path_for_label(&self, label: &str) -> Option<&str> {
        self.symbols.as_ref()?.get(label).map(String::as_str)
    }

    /// Find a node by absolute path (`/soc/hsi2c@10d60000`; `/` is the root).
    pub fn node_at(&self, path: &str) -> Option<&Node> {
        let path = path.trim_end_matches('/');
        if path.is_empty() {
            return Some(&self.root);
        }
        let mut node = &self.root;
        for seg in path.trim_start_matches('/').split('/') {
            node = node.children.iter().find(|c| c.name == seg)?;
        }
        Some(node)
    }

    /// Walk every node, yielding `(absolute_path, node)` in depth-first order. The root is `/`.
    pub fn walk(&self) -> Vec<(String, &Node)> {
        let mut out = Vec::new();
        walk_into(&self.root, "", &mut out);
        out
    }

    /// Every node that has a `reg`, paired with the base address governed by its *parent's*
    /// `#address-cells`. This is the keyed entity set `dt node` matches on — the physical address
    /// is stable across AOSP/mainline where compatibles and unit-addresses drift.
    pub fn nodes_with_reg(&self) -> Vec<RegNode<'_>> {
        let mut out = Vec::new();
        // The root governs its children's reg with its own #address-cells (default for this SoC).
        let root_child_cells = self
            .root
            .prop("#address-cells")
            .and_then(Prop::as_u32)
            .unwrap_or(DEFAULT_ADDR_CELLS);
        for child in &self.root.children {
            collect_reg(child, "", root_child_cells, &mut out);
        }
        out
    }
}

/// The default `#address-cells` when a parent doesn't specify one. The gs201 family uses 2, and
/// the DT spec's own default is 2 as well.
const DEFAULT_ADDR_CELLS: u32 = 2;

/// A node carrying a `reg`, with its decoded base address and absolute path.
#[derive(Debug, Clone)]
pub struct RegNode<'a> {
    pub path: String,
    pub node: &'a Node,
    pub reg_base: u64,
}

/// Collect `reg`-bearing nodes. `addr_cells` is the count governing *this* node's reg (its
/// parent's `#address-cells`); children are governed by this node's own `#address-cells`.
fn collect_reg<'a>(node: &'a Node, parent_path: &str, addr_cells: u32, out: &mut Vec<RegNode<'a>>) {
    let path = join_path(parent_path, &node.name);
    if let Some(reg_base) = node.reg_base(addr_cells) {
        out.push(RegNode {
            path: path.clone(),
            node,
            reg_base,
        });
    }
    let child_cells = node
        .prop("#address-cells")
        .and_then(Prop::as_u32)
        .unwrap_or(DEFAULT_ADDR_CELLS);
    for child in &node.children {
        collect_reg(child, &path, child_cells, out);
    }
}

/// If `blob` begins with a valid FDT header, return its declared `totalsize` (used to walk a
/// multi-blob `dtbo.img`). `None` if the magic is wrong or the blob is too short to hold a header.
pub fn fdt_total_size(blob: &[u8]) -> Option<usize> {
    if blob.len() < 8 {
        return None;
    }
    let magic = u32::from_be_bytes([blob[0], blob[1], blob[2], blob[3]]);
    if magic != FDT_MAGIC {
        return None;
    }
    Some(u32::from_be_bytes([blob[4], blob[5], blob[6], blob[7]]) as usize)
}

/// The 40-byte FDT header (the fields we use).
struct Header {
    off_dt_struct: usize,
    size_dt_struct: usize,
    off_dt_strings: usize,
    size_dt_strings: usize,
}

impl Header {
    fn parse(blob: &[u8]) -> Result<Header> {
        // Header layout (10 big-endian u32s): magic, totalsize, off_dt_struct, off_dt_strings,
        // off_mem_rsvmap, version, last_comp_version, boot_cpuid_phys, size_dt_strings,
        // size_dt_struct.
        if blob.len() < 40 {
            bail!(
                "not a dtb: shorter than a 40-byte FDT header ({} bytes)",
                blob.len()
            );
        }
        let w = |off: usize| {
            u32::from_be_bytes([blob[off], blob[off + 1], blob[off + 2], blob[off + 3]])
        };
        let magic = w(0);
        if magic != FDT_MAGIC {
            bail!("not a dtb: bad magic {magic:#010x} (expected {FDT_MAGIC:#010x})");
        }
        let totalsize = w(4) as usize;
        if totalsize > blob.len() {
            bail!(
                "truncated dtb: header totalsize {totalsize} exceeds {} bytes",
                blob.len()
            );
        }
        Ok(Header {
            off_dt_struct: w(8) as usize,
            off_dt_strings: w(12) as usize,
            size_dt_strings: w(32) as usize,
            size_dt_struct: w(36) as usize,
        })
    }
}

/// Read a NUL-terminated string from `block` starting at `off`.
fn cstr_at(block: &[u8], off: usize) -> Result<&str> {
    let rest = block
        .get(off..)
        .ok_or_else(|| anyhow!("string offset {off} out of range"))?;
    let end = rest
        .iter()
        .position(|&b| b == 0)
        .ok_or_else(|| anyhow!("unterminated string at {off}"))?;
    std::str::from_utf8(&rest[..end]).context("non-utf8 string in dtb")
}

fn parse_struct_block(blob: &[u8], hdr: &Header) -> Result<Node> {
    let struct_end = (hdr.off_dt_struct + hdr.size_dt_struct).min(blob.len());
    let structs = blob
        .get(hdr.off_dt_struct..struct_end)
        .ok_or_else(|| anyhow!("struct block out of range"))?;
    let strings = blob
        .get(hdr.off_dt_strings..hdr.off_dt_strings + hdr.size_dt_strings)
        .ok_or_else(|| anyhow!("strings block out of range"))?;

    let mut p = Parser {
        structs,
        strings,
        pos: 0,
    };

    // The struct block opens with the root BEGIN_NODE (after any NOPs).
    loop {
        match p.read_token()? {
            FDT_BEGIN_NODE => return p.parse_node(),
            FDT_NOP => continue,
            t => bail!("expected root node, got token {t:#x}"),
        }
    }
}

struct Parser<'a> {
    structs: &'a [u8],
    strings: &'a [u8],
    pos: usize,
}

impl Parser<'_> {
    fn read_u32(&mut self) -> Result<u32> {
        let b = self
            .structs
            .get(self.pos..self.pos + 4)
            .ok_or_else(|| anyhow!("struct block truncated at {}", self.pos))?;
        self.pos += 4;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_token(&mut self) -> Result<u32> {
        self.read_u32()
    }

    /// Read a NUL-terminated string from the struct block, advancing past it and its 4-byte pad.
    fn read_struct_cstr(&mut self) -> Result<String> {
        let rest = &self.structs[self.pos..];
        let end = rest
            .iter()
            .position(|&b| b == 0)
            .ok_or_else(|| anyhow!("unterminated node name at {}", self.pos))?;
        let s = std::str::from_utf8(&rest[..end])
            .context("non-utf8 node name")?
            .to_string();
        self.pos += end + 1; // past the NUL
        self.align();
        Ok(s)
    }

    fn align(&mut self) {
        self.pos = self.pos.next_multiple_of(4);
    }

    /// Parse one node, assuming the BEGIN_NODE token was just consumed.
    fn parse_node(&mut self) -> Result<Node> {
        let name = self.read_struct_cstr()?;
        let mut props = Vec::new();
        let mut children = Vec::new();

        loop {
            match self.read_token()? {
                FDT_PROP => {
                    let len = self.read_u32()? as usize;
                    let nameoff = self.read_u32()? as usize;
                    let value = self
                        .structs
                        .get(self.pos..self.pos + len)
                        .ok_or_else(|| anyhow!("prop value truncated at {}", self.pos))?
                        .to_vec();
                    self.pos += len;
                    self.align();
                    let name = cstr_at(self.strings, nameoff)?.to_string();
                    props.push(Prop { name, value });
                }
                FDT_BEGIN_NODE => children.push(self.parse_node()?),
                FDT_END_NODE => break,
                FDT_NOP => continue,
                FDT_END => bail!("unexpected FDT_END inside node {name:?}"),
                t => bail!("unknown struct token {t:#x} in node {name:?}"),
            }
        }

        Ok(Node {
            name,
            props,
            children,
        })
    }
}

/// Collect phandle → path for every node carrying a phandle.
fn collect_phandles(node: &Node, parent_path: &str, out: &mut BTreeMap<u32, String>) {
    let path = join_path(parent_path, &node.name);
    if let Some(ph) = node.phandle() {
        out.insert(ph, path.clone());
    }
    for child in &node.children {
        collect_phandles(child, &path, out);
    }
}

/// Pull the `__symbols__` node's props into a label→path map, if it exists.
fn extract_symbols(root: &Node) -> Option<BTreeMap<String, String>> {
    let sym = root.children.iter().find(|c| c.name == "__symbols__")?;
    let mut map = BTreeMap::new();
    for p in &sym.props {
        if let Some(path) = p.as_str() {
            map.insert(p.name.clone(), path.to_string());
        }
    }
    Some(map)
}

fn walk_into<'a>(node: &'a Node, parent_path: &str, out: &mut Vec<(String, &'a Node)>) {
    let path = join_path(parent_path, &node.name);
    let display = if path.is_empty() {
        "/".to_string()
    } else {
        path.clone()
    };
    out.push((display, node));
    for child in &node.children {
        walk_into(child, &path, out);
    }
}

/// Join a parent path and a node name into an absolute path. The root's name is `""`.
fn join_path(parent: &str, name: &str) -> String {
    if name.is_empty() {
        String::new() // root
    } else {
        format!("{parent}/{name}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &[u8] = include_bytes!("../tests/fixtures/aosp-base.dtb");
    const NO_SYMBOLS: &[u8] = include_bytes!("../tests/fixtures/no-symbols.dtb");

    fn base() -> Fdt {
        Fdt::parse(BASE).expect("aosp-base.dtb parses")
    }

    #[test]
    fn rejects_non_dtb() {
        assert!(Fdt::parse(b"not a dtb at all").is_err());
        let mut bad = BASE.to_vec();
        bad[0] = 0xff; // corrupt the magic
        assert!(Fdt::parse(&bad).is_err());
    }

    #[test]
    fn walks_nodes_and_finds_by_path() {
        let fdt = base();
        let hsi2c = fdt
            .node_at("/soc/hsi2c@10d60000")
            .expect("hsi2c node found by path");
        assert_eq!(hsi2c.name, "hsi2c@10d60000");
        // It has the child max77759 node.
        assert!(hsi2c.children.iter().any(|c| c.name == "max77759@66"));
        // The walk reaches the deeply nested gpio node.
        let paths: Vec<_> = fdt.walk().into_iter().map(|(p, _)| p).collect();
        assert!(paths.contains(&"/".to_string()));
        assert!(paths.contains(&"/soc/hsi2c@10d60000/max77759@66/max77759-gpio".to_string()));
    }

    #[test]
    fn decodes_property_shapes() {
        let fdt = base();
        let hsi2c = fdt.node_at("/soc/hsi2c@10d60000").unwrap();

        // reg base (parent #address-cells = 2) is the physical address used as the match key.
        assert_eq!(hsi2c.reg_base(2), Some(0x10d6_0000));

        // clocks is a cell list: <&cmu 6>, <&cmu 7> -> [phandle,6,phandle,7].
        let clocks = hsi2c.prop("clocks").unwrap().as_cells().unwrap();
        assert_eq!(clocks.len(), 4);
        assert_eq!(clocks[1], 6);
        assert_eq!(clocks[3], 7);

        // clock-names is a stringlist.
        assert_eq!(
            hsi2c.prop("clock-names").unwrap().as_str_list().unwrap(),
            vec!["pclk", "ipclk"]
        );

        // compatible is a stringlist; first entry via as_str.
        assert_eq!(
            hsi2c.prop("compatible").unwrap().as_str(),
            Some("google,gs201-hsi2c")
        );
    }

    #[test]
    fn builds_phandle_map() {
        let fdt = base();
        // gpa9's phandle resolves back to its path.
        let gpa9 = fdt.node_at("/soc/gpio@10d10000").unwrap();
        let ph = gpa9.phandle().expect("gpa9 has a phandle");
        assert_eq!(fdt.path_for_phandle(ph), Some("/soc/gpio@10d10000"));
    }

    #[test]
    fn builds_symbols_map_both_directions() {
        let fdt = base();
        assert!(fdt.has_symbols());
        // label -> path
        assert_eq!(fdt.path_for_label("hsi2c_13"), Some("/soc/hsi2c@10d60000"));
        assert_eq!(fdt.path_for_label("gpa9"), Some("/soc/gpio@10d10000"));
        // path -> label (reverse)
        assert_eq!(fdt.label_for_path("/soc/gpio@10d10000"), Some("gpa9"));
    }

    #[test]
    fn flags_absent_symbols() {
        // Same tree built without `dtc -@`: no __symbols__, so has_symbols is false and label
        // lookups return None rather than guessing.
        let fdt = Fdt::parse(NO_SYMBOLS).expect("no-symbols.dtb parses");
        assert!(!fdt.has_symbols());
        assert_eq!(fdt.path_for_label("gpa9"), None);
        assert_eq!(fdt.label_for_path("/soc/gpio@10d10000"), None);
        // phandles still resolve — those live on the nodes, not in __symbols__.
        let gpa9 = fdt.node_at("/soc/gpio@10d10000").unwrap();
        let ph = gpa9.phandle().unwrap();
        assert_eq!(fdt.path_for_phandle(ph), Some("/soc/gpio@10d10000"));
    }
}
