//! The DT side of the [`Resolve`] seam — turn a raw phandle/`&ref` into a node label.
//!
//! This is the whole reason `__symbols__` matters: a compiled DTB stores every cross-reference as
//! a bare phandle number (`<0x1dd>`), and the human wants `gpa9`. [`DtResolver`] maps phandle →
//! owning-node path (always available from the tree) → label (only with `dtc -@`). When the label
//! is unavailable it falls back to the path but annotates the result `NeedsReview` so a path is
//! never emitted as if it were a label; when no node owns the phandle it is `Unmappable`.

use crate::fdt::Fdt;
use differ_core::resolve::{Resolve, Resolved};
use differ_core::verdict::Verdict;
use serde::Serialize;

/// Resolves phandles/refs against one parsed DTB.
pub struct DtResolver<'a> {
    fdt: &'a Fdt,
}

/// A fully-worked-out reference: the phandle, the owning node's path (if found), its label (if
/// `__symbols__` had one), and the verdict on how trustworthy the display name is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RefResolution {
    pub phandle: u32,
    pub path: Option<String>,
    pub label: Option<String>,
    pub verdict: Verdict,
}

impl RefResolution {
    /// The best display name: label if known, else the path, else the raw phandle.
    pub fn display(&self) -> String {
        if let Some(label) = &self.label {
            label.clone()
        } else if let Some(path) = &self.path {
            path.clone()
        } else {
            format!("{:#x}", self.phandle)
        }
    }
}

impl<'a> DtResolver<'a> {
    pub fn new(fdt: &'a Fdt) -> DtResolver<'a> {
        DtResolver { fdt }
    }

    /// Resolve a phandle value to its owning node, preferring the `__symbols__` label and
    /// falling back to the node path (annotated) when labels are unavailable.
    pub fn resolve_phandle(&self, phandle: u32) -> RefResolution {
        match self.fdt.path_for_phandle(phandle) {
            Some(path) => {
                let path = path.to_string();
                match self.fdt.label_for_path(&path) {
                    Some(label) => RefResolution {
                        phandle,
                        path: Some(path),
                        label: Some(label.to_string()),
                        verdict: Verdict::Ok,
                    },
                    None => {
                        // The node exists, but no label points at it. Either the blob lacks
                        // __symbols__ entirely or this particular node was never labelled. Render
                        // the path, but flag it so it isn't mistaken for a paste-ready label.
                        let hint = if self.fdt.has_symbols() {
                            format!("no __symbols__ label for {path}; showing path")
                        } else {
                            "labels unavailable (rebuild with dtc -@); showing path".to_string()
                        };
                        RefResolution {
                            phandle,
                            path: Some(path),
                            label: None,
                            verdict: Verdict::NeedsReview { hint },
                        }
                    }
                }
            }
            None => RefResolution {
                phandle,
                path: None,
                label: None,
                verdict: Verdict::Unmappable {
                    reason: format!("no node owns phandle {phandle:#x}"),
                },
            },
        }
    }

    /// Resolve a raw reference token: a phandle number (`0x1dd`, `477`) or a label ref (`&gpa9`).
    pub fn resolve_ref(&self, raw: &str) -> RefResolution {
        let raw = raw.trim();
        // `&label` form: look the label up to its node, then report it (path-fallback annotated
        // if the label somehow isn't in __symbols__, e.g. symbols stripped).
        if let Some(label) = raw.strip_prefix('&') {
            return match self.fdt.path_for_label(label) {
                Some(path) => RefResolution {
                    phandle: 0,
                    path: Some(path.to_string()),
                    label: Some(label.to_string()),
                    verdict: Verdict::Ok,
                },
                None => RefResolution {
                    phandle: 0,
                    path: None,
                    label: None,
                    verdict: Verdict::Unmappable {
                        reason: format!("no node labelled {label} (is __symbols__ present?)"),
                    },
                },
            };
        }
        match parse_phandle(raw) {
            Some(ph) => self.resolve_phandle(ph),
            None => RefResolution {
                phandle: 0,
                path: None,
                label: None,
                verdict: Verdict::Unmappable {
                    reason: format!("not a phandle or &label: {raw:?}"),
                },
            },
        }
    }
}

impl Resolve for DtResolver<'_> {
    fn resolve(&self, raw: &str) -> Resolved {
        let r = self.resolve_ref(raw);
        Resolved {
            display: r.display(),
            verdict: r.verdict,
        }
    }
}

