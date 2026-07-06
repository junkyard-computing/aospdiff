//! `differ-core` — the domain-agnostic engine behind every `aospdiff` subcommand.
//!
//! It owns entity matching, field-level diff, the `Verdict` model (including the first-class
//! `NeedsReview`/`Unmappable` "flag it, don't silently mismap" rule), the to-do-list renderer,
//! the exit-code contract, and the [`Resolve`] trait that domain crates implement to turn raw
//! refs into display names. It never imports anything DT-specific — that is what lets the later
//! siblings (`defconfig`, `driver-bind`, `boot-log`) reuse it rather than re-glue a formatter.

// `match` is a keyword, so the module identifier is raw; the file honours the planned name.
pub mod cli;
pub mod diff;
#[path = "match.rs"]
pub mod r#match;
pub mod render;
pub mod resolve;
pub mod verdict;
