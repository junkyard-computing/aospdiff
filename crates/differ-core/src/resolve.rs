//! The `Resolve` seam — the trait that makes the siblings *reuse* core rather than re-glue a
//! formatter.
//!
//! Resolution is the one thing core can't generalise: turning a raw reference into a display name
//! is phandle→label for `dt`, Kconfig-symbol→prompt for `defconfig`, and so on. So core defines
//! the trait and the [`Resolved`] shape (a display string plus a [`Verdict`], so a path-fallback
//! or an absent target is annotated, never silently rendered as if trustworthy); each domain crate
//! supplies the impl. [`resolve_all`] is the reusable glue that turns a batch of raw refs into
//! display-ready [`Field`]s through whatever resolver the domain hands in.

use crate::diff::Field;
use crate::verdict::Verdict;

/// The outcome of resolving one raw reference: a display name and how much to trust it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    /// The paste-ready name (`gpa9`, `max77759_gpio`), or a fallback (a path) when that's all
    /// that's available.
    pub display: String,
    /// `Ok` for a clean label; `NeedsReview` when a fallback was used (e.g. path-instead-of-label
    /// because `__symbols__` was absent); `Unmappable` when nothing resolves.
    pub verdict: Verdict,
}

impl Resolved {
    /// A clean resolution — a real label/name was found.
    pub fn ok(display: impl Into<String>) -> Resolved {
        Resolved {
            display: display.into(),
            verdict: Verdict::Ok,
        }
    }
}

/// Turn a raw, domain-encoded reference into a display name.
///
/// Core calls this when building the to-do list; the `dt` impl maps a phandle/`&ref` to its label
/// via `__symbols__`, falling back to a node path (annotated `NeedsReview`) when labels are
/// unavailable, and `Unmappable` when the target is absent from both blobs.
pub trait Resolve {
    fn resolve(&self, raw: &str) -> Resolved;
}

/// Reusable glue: resolve a batch of `(field_name, raw_ref)` pairs into display-ready [`Field`]s
/// through `resolver`, carrying each resolution's verdict onto its field. This is the shared path
/// every sibling gets for free once it implements [`Resolve`].
pub fn resolve_all<R: Resolve>(resolver: &R, refs: &[(&str, &str)]) -> Vec<Field> {
    refs.iter()
        .map(|(name, raw)| {
            let r = resolver.resolve(raw);
            Field {
                name: (*name).to_string(),
                value: r.display,
                verdict: r.verdict,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fake resolver standing in for the DT one: known phandles map to labels, `0x0` is a
    /// fallback path, anything else is unmappable.
    struct FakeResolver;
    impl Resolve for FakeResolver {
        fn resolve(&self, raw: &str) -> Resolved {
            match raw {
                "0x1dd" => Resolved::ok("gpa9"),
                "0x36d" => Resolved::ok("max77759_gpio"),
                "0x0" => Resolved {
                    display: "/soc/some-node".into(),
                    verdict: Verdict::NeedsReview {
                        hint: "labels unavailable (rebuild with dtc -@)".into(),
                    },
                },
                other => Resolved {
                    display: other.into(),
                    verdict: Verdict::Unmappable {
                        reason: "no node owns this phandle".into(),
                    },
                },
            }
        }
    }

    #[test]
    fn resolves_known_phandle_to_label() {
        let r = FakeResolver.resolve("0x1dd");
        assert_eq!(r, Resolved::ok("gpa9"));
    }

    #[test]
    fn fallback_is_annotated_not_silent() {
        let r = FakeResolver.resolve("0x0");
        assert_eq!(r.display, "/soc/some-node");
        assert!(r.verdict.needs_attention());
    }

    #[test]
    fn unknown_phandle_is_unmappable() {
        let r = FakeResolver.resolve("0xdead");
        assert_eq!(r.verdict.severity(), 2);
    }

    #[test]
    fn resolve_all_carries_verdicts_onto_fields() {
        let fields = resolve_all(
            &FakeResolver,
            &[
                ("interrupt-parent", "0x1dd"),
                ("gpio", "0x36d"),
                ("ref", "0x0"),
            ],
        );
        assert_eq!(fields.len(), 3);
        assert_eq!(fields[0].value, "gpa9");
        assert_eq!(fields[0].verdict, Verdict::Ok);
        assert!(fields[2].verdict.needs_attention());
    }
}