/// Parse a phandle token: `0x1dd`/`0X1DD` hex or plain decimal.
pub fn parse_phandle(raw: &str) -> Option<u32> {
    let s = raw.trim();
    match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        Some(hex) => u32::from_str_radix(hex, 16).ok(),
        None => s.parse().ok(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &[u8] = include_bytes!("../tests/fixtures/aosp-base.dtb");
    const NO_SYMBOLS: &[u8] = include_bytes!("../tests/fixtures/no-symbols.dtb");

    fn fdt(blob: &[u8]) -> Fdt {
        Fdt::parse(blob).unwrap()
    }

    /// Look up gpa9's phandle value from the tree so the test doesn't hardcode dtc's numbering.
    fn gpa9_phandle(fdt: &Fdt) -> u32 {
        fdt.node_at("/soc/gpio@10d10000")
            .unwrap()
            .phandle()
            .unwrap()
    }

    #[test]
    fn parse_phandle_accepts_hex_and_decimal() {
        assert_eq!(parse_phandle("0x1dd"), Some(0x1dd));
        assert_eq!(parse_phandle("0X1DD"), Some(0x1dd));
        assert_eq!(parse_phandle("477"), Some(477));
        assert_eq!(parse_phandle("gpa9"), None);
    }

    #[test]
    fn phandle_resolves_to_owning_node_label() {
        let fdt = fdt(BASE);
        let r = DtResolver::new(&fdt).resolve_phandle(gpa9_phandle(&fdt));
        assert_eq!(r.label.as_deref(), Some("gpa9"));
        assert_eq!(r.path.as_deref(), Some("/soc/gpio@10d10000"));
        assert_eq!(r.verdict, Verdict::Ok);
        assert_eq!(r.display(), "gpa9");
    }

    #[test]
    fn ref_by_label_resolves() {
        let fdt = fdt(BASE);
        let r = DtResolver::new(&fdt).resolve_ref("&max77759_gpio");
        assert_eq!(r.label.as_deref(), Some("max77759_gpio"));
        assert_eq!(
            r.path.as_deref(),
            Some("/soc/hsi2c@10d60000/max77759@66/max77759-gpio")
        );
        assert_eq!(r.verdict, Verdict::Ok);
    }

    #[test]
    fn path_fallback_is_annotated_when_symbols_absent() {
        // Without __symbols__, the phandle still finds the node, but only a path is available —
        // and it must be flagged, never rendered as if it were a label.
        let fdt = fdt(NO_SYMBOLS);
        let r = DtResolver::new(&fdt).resolve_phandle(gpa9_phandle(&fdt));
        assert_eq!(r.label, None);
        assert_eq!(r.path.as_deref(), Some("/soc/gpio@10d10000"));
        assert!(r.verdict.needs_attention());
        assert_eq!(r.display(), "/soc/gpio@10d10000");
    }

    #[test]
    fn unknown_phandle_is_unmappable() {
        let fdt = fdt(BASE);
        let r = DtResolver::new(&fdt).resolve_phandle(0xdead_beef);
        assert_eq!(r.path, None);
        assert_eq!(r.verdict.severity(), 2);
        assert_eq!(r.display(), "0xdeadbeef");
    }

    #[test]
    fn implements_core_resolve_trait() {
        let fdt = fdt(BASE);
        let resolver = DtResolver::new(&fdt);
        // Used through the core trait object the renderer would call.
        let resolved = (&resolver as &dyn Resolve).resolve("&gpa9");
        assert_eq!(resolved.display, "gpa9");
        assert_eq!(resolved.verdict, Verdict::Ok);
    }
}
