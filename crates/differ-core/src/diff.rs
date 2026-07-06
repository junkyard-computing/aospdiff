//! Field-level diff — `add` / `remove` / `change` over two field sets, carrying verdicts.
//!
//! The differ frames AOSP as the oracle (`left`) and mainline as the target (`right`), so the
//! headline output is *what mainline is missing*: a field present on the left but absent on the
//! right. The diff stays domain-agnostic — a [`Field`] is just a named, display-ready value plus
//! the domain's [`Verdict`] on it (resolved names and `NeedsReview` hints are decided upstream in
//! the `dt` crate). Output is key-sorted for stable rendering and golden tests.

use crate::verdict::Verdict;
use serde::Serialize;
use std::collections::BTreeMap;

/// One named field of an entity, ready to diff: a display value plus the domain's verdict on it.
#[derive(Debug, Clone)]
pub struct Field {
    pub name: String,
    /// Display-ready value — phandles already resolved to labels, cells already decoded.
    pub value: String,
    /// The domain's call on this field (`Ok` for a clean prop, `NeedsReview`/`Unmappable` for a
    /// representation gap).
    pub verdict: Verdict,
}

impl Field {
    /// A clean (`Ok`) field — the common case.
    pub fn ok(name: impl Into<String>, value: impl Into<String>) -> Field {
        Field {
            name: name.into(),
            value: value.into(),
            verdict: Verdict::Ok,
        }
    }
}

/// How a field differs between the two sides.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DeltaKind {
    /// Present on the left (AOSP), absent on the right (mainline) — the to-do: mainline needs it.
    Missing,
    /// Present on the right (mainline), absent on the left (AOSP).
    Extra,
    /// Present on both, but the values differ.
    Changed,
}

/// One field-level difference, with the values from each side and a rolled-up verdict.
#[derive(Debug, Clone, Serialize)]
pub struct FieldDiff {
    pub name: String,
    pub kind: DeltaKind,
    /// The left (AOSP) value, if present.
    pub left: Option<String>,
    /// The right (mainline) value, if present.
    pub right: Option<String>,
    #[serde(flatten)]
    pub verdict: Verdict,
}

/// The result of diffing two field sets.
#[derive(Debug, Clone, Serialize)]
pub struct FieldDiffSet {
    pub diffs: Vec<FieldDiff>,
}

impl FieldDiffSet {
    /// True when nothing differs — the mainline side already matches AOSP for these fields.
    pub fn is_clean(&self) -> bool {
        self.diffs.is_empty()
    }

    /// The loudest verdict across all diffs (`Ok` if clean) — drives summaries and exit codes:
    /// a diff full of `NeedsReview` is not silently "fine".
    pub fn worst_verdict(&self) -> Verdict {
        self.diffs
            .iter()
            .fold(Verdict::Ok, |acc, d| acc.max(d.verdict.clone()))
    }
}

