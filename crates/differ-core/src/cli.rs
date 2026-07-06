//! CLI plumbing shared by every subcommand — the `--json` flag, the output format choice, and
//! the one exit-code table the whole binary honours.
//!
//! Keeping the exit-code contract here (not per tool) is what lets a machine caller treat
//! `aospdiff dt node`, `aospdiff defconfig`, … identically: `0` clean · `1` differences · `2`
//! usage · `3` unresolvable.

use crate::render::DiffReport;
use clap::Args;

/// The process exit codes, identical across all subcommands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum ExitCode {
    /// No differences — mainline already matches AOSP for the selection.
    Clean = 0,
    /// Differences found (including any flagged `NeedsReview`/`Unmappable` field).
    Differences = 1,
    /// Usage error — bad arguments.
    Usage = 2,
    /// Selector not found, or input could not be resolved (bad/absent dtb, no overlay match).
    Unresolvable = 3,
}

impl ExitCode {
    /// The numeric code to hand `std::process::exit`.
    pub fn code(self) -> i32 {
        self as i32
    }
}

/// Output options mixed into every subcommand's args via `#[command(flatten)]`.
#[derive(Args, Debug, Clone, Default)]
pub struct OutputArgs {
    /// Emit the stable JSON contract instead of the human to-do list.
    #[arg(long, global = true)]
    pub json: bool,
}

impl OutputArgs {
    /// Render `report` in the chosen format and return it with the exit code it implies
    /// (`Clean` when nothing differs, else `Differences`). The caller prints the string and
    /// exits with the code.
    pub fn emit(&self, report: &DiffReport) -> (String, ExitCode) {
        let body = if self.json {
            report.to_json()
        } else {
            report.to_text()
        };
        let code = if report.diffs.is_clean() {
            ExitCode::Clean
        } else {
            ExitCode::Differences
        };
        (body, code)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::{Field, diff_fields};

    fn clean() -> DiffReport {
        let same = vec![Field::ok("reg", "0x1")];
        DiffReport::new("x", diff_fields(&same, &same))
    }

    fn dirty() -> DiffReport {
        let aosp = vec![Field::ok("reg", "0x1"), Field::ok("clocks", "<&cmu 6>")];
        let mainline = vec![Field::ok("reg", "0x1")];
        DiffReport::new("x", diff_fields(&aosp, &mainline))
    }

    #[test]
    fn exit_codes_match_the_contract() {
        assert_eq!(ExitCode::Clean.code(), 0);
        assert_eq!(ExitCode::Differences.code(), 1);
        assert_eq!(ExitCode::Usage.code(), 2);
        assert_eq!(ExitCode::Unresolvable.code(), 3);
    }

    #[test]
    fn clean_report_emits_exit_zero() {
        let (_body, code) = OutputArgs::default().emit(&clean());
        assert_eq!(code, ExitCode::Clean);
    }

    #[test]
    fn differences_emit_exit_one() {
        let (_body, code) = OutputArgs::default().emit(&dirty());
        assert_eq!(code, ExitCode::Differences);
    }

    #[test]
    fn json_flag_selects_json_body() {
        let args = OutputArgs { json: true };
        let (body, _code) = args.emit(&dirty());
        // Valid JSON, and the title round-trips.
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["title"], "x");
    }

    #[test]
    fn default_emits_human_text() {
        let (body, _code) = OutputArgs::default().emit(&dirty());
        assert!(body.contains("mainline is missing:"));
    }
}
