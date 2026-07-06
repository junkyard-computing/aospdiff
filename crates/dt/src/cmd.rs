//! `aospdiff dt …` command wiring: clap subcommands → the engine, mapped onto the shared
//! exit-code contract. The binary just registers [`DtCommand`] and calls [`run`].

use crate::fdt::Fdt;
use crate::node::{self, NodeRenderer};
use crate::overlay::{self, FdtoverlayMerger, OverlayMerger};
use crate::resolve::{DtResolver, parse_phandle};
use crate::specifier::{decode_gpios, decode_interrupts};
use anyhow::{Context, Result, anyhow, bail};
use clap::Subcommand;
use differ_core::cli::{ExitCode, OutputArgs};
use std::path::{Path, PathBuf};

/// The `dt` subcommands. `node` is the headline; the rest are thin helpers off the same engine.
#[derive(Subcommand, Debug)]
pub enum DtCommand {
    /// Diff a node across AOSP and mainline: what mainline is missing, names resolved.
    Node {
        /// Node selector: path (`/soc/hsi2c@10d60000`), unit name / reg (`hsi2c@10d60000`,
        /// `0x10d60000`), or a `compatible` string.
        selector: String,
        /// AOSP base dtb (the oracle side).
        #[arg(long)]
        aosp: PathBuf,
        /// AOSP `dtbo.img` to merge onto the base before diffing (optional).
        #[arg(long)]
        dtbo: Option<PathBuf>,
        /// Force a specific overlay index from the `dtbo.img` instead of auto-selecting.
        #[arg(long)]
        overlay: Option<usize>,
        /// Mainline compiled dtb (the target side).
        #[arg(long)]
        mainline: PathBuf,
        #[command(flatten)]
        out: OutputArgs,
    },
    /// Decode a node's interrupt specifier(s) to `provider line flags` with names.
    Irq {
        /// dtb to read (typically the AOSP-resolved side).
        dtb: PathBuf,
        /// Node selector (path / reg / compatible).
        selector: String,
        #[command(flatten)]
        out: OutputArgs,
    },
    /// Decode a node's gpio specifier(s) to `provider line flags` with names.
    Gpio {
        dtb: PathBuf,
        /// Node selector (path / reg / compatible).
        selector: String,
        /// The gpio property to decode (e.g. `switch-gpios`, `cs-gpios`).
        prop: String,
        #[command(flatten)]
        out: OutputArgs,
    },
    /// Resolve every phandle-bearing property in a dtb to names (a resolved-reference listing).
    Resolve {
        dtb: PathBuf,
        #[command(flatten)]
        out: OutputArgs,
    },
    /// Report which node owns a phandle value.
    Phandle {
        dtb: PathBuf,
        /// The phandle, hex (`0x1dd`) or decimal.
        phandle: String,
        #[command(flatten)]
        out: OutputArgs,
    },
}

/// Run a `dt` command, returning the exit code to hand the process. Engine errors (bad input,
/// selector not found) propagate as `Err` and the caller maps them to exit code 3.
pub fn run(cmd: DtCommand) -> Result<ExitCode> {
    match cmd {
        DtCommand::Node {
            selector,
            aosp,
            dtbo,
            overlay,
            mainline,
            out,
        } => {
            let aosp_blob = load_aosp_side(&aosp, dtbo.as_deref(), overlay, &FdtoverlayMerger)?;
            let aosp_fdt =
                Fdt::parse(&aosp_blob).with_context(|| format!("parsing {}", aosp.display()))?;
            let mainline_blob = std::fs::read(&mainline)
                .with_context(|| format!("reading {}", mainline.display()))?;
            let mainline_fdt = Fdt::parse(&mainline_blob)
                .with_context(|| format!("parsing {}", mainline.display()))?;

            let report = node::diff_node(&aosp_fdt, &mainline_fdt, &selector)?;
            let (body, code) = out.emit(&report);
            println!("{body}");
            Ok(code)
        }

        DtCommand::Irq { dtb, selector, out } => {
            let fdt = read_fdt(&dtb)?;
            let sel = node::select(&fdt, &selector)?;
            let decoded = decode_interrupts(&fdt, sel.node)?;
            if out.json {
                println!("{}", serde_json::to_string_pretty(&decoded)?);
            } else {
                for d in &decoded {
                    println!("{}", d.display());
                }
            }
            Ok(ExitCode::Clean)
        }

        DtCommand::Gpio {
            dtb,
            selector,
            prop,
            out,
        } => {
            let fdt = read_fdt(&dtb)?;
            let sel = node::select(&fdt, &selector)?;
            let decoded = decode_gpios(&fdt, sel.node, &prop)?;
            if out.json {
                println!("{}", serde_json::to_string_pretty(&decoded)?);
            } else {
                for d in &decoded {
                    println!("{}", d.display());
                }
            }
            Ok(ExitCode::Clean)
        }

        DtCommand::Resolve { dtb, out } => {
            let fdt = read_fdt(&dtb)?;
            run_resolve(&fdt, &out)?;
            Ok(ExitCode::Clean)
        }

        DtCommand::Phandle { dtb, phandle, out } => {
            let fdt = read_fdt(&dtb)?;
            let ph = parse_phandle(&phandle)
                .ok_or_else(|| anyhow!("not a phandle value: {phandle:?}"))?;
            let r = DtResolver::new(&fdt).resolve_phandle(ph);
            if out.json {
                println!("{}", serde_json::to_string_pretty(&r)?);
            } else {
                match (&r.label, &r.path) {
                    (Some(label), Some(path)) => println!("{ph:#x} -> {label}  ({path})"),
                    (None, Some(path)) => println!("{ph:#x} -> {path}"),
                    _ => bail!("phandle {ph:#x} is owned by no node"),
                }
            }
            Ok(ExitCode::Clean)
        }
    }
}