/// Diff two field sets by field name. `left` is the AOSP oracle, `right` the mainline target.
///
/// Equal-valued fields produce no entry. A field only on `left` is [`DeltaKind::Missing`] (the
/// to-do), only on `right` is [`DeltaKind::Extra`], and present-but-different is
/// [`DeltaKind::Changed`]. Each diff's verdict is the louder of the participating fields', so a
/// `NeedsReview` from either side survives into the output.
pub fn diff_fields(left: &[Field], right: &[Field]) -> FieldDiffSet {
    let left_by: BTreeMap<&str, &Field> = left.iter().map(|f| (f.name.as_str(), f)).collect();
    let right_by: BTreeMap<&str, &Field> = right.iter().map(|f| (f.name.as_str(), f)).collect();

    // Union of names, key-sorted via BTreeSet ordering of the merged keys.
    let mut names: Vec<&str> = left_by.keys().copied().collect();
    for k in right_by.keys() {
        if !left_by.contains_key(k) {
            names.push(k);
        }
    }
    names.sort_unstable();

    let mut diffs = Vec::new();
    for name in names {
        match (left_by.get(name), right_by.get(name)) {
            (Some(l), Some(r)) => {
                if l.value != r.value {
                    diffs.push(FieldDiff {
                        name: name.to_string(),
                        kind: DeltaKind::Changed,
                        left: Some(l.value.clone()),
                        right: Some(r.value.clone()),
                        verdict: l.verdict.clone().max(r.verdict.clone()),
                    });
                }
            }
            (Some(l), None) => diffs.push(FieldDiff {
                name: name.to_string(),
                kind: DeltaKind::Missing,
                left: Some(l.value.clone()),
                right: None,
                verdict: l.verdict.clone(),
            }),
            (None, Some(r)) => diffs.push(FieldDiff {
                name: name.to_string(),
                kind: DeltaKind::Extra,
                left: None,
                right: Some(r.value.clone()),
                verdict: r.verdict.clone(),
            }),
            (None, None) => unreachable!("name came from the union of both sides"),
        }
    }

    FieldDiffSet { diffs }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn review(name: &str, value: &str, hint: &str) -> Field {
        Field {
            name: name.into(),
            value: value.into(),
            verdict: Verdict::NeedsReview { hint: hint.into() },
        }
    }

    #[test]
    fn missing_field_is_the_mainline_todo() {
        // AOSP has pinctrl + clocks; mainline only has clocks (same value) -> pinctrl is Missing.
        let aosp = vec![
            Field::ok("clocks", "<&cmu 6>"),
            Field::ok("pinctrl-0", "hsi2c13_bus"),
        ];
        let mainline = vec![Field::ok("clocks", "<&cmu 6>")];

        let set = diff_fields(&aosp, &mainline);
        assert_eq!(set.diffs.len(), 1);
        assert_eq!(set.diffs[0].name, "pinctrl-0");
        assert_eq!(set.diffs[0].kind, DeltaKind::Missing);
        assert_eq!(set.diffs[0].left.as_deref(), Some("hsi2c13_bus"));
        assert_eq!(set.diffs[0].right, None);
        assert!(!set.is_clean());
    }

    #[test]
    fn extra_field_present_only_on_mainline() {
        let aosp = vec![Field::ok("clocks", "<&cmu 6>")];
        let mainline = vec![Field::ok("clocks", "<&cmu 6>"), Field::ok("status", "okay")];
        let set = diff_fields(&aosp, &mainline);
        assert_eq!(set.diffs.len(), 1);
        assert_eq!(set.diffs[0].name, "status");
        assert_eq!(set.diffs[0].kind, DeltaKind::Extra);
        assert_eq!(set.diffs[0].right.as_deref(), Some("okay"));
    }

    #[test]
    fn changed_field_carries_both_values() {
        let aosp = vec![Field::ok("interrupts", "GIC_SPI 695")];
        let mainline = vec![Field::ok("interrupts", "GIC_SPI 100")];
        let set = diff_fields(&aosp, &mainline);
        assert_eq!(set.diffs.len(), 1);
        assert_eq!(set.diffs[0].kind, DeltaKind::Changed);
        assert_eq!(set.diffs[0].left.as_deref(), Some("GIC_SPI 695"));
        assert_eq!(set.diffs[0].right.as_deref(), Some("GIC_SPI 100"));
    }

    #[test]
    fn equal_fields_produce_no_diff() {
        let same = vec![
            Field::ok("reg", "0x10d60000"),
            Field::ok("clocks", "<&cmu 6>"),
        ];
        let set = diff_fields(&same, &same);
        assert!(set.is_clean());
        assert_eq!(set.worst_verdict(), Verdict::Ok);
    }

    #[test]
    fn verdict_rolls_up_to_the_loudest_and_survives_into_output() {
        // A clocks field flagged NeedsReview on the AOSP side, missing from mainline.
        let aosp = vec![review(
            "clocks",
            "<&clock_controller 0x589>",
            "CLK_GOUT territory",
        )];
        let mainline: Vec<Field> = vec![];
        let set = diff_fields(&aosp, &mainline);

        assert_eq!(set.diffs.len(), 1);
        assert!(set.diffs[0].verdict.needs_attention());
        assert_eq!(set.worst_verdict().severity(), 1);
    }

    #[test]
    fn output_is_name_sorted() {
        let aosp = vec![
            Field::ok("zeta", "1"),
            Field::ok("alpha", "2"),
            Field::ok("mu", "3"),
        ];
        let mainline: Vec<Field> = vec![];
        let set = diff_fields(&aosp, &mainline);
        let names: Vec<_> = set.diffs.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, ["alpha", "mu", "zeta"]);
    }
}
