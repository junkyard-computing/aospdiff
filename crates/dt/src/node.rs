//! `dt node <selector>` — the heart: select the same node on both sides and diff its properties
//! with every phandle resolved to a name.
//!
//! Match is by **reg base address** (compatibles and unit-addresses drift between AOSP and
//! mainline; the physical address doesn't), with path / compatible fallbacks. Each property is
//! rendered to a display-ready value through the resolver and the bundled bindings — so
//! `interrupt-parent` reads `gic` on both sides (equal) even though the underlying phandle numbers
//! differ, and `clocks` carries the clockmap's `NeedsReview` where AOSP uses the big controller.
//! The result is a [`DiffReport`]: the to-do list of what mainline is missing.

use crate::clockmap;
use crate::fdt::{Fdt, Node, Prop};
use crate::resolve::DtResolver;
use crate::specifier::{decode_gpios, decode_interrupts};
use anyhow::{Result, anyhow, bail};
use differ_core::diff::{Field, diff_fields};
use differ_core::render::DiffReport;
use differ_core::verdict::Verdict;
use std::collections::BTreeMap;

/// A selected node plus its absolute path.
pub struct Selected<'a> {
    pub path: String,
    pub node: &'a Node,
}

/// Select a node by `selector`, accepted as an absolute path (`/soc/hsi2c@10d60000`), a unit name
/// or bare reg (`hsi2c@10d60000`, `0x10d60000`, `10d60000` → matched by reg base), or a
/// `compatible` string. Reg is the robust key; the others are conveniences.
pub fn select<'a>(fdt: &'a Fdt, selector: &str) -> Result<Selected<'a>> {
    // Absolute path.
    if selector.starts_with('/') {
        let node = fdt
            .node_at(selector)
            .ok_or_else(|| anyhow!("no node at path {selector}"))?;
        return Ok(Selected {
            path: selector.to_string(),
            node,
        });
    }

    // Unit name (`name@addr`) or bare reg → match by reg base.
    if let Some(reg) = selector_reg(selector) {
        let mut hits = fdt
            .nodes_with_reg()
            .into_iter()
            .filter(|r| r.reg_base == reg);
        let first = hits.next().ok_or_else(|| {
            anyhow!("no node with reg base {reg:#x} (from selector {selector:?})")
        })?;
        if hits.next().is_some() {
            bail!("multiple nodes share reg base {reg:#x}; select by path instead");
        }
        return Ok(Selected {
            path: first.path,
            node: first.node,
        });
    }

    // Otherwise treat it as a compatible string.
    let mut matches = fdt.walk().into_iter().filter(|(_, n)| {
        n.prop("compatible")
            .and_then(Prop::as_str_list)
            .is_some_and(|list| list.contains(&selector))
    });
    let first = matches.next().ok_or_else(|| {
        anyhow!("no node matched selector {selector:?} (tried path, reg, compatible)")
    })?;
    if matches.next().is_some() {
        bail!("multiple nodes are compatible with {selector:?}; select by reg or path instead");
    }
    Ok(Selected {
        path: first.0,
        node: first.1,
    })
}

/// Extract a reg base from a selector that is a unit name (`hsi2c@10d60000`) or a bare hex/decimal
/// address (`0x10d60000`, `10d60000`). Returns `None` if it's neither (e.g. a compatible string).
fn selector_reg(selector: &str) -> Option<u64> {
    if let Some((_, addr)) = selector.split_once('@') {
        return u64::from_str_radix(addr.trim_start_matches("0x"), 16).ok();
    }
    if let Some(hex) = selector.strip_prefix("0x") {
        return u64::from_str_radix(hex, 16).ok();
    }
    // A bare token that is all hex digits is treated as a reg address (covers `10d60000`).
    if !selector.is_empty() && selector.bytes().all(|b| b.is_ascii_hexdigit()) {
        return u64::from_str_radix(selector, 16).ok();
    }
    None
}

/// Diff the node selected by `selector` across the AOSP (`aosp`) and mainline (`mainline`) trees,
/// producing the to-do-list report. The title is the AOSP node's name.
pub fn diff_node(aosp: &Fdt, mainline: &Fdt, selector: &str) -> Result<DiffReport> {
    let a = select(aosp, selector)?;
    let m = select(mainline, selector)?;

    let aosp_fields = NodeRenderer::new(aosp).fields(a.node);
    let mainline_fields = NodeRenderer::new(mainline).fields(m.node);

    let diffs = diff_fields(&aosp_fields, &mainline_fields);
    let mut report = DiffReport::new(a.node.name.clone(), diffs);

    // Annotate when either side lacks __symbols__, since some refs then render as paths.
    if !aosp.has_symbols() {
        report = report.with_note(
            "AOSP blob lacks __symbols__ (rebuild with `dtc -@`); some refs show as paths",
        );
    }
    if !mainline.has_symbols() {
        report = report.with_note(
            "mainline blob lacks __symbols__ (rebuild with `dtc -@`); some refs show as paths",
        );
    }
    Ok(report)
}

