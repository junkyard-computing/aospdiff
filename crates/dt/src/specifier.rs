//! Decode interrupt/gpio specifiers into `provider line flags` with names.
//!
//! This is the archaeology `dt irq`/`dt gpio` replaces: a compiled specifier is just cells
//! (`<4 8>`), and decoding it needs the *provider's* cell count — `#interrupt-cells`/`#gpio-cells`
//! differ per controller (GIC is 3, a gpio bank is 2). So we resolve the provider phandle, read its
//! cell count off the tree, slice the specifier accordingly, and name each field via the bundled
//! [`crate::bindings`] tables. The provider renders through [`DtResolver`] so it's a label
//! (`gpa9`), path-fallback-annotated, never a bare number.

use crate::bindings::{gpio, irq};
use crate::fdt::{Fdt, Node};
use crate::resolve::DtResolver;
use anyhow::{Result, anyhow, bail};
use serde::Serialize;

/// One decoded interrupt: which controller, the optional GIC class, the line, and the sense.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InterruptDecode {
    /// Display name of the interrupt controller (`gpa9`, `gic`).
    pub provider: String,
    /// `GIC_SPI`/`GIC_PPI` for a 3-cell GIC specifier; `None` for 1/2-cell controllers.
    pub class: Option<String>,
    pub line: u32,
    /// The sense, e.g. `IRQ_TYPE_LEVEL_LOW`; `None` for a 1-cell controller (no flags).
    pub sense: Option<String>,
    /// The raw cells, for `--json` and debugging.
    pub raw: Vec<u32>,
}

impl InterruptDecode {
    /// The paste-ready one-liner: `gpa9 4 IRQ_TYPE_LEVEL_LOW`.
    pub fn display(&self) -> String {
        let mut s = self.provider.clone();
        if let Some(c) = &self.class {
            s.push(' ');
            s.push_str(c);
        }
        s.push_str(&format!(" {}", self.line));
        if let Some(sense) = &self.sense {
            s.push(' ');
            s.push_str(sense);
        }
        s
    }
}

/// One decoded gpio: which controller, the line, and the flags.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GpioDecode {
    pub provider: String,
    pub line: u32,
    pub flags: String,
    pub raw: Vec<u32>,
}

impl GpioDecode {
    /// The paste-ready one-liner: `max77759_gpio 5 GPIO_ACTIVE_LOW`.
    pub fn display(&self) -> String {
        format!("{} {} {}", self.provider, self.line, self.flags)
    }
}

/// The node a phandle points at, within `fdt`.
fn node_for_phandle(fdt: &Fdt, phandle: u32) -> Option<&Node> {
    fdt.node_at(fdt.path_for_phandle(phandle)?)
}

/// Read a `#cells`-style count (`#interrupt-cells`, `#gpio-cells`) off a controller node.
fn cell_count(controller: &Node, prop: &str) -> Result<usize> {
    controller
        .prop(prop)
        .and_then(|p| p.as_u32())
        .map(|n| n as usize)
        .ok_or_else(|| anyhow!("controller {:?} has no {prop}", controller.name))
}

/// Decode a node's interrupts. Handles `interrupts-extended` (per-entry provider) and the
/// `interrupts` + `interrupt-parent` form. Provider cell counts come from the tree, names from the
/// bundled GIC/IRQ tables.
pub fn decode_interrupts(fdt: &Fdt, node: &Node) -> Result<Vec<InterruptDecode>> {
    let resolver = DtResolver::new(fdt);

    // interrupts-extended: a flat list of <phandle, cells...> groups, provider varies per entry.
    if let Some(ext) = node.prop("interrupts-extended") {
        let cells = ext
            .as_cells()
            .ok_or_else(|| anyhow!("interrupts-extended is not a cell array"))?;
        let mut out = Vec::new();
        let mut i = 0;
        while i < cells.len() {
            let phandle = cells[i];
            let controller = node_for_phandle(fdt, phandle).ok_or_else(|| {
                anyhow!("interrupts-extended references unknown phandle {phandle:#x}")
            })?;
            let k = cell_count(controller, "#interrupt-cells")?;
            let spec = cells.get(i + 1..i + 1 + k).ok_or_else(|| {
                anyhow!("interrupts-extended truncated for provider {phandle:#x}")
            })?;
            out.push(decode_one_interrupt(
                resolver.resolve_phandle(phandle).display(),
                spec,
            ));
            i += 1 + k;
        }
        return Ok(out);
    }

    // interrupts + interrupt-parent: one provider for the whole property.
    let interrupts = node
        .prop("interrupts")
        .ok_or_else(|| anyhow!("node {:?} has no interrupts/interrupts-extended", node.name))?
        .as_cells()
        .ok_or_else(|| anyhow!("interrupts is not a cell array"))?;
    let parent_ph = node
        .prop("interrupt-parent")
        .and_then(|p| p.as_u32())
        .ok_or_else(|| anyhow!("node {:?} has interrupts but no interrupt-parent (inheritance from ancestors is not yet supported)", node.name))?;
    let controller = node_for_phandle(fdt, parent_ph)
        .ok_or_else(|| anyhow!("interrupt-parent points at unknown phandle {parent_ph:#x}"))?;
    let k = cell_count(controller, "#interrupt-cells")?;
    if k == 0 || !interrupts.len().is_multiple_of(k) {
        bail!(
            "interrupts has {} cells, not a multiple of #interrupt-cells {k}",
            interrupts.len()
        );
    }
    let provider = resolver.resolve_phandle(parent_ph).display();
    Ok(interrupts
        .chunks_exact(k)
        .map(|spec| decode_one_interrupt(provider.clone(), spec))
        .collect())
}