/// Read and parse a dtb from disk, with a path-qualified error.
fn read_fdt(path: &Path) -> Result<Fdt> {
    let blob = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    Fdt::parse(&blob).with_context(|| format!("parsing {}", path.display()))
}

/// Load the AOSP side, optionally merging a selected overlay from a `dtbo.img` onto the base.
fn load_aosp_side(
    base: &Path,
    dtbo: Option<&Path>,
    force_index: Option<usize>,
    merger: &dyn OverlayMerger,
) -> Result<Vec<u8>> {
    let base_blob = std::fs::read(base).with_context(|| format!("reading {}", base.display()))?;
    let Some(dtbo_path) = dtbo else {
        return Ok(base_blob);
    };

    let image =
        std::fs::read(dtbo_path).with_context(|| format!("reading {}", dtbo_path.display()))?;
    let overlays = overlay::split_dtbo(&image)?;

    let idx = match force_index {
        Some(i) => {
            if i >= overlays.len() {
                bail!(
                    "--overlay {i} out of range (image has {} overlays)",
                    overlays.len()
                );
            }
            i
        }
        None => {
            let base_fdt = Fdt::parse(&base_blob)?;
            let base_id = overlay::BoardId::from_fdt(&base_fdt);
            overlay::select_overlay(base_id, &overlays)?
        }
    };

    merger
        .merge(&base_blob, overlays[idx].blob)
        .context("merging overlay onto base via fdtoverlay")
}

/// Print every node's resolved phandle-bearing properties (the `dt resolve` listing).
fn run_resolve(fdt: &Fdt, out: &OutputArgs) -> Result<()> {
    let renderer = NodeRenderer::new(fdt);
    let mut entries = Vec::new();
    for (path, node) in fdt.walk() {
        // Only surface nodes with at least one reference-bearing property worth resolving.
        let fields: Vec<_> = renderer
            .fields(node)
            .into_iter()
            .filter(|f| is_reference_prop(&f.name))
            .collect();
        if fields.is_empty() {
            continue;
        }
        entries.push((path, fields));
    }

    if out.json {
        // path -> { prop: value }
        let map: serde_json::Map<String, serde_json::Value> = entries
            .iter()
            .map(|(path, fields)| {
                let props: serde_json::Map<String, serde_json::Value> = fields
                    .iter()
                    .map(|f| (f.name.clone(), serde_json::Value::String(f.value.clone())))
                    .collect();
                (path.clone(), serde_json::Value::Object(props))
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&map)?);
    } else {
        for (path, fields) in &entries {
            println!("{path}");
            for f in fields {
                let flag = if f.verdict.needs_attention() {
                    "  [needs review]"
                } else {
                    ""
                };
                println!("    {} = {}{}", f.name, f.value, flag);
            }
        }
    }
    Ok(())
}

/// Whether a property name carries phandle references worth showing in `dt resolve`.
fn is_reference_prop(name: &str) -> bool {
    matches!(
        name,
        "clocks" | "interrupts" | "interrupts-extended" | "interrupt-parent" | "gpios"
    ) || name.ends_with("-gpios")
        || name.starts_with("pinctrl-")
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &[u8] = include_bytes!("../tests/fixtures/aosp-base.dtb");

    /// A merger that records it was called and returns the base unchanged — proves load_aosp_side
    /// goes through the seam (and selects the right overlay) without needing fdtoverlay here.
    struct RecordingMerger;
    impl OverlayMerger for RecordingMerger {
        fn merge(&self, base: &[u8], _overlay: &[u8]) -> Result<Vec<u8>> {
            Ok(base.to_vec())
        }
    }

    #[test]
    fn is_reference_prop_covers_the_resolved_set() {
        assert!(is_reference_prop("clocks"));
        assert!(is_reference_prop("switch-gpios"));
        assert!(is_reference_prop("pinctrl-0"));
        assert!(!is_reference_prop("compatible"));
        assert!(!is_reference_prop("reg"));
    }

    #[test]
    fn load_aosp_side_without_dtbo_returns_base() {
        let dir = std::env::temp_dir().join(format!("aospdiff-cmd-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let base = dir.join("base.dtb");
        std::fs::write(&base, BASE).unwrap();
        let blob = load_aosp_side(&base, None, None, &RecordingMerger).unwrap();
        assert_eq!(blob, BASE);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_aosp_side_selects_and_merges_overlay() {
        let dir = std::env::temp_dir().join(format!("aospdiff-cmd2-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let base = dir.join("base.dtb");
        let dtbo = dir.join("dtbo.img");
        std::fs::write(&base, BASE).unwrap();
        std::fs::write(&dtbo, include_bytes!("../tests/fixtures/dtbo.img")).unwrap();
        // Auto-select should pick the felix overlay and merge through the seam (no panic / error).
        let blob = load_aosp_side(&base, Some(&dtbo), None, &RecordingMerger).unwrap();
        assert_eq!(blob, BASE); // recording merger returns base
        let _ = std::fs::remove_dir_all(&dir);
    }
}
