//! Clock representation-impedance handling — flag it, don't silently mismap.
//!
//! AOSP and mainline model gs201 clocks differently. AOSP wires consumers to per-CMU controllers
//! (`cmu_peric1`, …) *and* to one monolithic `clock-controller` carrying thousands of ids; mainline
//! uses per-CMU controllers with the `google,gs101.h` bindings. Where a CMU base address maps to a
//! known mainline compatible, we say so ([`mainline_cmu_compatible`]); a clock ref into the big
//! controller (no per-CMU mapping) is [`Verdict::NeedsReview`] with a `CLK_GOUT_*` hint, never a
//! fabricated id. The table starts small (the felix CMUs in play) and grows from real misses — an
//! address that isn't in it is correctly flagged, not wrong.

use differ_core::verdict::Verdict;

/// CMU base address → the mainline clock-controller `compatible` it corresponds to. Extend as new
/// felix CMUs are confirmed; everything outside it is flagged rather than guessed.
const CMU_MAP: &[(u64, &str)] = &[
    (0x1080_0000, "google,gs101-cmu-peric1"),
    (0x1083_0000, "google,gs101-cmu-peric0"),
    (0x1740_0000, "google,gs101-cmu-hsi0"),
];

/// The mainline compatible for a CMU at `base_addr`, if it's in the bundled map.
pub fn mainline_cmu_compatible(base_addr: u64) -> Option<&'static str> {
    CMU_MAP
        .iter()
        .find(|(addr, _)| *addr == base_addr)
        .map(|(_, compat)| *compat)
}

/// Classify a clock reference by its provider's base address. A mapped CMU is a clean `Ok`; an
/// unmapped controller (the big AOSP `clock-controller`) is `NeedsReview` with a hint that names
/// the id so the human knows exactly what to chase — `CLK_GOUT_*` territory.
pub fn classify_clock(provider_label: &str, provider_base: Option<u64>, clock_id: u32) -> Verdict {
    match provider_base.and_then(mainline_cmu_compatible) {
        Some(_) => Verdict::Ok,
        None => {
            let where_ = match provider_base {
                Some(b) => format!("clock-controller @ {b:#x}"),
                None => format!("clock-controller {provider_label}"),
            };
            Verdict::NeedsReview {
                hint: format!(
                    "AOSP clock id {clock_id:#x} on {where_} has no per-CMU mainline mapping; \
                     this is CLK_GOUT_* territory — verify by hand"
                ),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_cmu_maps_to_mainline_compatible() {
        assert_eq!(
            mainline_cmu_compatible(0x1080_0000),
            Some("google,gs101-cmu-peric1")
        );
        assert_eq!(mainline_cmu_compatible(0xdead_0000), None);
    }

    #[test]
    fn mapped_cmu_clock_is_ok() {
        // A clock off cmu_peric1 (@0x10800000) is cleanly mappable.
        assert_eq!(
            classify_clock("cmu_peric1", Some(0x1080_0000), 6),
            Verdict::Ok
        );
    }

    #[test]
    fn big_controller_clock_is_needs_review_with_hint() {
        // A clock off the unmapped big controller must be flagged, not guessed.
        let v = classify_clock("clock_controller", Some(0x0), 0x589);
        match v {
            Verdict::NeedsReview { hint } => {
                assert!(hint.contains("0x589"), "hint names the id: {hint}");
                assert!(hint.contains("CLK_GOUT"), "hint points at CLK_GOUT: {hint}");
            }
            other => panic!("expected NeedsReview, got {other:?}"),
        }
    }
}
