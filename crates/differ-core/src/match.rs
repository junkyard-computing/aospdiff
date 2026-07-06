//! Entity matching — pair "the same thing" across two sources by a *domain-supplied* key.
//!
//! Core never decides what the key is (reg base address, Kconfig symbol, …); the domain crate
//! supplies a key extractor and core pairs by it. In keeping with the "flag it, don't silently
//! mismap" rule, a key that appears more than once on a side is reported as [`Ambiguous`] rather
//! than arbitrarily paired — picking one silently is exactly the mismap we refuse to make.
//!
//! Output is deterministic: keys must be `Ord`, and every bucket is emitted in key order.

use std::collections::BTreeMap;

/// One paired entity: the same key present exactly once on each side.
#[derive(Debug)]
pub struct Pair<'a, T> {
    pub key: String,
    pub left: &'a T,
    pub right: &'a T,
}

/// A key present on exactly one side — the other side is missing this entity entirely.
#[derive(Debug)]
pub struct Unmatched<'a, T> {
    pub key: String,
    pub entity: &'a T,
}

/// A key that occurs more than once on at least one side. We refuse to guess which pairs with
/// which, so the whole key bucket is surfaced for human review.
#[derive(Debug)]
pub struct Ambiguous<'a, T> {
    pub key: String,
    pub left: Vec<&'a T>,
    pub right: Vec<&'a T>,
}

/// The full result of matching two entity sets by key.
#[derive(Debug)]
pub struct MatchSet<'a, T> {
    /// Cleanly paired entities (one-to-one on the key).
    pub paired: Vec<Pair<'a, T>>,
    /// Present only on the left (the AOSP/oracle side) — the right is missing it.
    pub only_left: Vec<Unmatched<'a, T>>,
    /// Present only on the right (the mainline side).
    pub only_right: Vec<Unmatched<'a, T>>,
    /// Keys that collide on a side; flagged, never silently paired.
    pub ambiguous: Vec<Ambiguous<'a, T>>,
}

impl<T> MatchSet<'_, T> {
    /// True when both sides held exactly the same set of keys, one-to-one.
    pub fn is_fully_paired(&self) -> bool {
        self.only_left.is_empty() && self.only_right.is_empty() && self.ambiguous.is_empty()
    }
}

/// Pair the entities of `left` and `right` by a domain-supplied key.
///
/// `key` renders an entity to its match key as a `String` (reg base `0x10d60000`, a node path, a
/// Kconfig symbol — the domain decides). Buckets come back in key order for stable output.
pub fn match_by<'a, T, F>(left: &'a [T], right: &'a [T], key: F) -> MatchSet<'a, T>
where
    F: Fn(&T) -> String,
{
    // Group each side by key, preserving input order within a bucket.
    let mut buckets: BTreeMap<String, (Vec<&T>, Vec<&T>)> = BTreeMap::new();
    for e in left {
        buckets.entry(key(e)).or_default().0.push(e);
    }
    for e in right {
        buckets.entry(key(e)).or_default().1.push(e);
    }

    let mut set = MatchSet {
        paired: Vec::new(),
        only_left: Vec::new(),
        only_right: Vec::new(),
        ambiguous: Vec::new(),
    };

    for (k, (l, r)) in buckets {
        match (l.len(), r.len()) {
            (1, 1) => set.paired.push(Pair {
                key: k,
                left: l[0],
                right: r[0],
            }),
            (1, 0) => set.only_left.push(Unmatched {
                key: k,
                entity: l[0],
            }),
            (0, 1) => set.only_right.push(Unmatched {
                key: k,
                entity: r[0],
            }),
            // Any collision (2+ on a side, or 0/2, 2/2, …) is ambiguous — flag the whole bucket.
            _ => set.ambiguous.push(Ambiguous {
                key: k,
                left: l,
                right: r,
            }),
        }
    }

    set
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tiny stand-in for a domain entity: a name plus the key the domain would extract.
    #[derive(Debug, PartialEq)]
    struct Ent {
        name: &'static str,
        key: &'static str,
    }

    fn ents(items: &[(&'static str, &'static str)]) -> Vec<Ent> {
        items.iter().map(|&(name, key)| Ent { name, key }).collect()
    }

    #[test]
    fn pairs_shared_keys_and_reports_unmatched_both_ways() {
        let left = ents(&[
            ("a_aosp", "0x10"),
            ("only_aosp", "0x20"),
            ("c_aosp", "0x30"),
        ]);
        let right = ents(&[
            ("a_main", "0x10"),
            ("c_main", "0x30"),
            ("only_main", "0x40"),
        ]);

        let set = match_by(&left, &right, |e| e.key.to_string());

        // Shared keys 0x10 and 0x30 pair across sides.
        assert_eq!(set.paired.len(), 2);
        assert_eq!(set.paired[0].key, "0x10");
        assert_eq!(set.paired[0].left.name, "a_aosp");
        assert_eq!(set.paired[0].right.name, "a_main");
        assert_eq!(set.paired[1].key, "0x30");

        // 0x20 is AOSP-only; 0x40 is mainline-only.
        assert_eq!(set.only_left.len(), 1);
        assert_eq!(set.only_left[0].entity.name, "only_aosp");
        assert_eq!(set.only_right.len(), 1);
        assert_eq!(set.only_right[0].entity.name, "only_main");

        assert!(set.ambiguous.is_empty());
        assert!(!set.is_fully_paired());
    }

    #[test]
    fn identical_key_sets_are_fully_paired() {
        let left = ents(&[("x", "0x1"), ("y", "0x2")]);
        let right = ents(&[("x2", "0x1"), ("y2", "0x2")]);
        let set = match_by(&left, &right, |e| e.key.to_string());
        assert!(set.is_fully_paired());
        assert_eq!(set.paired.len(), 2);
    }

    #[test]
    fn colliding_keys_are_flagged_ambiguous_not_paired() {
        // Two left entities share key 0x10 — we refuse to pick which one pairs with the right.
        let left = ents(&[("a1", "0x10"), ("a2", "0x10")]);
        let right = ents(&[("b", "0x10")]);
        let set = match_by(&left, &right, |e| e.key.to_string());

        assert!(set.paired.is_empty());
        assert_eq!(set.ambiguous.len(), 1);
        assert_eq!(set.ambiguous[0].key, "0x10");
        assert_eq!(set.ambiguous[0].left.len(), 2);
        assert_eq!(set.ambiguous[0].right.len(), 1);
        assert!(!set.is_fully_paired());
    }

    #[test]
    fn output_buckets_are_key_sorted() {
        let left = ents(&[("c", "0x30"), ("a", "0x10"), ("b", "0x20")]);
        let right = ents(&[("a", "0x10"), ("b", "0x20"), ("c", "0x30")]);
        let set = match_by(&left, &right, |e| e.key.to_string());
        let keys: Vec<_> = set.paired.iter().map(|p| p.key.as_str()).collect();
        assert_eq!(keys, ["0x10", "0x20", "0x30"]);
    }
}
