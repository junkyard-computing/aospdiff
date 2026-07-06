//! The verdict model — the "flag it, don't silently mismap" rule, first-class in core.
//!
//! Every field the differ surfaces carries a [`Verdict`]. Most are [`Verdict::Ok`]: a clean,
//! trustworthy diff. But where AOSP and mainline model the SoC differently — the big AOSP
//! `clock-controller` vs per-CMU mainline controllers, positional pinctrl banks — the domain
//! emits [`Verdict::NeedsReview`] with a hint instead of fabricating a mapping, and
//! [`Verdict::Unmappable`] when even a hint would be a guess. Keeping this in core (not per tool)
//! is what makes the rule uniform across `dt` and the later siblings.

use serde::Serialize;

/// The trust level of a single diffed field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "verdict", rename_all = "snake_case")]
pub enum Verdict {
    /// Clean diff — the value (and any resolved names) can be trusted.
    Ok,
    /// A representation gap core can't auto-translate. Surfaced with a human-readable `hint`
    /// (e.g. "AOSP clock id 0x589 — `CLK_GOUT_PERIC1_*` territory, verify by hand"), never a
    /// fabricated mapping.
    NeedsReview { hint: String },
    /// The value cannot be mapped or resolved at all (e.g. a phandle target absent from both
    /// blobs). `reason` says why; emitting nothing here would hide a hole.
    Unmappable { reason: String },
}

impl Verdict {
    /// Ordering for "how loud is this": `Ok` < `NeedsReview` < `Unmappable`. Used to roll a set
    /// of field verdicts up into the worst one for summaries and exit codes.
    pub fn severity(&self) -> u8 {
        match self {
            Verdict::Ok => 0,
            Verdict::NeedsReview { .. } => 1,
            Verdict::Unmappable { .. } => 2,
        }
    }

    /// True for anything a human must look at before trusting the diff.
    pub fn needs_attention(&self) -> bool {
        self.severity() > 0
    }

    /// The louder of two verdicts (ties keep `self`). For a `Changed` field where each side
    /// carries its own verdict, the result is as cautious as the more-suspect side.
    pub fn max(self, other: Verdict) -> Verdict {
        if other.severity() > self.severity() {
            other
        } else {
            self
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn review() -> Verdict {
        Verdict::NeedsReview {
            hint: "check by hand".into(),
        }
    }
    fn unmappable() -> Verdict {
        Verdict::Unmappable {
            reason: "no target".into(),
        }
    }

    #[test]
    fn severity_orders_ok_below_review_below_unmappable() {
        assert!(Verdict::Ok.severity() < review().severity());
        assert!(review().severity() < unmappable().severity());
    }

    #[test]
    fn needs_attention_only_for_non_ok() {
        assert!(!Verdict::Ok.needs_attention());
        assert!(review().needs_attention());
        assert!(unmappable().needs_attention());
    }

    #[test]
    fn max_keeps_the_louder_verdict() {
        assert_eq!(Verdict::Ok.max(review()), review());
        assert_eq!(review().max(Verdict::Ok), review());
        assert_eq!(review().max(unmappable()), unmappable());
        assert_eq!(Verdict::Ok.max(Verdict::Ok), Verdict::Ok);
    }

    #[test]
    fn serializes_with_a_tag_and_payload() {
        let j = serde_json::to_value(review()).unwrap();
        assert_eq!(j["verdict"], "needs_review");
        assert_eq!(j["hint"], "check by hand");

        let ok = serde_json::to_value(Verdict::Ok).unwrap();
        assert_eq!(ok["verdict"], "ok");
    }
}