/// Decode one interrupt specifier of `k = spec.len()` cells against the standard layouts:
/// 1-cell `[line]`, 2-cell `[line, sense]`, 3-cell GIC `[class, line, sense]`.
fn decode_one_interrupt(provider: String, spec: &[u32]) -> InterruptDecode {
    let (class, line, sense) = match spec {
        [line] => (None, *line, None),
        [line, flags] => (None, *line, Some(irq::irq_type_display(*flags))),
        [class, line, flags] => (
            Some(irq::gic_type_display(*class)),
            *line,
            Some(irq::irq_type_display(*flags)),
        ),
        // Unusual width: take the first as line and the last as sense, keep raw for inspection.
        _ => (
            None,
            spec.first().copied().unwrap_or(0),
            spec.last().map(|f| irq::irq_type_display(*f)),
        ),
    };
    InterruptDecode {
        provider,
        class,
        line,
        sense,
        raw: spec.to_vec(),
    }
}

/// Decode a `*-gpios` (or `gpios`) property: groups of `<phandle, cells...>` where the provider's
/// `#gpio-cells` gives the group size (line + flags for the usual 2-cell controller).
pub fn decode_gpios(fdt: &Fdt, node: &Node, prop: &str) -> Result<Vec<GpioDecode>> {
    let resolver = DtResolver::new(fdt);
    let cells = node
        .prop(prop)
        .ok_or_else(|| anyhow!("node {:?} has no {prop}", node.name))?
        .as_cells()
        .ok_or_else(|| anyhow!("{prop} is not a cell array"))?;

    let mut out = Vec::new();
    let mut i = 0;
    while i < cells.len() {
        let phandle = cells[i];
        let controller = node_for_phandle(fdt, phandle)
            .ok_or_else(|| anyhow!("{prop} references unknown gpio phandle {phandle:#x}"))?;
        let k = cell_count(controller, "#gpio-cells")?;
        let spec = cells
            .get(i + 1..i + 1 + k)
            .ok_or_else(|| anyhow!("{prop} truncated for gpio provider {phandle:#x}"))?;
        // Standard 2-cell gpio: [line, flags]. 1-cell: [line], no flags.
        let line = spec.first().copied().unwrap_or(0);
        let flags = match spec.get(1) {
            Some(f) => gpio::gpio_flags_display(*f),
            None => gpio::gpio_flags_display(0),
        };
        out.push(GpioDecode {
            provider: resolver.resolve_phandle(phandle).display(),
            line,
            flags,
            raw: spec.to_vec(),
        });
        i += 1 + k;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &[u8] = include_bytes!("../tests/fixtures/aosp-base.dtb");

    fn base() -> Fdt {
        Fdt::parse(BASE).unwrap()
    }

    #[test]
    fn decodes_gic_3cell_interrupt() {
        let fdt = base();
        // hsi2c: interrupts = <0 695 4>, interrupt-parent = &gic (#interrupt-cells = 3).
        let hsi2c = fdt.node_at("/soc/hsi2c@10d60000").unwrap();
        let decoded = decode_interrupts(&fdt, hsi2c).unwrap();
        assert_eq!(decoded.len(), 1);
        let d = &decoded[0];
        assert_eq!(d.provider, "gic");
        assert_eq!(d.class.as_deref(), Some("GIC_SPI"));
        assert_eq!(d.line, 695);
        assert_eq!(d.sense.as_deref(), Some("IRQ_TYPE_LEVEL_HIGH"));
        assert_eq!(d.display(), "gic GIC_SPI 695 IRQ_TYPE_LEVEL_HIGH");
    }

    #[test]
    fn decodes_gpio_provider_2cell_interrupt() {
        let fdt = base();
        // max77759: interrupts = <4 8>, interrupt-parent = &gpa9 (#interrupt-cells = 2).
        // This is the success-criteria case: MAX77759 IRQ -> gpa9 4 IRQ_TYPE_LEVEL_LOW.
        let max = fdt.node_at("/soc/hsi2c@10d60000/max77759@66").unwrap();
        let decoded = decode_interrupts(&fdt, max).unwrap();
        assert_eq!(decoded.len(), 1);
        let d = &decoded[0];
        assert_eq!(d.provider, "gpa9");
        assert_eq!(d.class, None);
        assert_eq!(d.line, 4);
        assert_eq!(d.sense.as_deref(), Some("IRQ_TYPE_LEVEL_LOW"));
        assert_eq!(d.display(), "gpa9 4 IRQ_TYPE_LEVEL_LOW");
    }

    #[test]
    fn decodes_gpio_specifier() {
        let fdt = base();
        // usb-switch: switch-gpios = <&max77759_gpio 5 1> (#gpio-cells = 2).
        // Success-criteria case: in-switch GPIO -> max77759_gpio 5 GPIO_ACTIVE_LOW.
        let sw = fdt.node_at("/usb-switch").unwrap();
        let decoded = decode_gpios(&fdt, sw, "switch-gpios").unwrap();
        assert_eq!(decoded.len(), 1);
        let d = &decoded[0];
        assert_eq!(d.provider, "max77759_gpio");
        assert_eq!(d.line, 5);
        assert_eq!(d.flags, "GPIO_ACTIVE_LOW");
        assert_eq!(d.display(), "max77759_gpio 5 GPIO_ACTIVE_LOW");
    }

    #[test]
    fn errors_on_missing_interrupts() {
        let fdt = base();
        let gic = fdt.node_at("/soc/interrupt-controller@10400000").unwrap();
        assert!(decode_interrupts(&fdt, gic).is_err());
    }
}
