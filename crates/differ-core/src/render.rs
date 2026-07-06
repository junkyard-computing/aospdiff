//! The to-do-list renderer — text for humans, `--json` for the next agent step.
//!
//! A [`DiffReport`] is the domain-agnostic shape every subcommand fills in: a title, the two side
//! labels (AOSP / mainline), the [`FieldDiffSet`], and free-form notes (e.g. "labels unavailable").
//! Text rendering groups the diffs the way bring-up reads them — *what mainline is missing* first,
//! then changed, then mainline-only — with `NeedsReview`/`Unmappable` flags inline so a guess is
//! never mistaken for a clean answer. The JSON form is the stable machine contract.

use crate::diff::{DeltaKind, FieldDiffSet};
use crate::verdict::Verdict;
use serde::Serialize;

/// A complete diff result for one matched entity, ready to render either way.
#[derive(Debug, Clone, Serialize)]
pub struct DiffReport {
    /// What was diffed — e.g. `hsi2c@10d60000`.
    pub title: String,
    /// Label for the oracle side (conventionally `AOSP`).
    pub left_label: String,
    /// Label for the target side (conventionally `mainline`).
    pub right_label: String,
    pub diffs: FieldDiffSet,
    /// Out-of-band annotations (missing `__symbols__`, overlay selection, …).
    pub notes: Vec<String>,
}

impl DiffReport {
    /// A report with the conventional `AOSP`→`mainline` framing and no notes.
    pub fn new(title: impl Into<String>, diffs: FieldDiffSet) -> DiffReport {
        DiffReport {
            title: title.into(),
            left_label: "AOSP".into(),
            right_label: "mainline".into(),
            diffs,
            notes: Vec::new(),
        }
    }

    /// Attach an annotation line (chainable).
    pub fn with_note(mut self, note: impl Into<String>) -> DiffReport {
        self.notes.push(note.into());
        self
    }

    /// The stable JSON contract for this report.
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).expect("DiffReport serializes")
    }

    /// The human to-do list.
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "{}  ({} \u{2192} {})\n",
            self.title, self.left_label, self.right_label
        ));

        if self.diffs.is_clean() {
            out.push_str(&format!(
                "  no differences \u{2014} {} already matches {}\n",
                self.right_label, self.left_label
            ));
        } else {
            self.section(
                &mut out,
                DeltaKind::Missing,
                &format!("{} is missing", self.right_label),
                |d| format!("{} = {}", d.name, d.left.as_deref().unwrap_or("")),
            );
            self.section(&mut out, DeltaKind::Changed, "changed", |d| {
                format!(
                    "{}: {} {}  vs  {} {}",
                    d.name,
                    self.left_label,
                    d.left.as_deref().unwrap_or(""),
                    self.right_label,
                    d.right.as_deref().unwrap_or("")
                )
            });
            self.section(
                &mut out,
                DeltaKind::Extra,
                &format!("{}-only", self.right_label),
                |d| format!("{} = {}", d.name, d.right.as_deref().unwrap_or("")),
            );
        }

        for note in &self.notes {
            out.push_str(&format!("  note: {note}\n"));
        }
        out
    }

    /// Render one delta-kind section, if it has any entries.
    fn section(
        &self,
        out: &mut String,
        kind: DeltaKind,
        heading: &str,
        body: impl Fn(&crate::diff::FieldDiff) -> String,
    ) {
        let items: Vec<_> = self.diffs.diffs.iter().filter(|d| d.kind == kind).collect();
        if items.is_empty() {
            return;
        }
        out.push_str(&format!("  {heading}:\n"));
        for d in items {
            let flag = match &d.verdict {
                Verdict::Ok => String::new(),
                Verdict::NeedsReview { hint } => format!("   [needs review: {hint}]"),
                Verdict::Unmappable { reason } => format!("   [unmappable: {reason}]"),
            };
            out.push_str(&format!("    - {}{}\n", body(d), flag));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::{Field, diff_fields};

    fn sample_report() -> DiffReport {
        let aosp = vec![
            Field::ok("clocks", "<&cmu_peric1 PCLK_6>"),
            Field::ok("pinctrl-0", "hsi2c13_bus"),
            Field {
                name: "interrupts".into(),
                value: "GIC_SPI 695".into(),
                verdict: Verdict::NeedsReview {
                    hint: "verify mapping".into(),
                },
            },
        ];
        let mainline = vec![
            Field::ok("clocks", "<&cmu_peric1 PCLK_6>"),
            Field::ok("interrupts", "GIC_SPI 100"),
            Field::ok("status", "okay"),
        ];
        DiffReport::new("hsi2c@10d60000", diff_fields(&aosp, &mainline))
    }

    #[test]
    fn text_leads_with_what_mainline_is_missing() {
        let text = sample_report().to_text();
        assert!(text.contains("hsi2c@10d60000  (AOSP \u{2192} mainline)"));
        assert!(text.contains("mainline is missing:"));
        assert!(text.contains("- pinctrl-0 = hsi2c13_bus"));
    }

    #[test]
    fn text_shows_changed_with_both_sides() {
        let text = sample_report().to_text();
        assert!(text.contains("changed:"));
        assert!(text.contains("interrupts: AOSP GIC_SPI 695  vs  mainline GIC_SPI 100"));
    }

    #[test]
    fn text_shows_mainline_only_section() {
        let text = sample_report().to_text();
        assert!(text.contains("mainline-only:"));
        assert!(text.contains("- status = okay"));
    }

    #[test]
    fn text_flags_needs_review_inline() {
        let text = sample_report().to_text();
        assert!(text.contains("[needs review: verify mapping]"));
    }

    #[test]
    fn clean_report_says_so() {
        let same = vec![Field::ok("reg", "0x10d60000")];
        let text = DiffReport::new("dummy", diff_fields(&same, &same)).to_text();
        assert!(text.contains("no differences \u{2014} mainline already matches AOSP"));
    }

    #[test]
    fn notes_are_rendered() {
        let same = vec![Field::ok("reg", "0x1")];
        let r = DiffReport::new("n", diff_fields(&same, &same))
            .with_note("labels unavailable (rebuild with dtc -@)");
        assert!(
            r.to_text()
                .contains("note: labels unavailable (rebuild with dtc -@)")
        );
    }

    #[test]
    fn json_contract_is_stable() {
        let j: serde_json::Value = serde_json::from_str(&sample_report().to_json()).unwrap();
        assert_eq!(j["title"], "hsi2c@10d60000");
        assert_eq!(j["left_label"], "AOSP");
        assert_eq!(j["right_label"], "mainline");
        let diffs = &j["diffs"]["diffs"];
        assert!(diffs.is_array());
        // pinctrl-0 missing entry is present with kind "missing".
        let pinctrl = diffs
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["name"] == "pinctrl-0")
            .unwrap();
        assert_eq!(pinctrl["kind"], "missing");
        assert_eq!(pinctrl["left"], "hsi2c13_bus");
        assert_eq!(pinctrl["verdict"], "ok");
        // The flagged interrupts diff carries its verdict tag.
        let irq = diffs
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["name"] == "interrupts")
            .unwrap();
        assert_eq!(irq["kind"], "changed");
        assert_eq!(irq["verdict"], "needs_review");
        assert_eq!(irq["hint"], "verify mapping");
    }
}