/// Renders a node's properties to display-ready, resolved [`Field`]s against one tree.
pub struct NodeRenderer<'a> {
    fdt: &'a Fdt,
    resolver: DtResolver<'a>,
    /// path → reg base, so a clock provider's base address is known for the clockmap.
    reg_by_path: BTreeMap<String, u64>,
}

impl<'a> NodeRenderer<'a> {
    pub fn new(fdt: &'a Fdt) -> NodeRenderer<'a> {
        let reg_by_path = fdt
            .nodes_with_reg()
            .into_iter()
            .map(|r| (r.path, r.reg_base))
            .collect();
        NodeRenderer {
            fdt,
            resolver: DtResolver::new(fdt),
            reg_by_path,
        }
    }

    /// Render every property of `node` to a resolved field. The node's own `phandle`/
    /// `linux,phandle` is skipped: it's a dtc-assigned internal number that differs between blobs
    /// for the same hardware, so diffing it is pure noise.
    pub fn fields(&self, node: &Node) -> Vec<Field> {
        node.props
            .iter()
            .filter(|p| !matches!(p.name.as_str(), "phandle" | "linux,phandle"))
            .map(|p| self.render(node, p))
            .collect()
    }

    fn render(&self, node: &Node, prop: &Prop) -> Field {
        let name = prop.name.as_str();
        match name {
            "clocks" => self.render_clocks(prop),
            "interrupts" | "interrupts-extended" => self.render_interrupts(node, prop),
            "interrupt-parent" => self.render_phandle_field(prop),
            "gpios" => self.render_gpios(node, prop, "gpios"),
            _ if name.ends_with("-gpios") => self.render_gpios(node, prop, name),
            _ if is_pinctrl_state(name) => self.render_pinctrl(prop),
            _ => Field::ok(name, render_generic(prop)),
        }
    }

    /// `clocks` = `<&provider id...>` groups; resolve the provider and classify each id against the
    /// clockmap so big-controller ids surface as `NeedsReview`.
    fn render_clocks(&self, prop: &Prop) -> Field {
        let Some(cells) = prop.as_cells() else {
            return Field::ok("clocks", render_generic(prop));
        };
        let mut parts = Vec::new();
        let mut verdict = Verdict::Ok;
        let mut i = 0;
        while i < cells.len() {
            let phandle = cells[i];
            let provider = self.resolver.resolve_phandle(phandle);
            let k = self
                .node_for_phandle(phandle)
                .and_then(|n| n.prop("#clock-cells").and_then(Prop::as_u32))
                .unwrap_or(1) as usize;
            let ids = cells.get(i + 1..i + 1 + k).unwrap_or(&[]);
            let id = ids.first().copied().unwrap_or(0);
            let provider_base = provider
                .path
                .as_ref()
                .and_then(|p| self.reg_by_path.get(p).copied());
            verdict = verdict.max(clockmap::classify_clock(
                &provider.display(),
                provider_base,
                id,
            ));
            let id_str = ids
                .iter()
                .map(|c| c.to_string())
                .collect::<Vec<_>>()
                .join(" ");
            parts.push(
                format!("{} {}", provider.display(), id_str)
                    .trim()
                    .to_string(),
            );
            i += 1 + k;
        }
        Field {
            name: "clocks".into(),
            value: parts.join(", "),
            verdict,
        }
    }

    fn render_interrupts(&self, node: &Node, prop: &Prop) -> Field {
        match decode_interrupts(self.fdt, node) {
            Ok(decoded) => Field::ok(
                &prop.name,
                decoded
                    .iter()
                    .map(|d| d.display())
                    .collect::<Vec<_>>()
                    .join(", "),
            ),
            // Decode failed (e.g. inherited interrupt-parent we don't follow yet): show raw, flag.
            Err(e) => Field {
                name: prop.name.clone(),
                value: render_generic(prop),
                verdict: Verdict::NeedsReview {
                    hint: format!("could not decode interrupts: {e}"),
                },
            },
        }
    }

    fn render_gpios(&self, node: &Node, prop: &Prop, name: &str) -> Field {
        match decode_gpios(self.fdt, node, name) {
            Ok(decoded) => Field::ok(
                name,
                decoded
                    .iter()
                    .map(|d| d.display())
                    .collect::<Vec<_>>()
                    .join(", "),
            ),
            Err(e) => Field {
                name: name.to_string(),
                value: render_generic(prop),
                verdict: Verdict::NeedsReview {
                    hint: format!("could not decode {name}: {e}"),
                },
            },
        }
    }

    /// A single-phandle field (`interrupt-parent`): resolve to a label, carrying its verdict.
    fn render_phandle_field(&self, prop: &Prop) -> Field {
        let Some(ph) = prop.as_u32() else {
            return Field::ok(&prop.name, render_generic(prop));
        };
        let r = self.resolver.resolve_phandle(ph);
        Field {
            name: prop.name.clone(),
            value: r.display(),
            verdict: r.verdict,
        }
    }

    /// `pinctrl-N` = phandle list of pin-group nodes. Resolve each to a label; flag a group that
    /// is a positional vendor pin bank (`samsung,pins`), which has no guaranteed mainline pinmux.
    fn render_pinctrl(&self, prop: &Prop) -> Field {
        let Some(cells) = prop.as_cells() else {
            return Field::ok(&prop.name, render_generic(prop));
        };
        let mut parts = Vec::new();
        let mut verdict = Verdict::Ok;
        for ph in cells {
            let r = self.resolver.resolve_phandle(ph);
            verdict = verdict.max(r.verdict.clone());
            if let Some(path) = &r.path
                && let Some(target) = self.fdt.node_at(path)
                && target.prop("samsung,pins").is_some()
            {
                verdict = verdict.max(Verdict::NeedsReview {
                    hint: format!(
                        "{} is a positional pin bank (samsung,pins); verify the mainline pinmux",
                        r.display()
                    ),
                });
            }
            parts.push(r.display());
        }
        Field {
            name: prop.name.clone(),
            value: parts.join(", "),
            verdict,
        }
    }

    fn node_for_phandle(&self, phandle: u32) -> Option<&Node> {
        self.fdt.node_at(self.fdt.path_for_phandle(phandle)?)
    }
}

/// Whether a property name is a pinctrl state (`pinctrl-0`, `pinctrl-1`, …).
fn is_pinctrl_state(name: &str) -> bool {
    name.strip_prefix("pinctrl-")
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// Render a property with no special handling: a string(list) if it looks like text, a boolean if
/// empty, else a hex cell list / byte dump.
fn render_generic(prop: &Prop) -> String {
    if prop.value.is_empty() {
        return "true".to_string(); // boolean property (present, no value)
    }
    if let Some(list) = string_list(prop) {
        return list.join(", ");
    }
    if let Some(cells) = prop.as_cells() {
        let hex = cells
            .iter()
            .map(|c| format!("{c:#x}"))
            .collect::<Vec<_>>()
            .join(" ");
        return format!("<{hex}>");
    }
    // Fallback: raw bytes.
    let bytes = prop
        .value
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join("");
    format!("[{bytes}]")
}

/// Treat the value as a printable NUL-terminated string list, the way `dtc` heuristically does:
/// non-empty, NUL-terminated, every byte printable ASCII or NUL.
fn string_list(prop: &Prop) -> Option<Vec<&str>> {
    let v = &prop.value;
    if v.is_empty() || *v.last().unwrap() != 0 {
        return None;
    }
    if !v.iter().all(|&b| b == 0 || (0x20..=0x7e).contains(&b)) {
        return None;
    }
    prop.as_str_list()
        .filter(|list| list.iter().all(|s| !s.is_empty()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use differ_core::diff::DeltaKind;

    const AOSP: &[u8] = include_bytes!("../tests/fixtures/aosp-base.dtb");
    const MAINLINE: &[u8] = include_bytes!("../tests/fixtures/mainline.dtb");

    fn fdt(b: &[u8]) -> Fdt {
        Fdt::parse(b).unwrap()
    }

    #[test]
    fn selects_by_unit_name_via_reg() {
        let f = fdt(AOSP);
        let sel = select(&f, "hsi2c@10d60000").unwrap();
        assert_eq!(sel.path, "/soc/hsi2c@10d60000");
    }

    #[test]
    fn selects_by_bare_reg_and_path_and_compatible() {
        let f = fdt(AOSP);
        assert_eq!(
            select(&f, "0x10d60000").unwrap().node.name,
            "hsi2c@10d60000"
        );
        assert_eq!(select(&f, "10d60000").unwrap().node.name, "hsi2c@10d60000");
        assert_eq!(
            select(&f, "/soc/gpio@10d10000").unwrap().node.name,
            "gpio@10d10000"
        );
        assert_eq!(
            select(&f, "maxim,max77759").unwrap().node.name,
            "max77759@66"
        );
    }

    #[test]
    fn unknown_selector_errors() {
        let f = fdt(AOSP);
        assert!(select(&f, "does,not-exist").is_err());
        assert!(select(&f, "0xdeadbeef").is_err());
    }

    /// The success criterion: `dt node hsi2c@10d60000` lists exactly what mainline needs.
    #[test]
    fn hsi2c_diff_is_the_mainline_todo() {
        let report = diff_node(&fdt(AOSP), &fdt(MAINLINE), "hsi2c@10d60000").unwrap();

        let missing: Vec<&str> = report
            .diffs
            .diffs
            .iter()
            .filter(|d| d.kind == DeltaKind::Missing)
            .map(|d| d.name.as_str())
            .collect();
        // Mainline lacks the vendor pin state and the USI/vendor clock prop.
        assert!(missing.contains(&"pinctrl-0"), "missing: {missing:?}");
        assert!(missing.contains(&"pinctrl-names"), "missing: {missing:?}");
        assert!(
            missing.contains(&"samsung,clk-from-cmu"),
            "missing: {missing:?}"
        );

        let changed: Vec<&str> = report
            .diffs
            .diffs
            .iter()
            .filter(|d| d.kind == DeltaKind::Changed)
            .map(|d| d.name.as_str())
            .collect();
        // The second clock + clock-names differ; compatible drifts.
        assert!(changed.contains(&"clocks"), "changed: {changed:?}");
        assert!(changed.contains(&"clock-names"), "changed: {changed:?}");
    }

    #[test]
    fn interrupt_parent_resolves_equal_across_blobs() {
        // The hsi2c interrupt-parent phandle differs numerically between blobs, but both resolve
        // to `gic`, so there must be NO interrupt-parent diff (proves we diff names, not numbers).
        let report = diff_node(&fdt(AOSP), &fdt(MAINLINE), "hsi2c@10d60000").unwrap();
        assert!(
            !report
                .diffs
                .diffs
                .iter()
                .any(|d| d.name == "interrupt-parent"),
            "interrupt-parent should resolve equal: {:?}",
            report.diffs.diffs
        );
        // And interrupts decode identically too.
        assert!(
            !report.diffs.diffs.iter().any(|d| d.name == "interrupts"),
            "interrupts should be equal once decoded"
        );
    }

    #[test]
    fn pinctrl_is_flagged_needs_review() {
        // The missing pinctrl-0 points at a samsung,pins positional bank -> NeedsReview.
        let report = diff_node(&fdt(AOSP), &fdt(MAINLINE), "hsi2c@10d60000").unwrap();
        let pinctrl = report
            .diffs
            .diffs
            .iter()
            .find(|d| d.name == "pinctrl-0")
            .expect("pinctrl-0 diff present");
        assert!(
            pinctrl.verdict.needs_attention(),
            "verdict: {:?}",
            pinctrl.verdict
        );
    }

    #[test]
    fn big_controller_clock_is_flagged_in_node_render() {
        // The dummy node consumes a clock off the big controller; rendering must flag it.
        let f = fdt(AOSP);
        let dummy = f.node_at("/soc/dummy@20000000").unwrap();
        let fields = NodeRenderer::new(&f).fields(dummy);
        let clocks = fields.iter().find(|f| f.name == "clocks").unwrap();
        assert!(clocks.value.contains("clock_controller 1417")); // 0x589 = 1417
        assert!(
            clocks.verdict.needs_attention(),
            "verdict: {:?}",
            clocks.verdict
        );
    }

    #[test]
    fn node_own_phandle_is_not_diffed() {
        // dtc assigns each labelled node a phandle number that differs between blobs; it must not
        // surface as a diff for the same hardware.
        let report = diff_node(&fdt(AOSP), &fdt(MAINLINE), "hsi2c@10d60000").unwrap();
        assert!(
            !report.diffs.diffs.iter().any(|d| d.name == "phandle"),
            "the synthetic phandle property must be filtered out: {:?}",
            report.diffs.diffs
        );
    }

    #[test]
    fn clocks_value_uses_resolved_provider_name() {
        let f = fdt(AOSP);
        let hsi2c = f.node_at("/soc/hsi2c@10d60000").unwrap();
        let fields = NodeRenderer::new(&f).fields(hsi2c);
        let clocks = fields.iter().find(|f| f.name == "clocks").unwrap();
        // Resolved to the CMU label + ids, and (mapped CMU) not flagged.
        assert_eq!(clocks.value, "cmu_peric1 6, cmu_peric1 7");
        assert_eq!(clocks.verdict, Verdict::Ok);
    }
}
