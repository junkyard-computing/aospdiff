//! `dtbo.img` handling — the one external seam in `dt`.
//!
//! The image is multi-blob; `fdtoverlay` takes one base + one overlay. So the flow is: split the
//! image into its overlay blobs → pick the felix overlay by matching its board id/rev against the
//! base (or an explicit `--overlay N`) → merge through [`OverlayMerger`]. Merge itself shells out
//! to `fdtoverlay` (honouring `__fixups__`/`__local_fixups__` correctly is not worth hand-rolling),
//! but it sits behind a trait so tests can inject a recorded merge instead of requiring the tool.
//!
//! Selection never guesses: zero or multiple matches is a hard refusal (exit 3), per the spec.
//!
//! Two image layouts are accepted. A real Android `dtbo.img` opens with a `dt_table_header`
//! (magic `0xd7b7ab1e`) followed by `dt_table_entry` records that carry each blob's `id`/`rev` and
//! point at it by offset/size — that table is the authoritative identity, read in
//! [`split_dt_table`]. A bare concatenation of overlay blobs (no header, each starting at the FDT
//! magic) is also handled ([`split_bare_fdt`]); there the identity falls back to an
//! `aospdiff,board-id`/`-rev` root property on the blob. Either way [`split_dtbo`] yields
//! [`Overlay`]s carrying blob bytes + a [`BoardId`], so selection is identical downstream.

use crate::fdt::{Fdt, fdt_total_size};
use anyhow::{Context, Result, bail};
use std::path::Path;
use std::process::Command;

const BOARD_ID: &str = "aospdiff,board-id";
const BOARD_REV: &str = "aospdiff,board-rev";

/// Android DT/DTBO image header magic (big-endian), at offset 0 of a real `dtbo.img`.
const DT_TABLE_MAGIC: u32 = 0xd7b7_ab1e;

/// One overlay pulled from a `dtbo.img`: its blob bytes plus the identity it's matched on. The id
/// comes from the `dt_table_entry` for a real Android image, or the blob's root property for a bare
/// concatenation — so downstream selection never cares which layout it came from.
#[derive(Debug)]
pub struct Overlay<'a> {
    pub blob: &'a [u8],
    pub id: BoardId,
}

/// Read a big-endian u32 at `off`, or `None` if the slice is too short (truncated header/entry).
fn be32(b: &[u8], off: usize) -> Option<u32> {
    b.get(off..off + 4)
        .map(|s| u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}

/// Split a multi-blob `dtbo.img` into its constituent overlays, dispatching on layout: a real
/// Android `dt_table_header` (authoritative id/rev per entry) or a bare concatenation of blobs.
pub fn split_dtbo(image: &[u8]) -> Result<Vec<Overlay<'_>>> {
    if be32(image, 0) == Some(DT_TABLE_MAGIC) {
        return split_dt_table(image);
    }
    if fdt_total_size(image).is_some() {
        return split_bare_fdt(image);
    }
    bail!("not a dtbo image: no dt_table_header (0xd7b7ab1e) and no FDT magic at offset 0")
}

/// Parse a real Android `dtbo.img`: an 8×u32 `dt_table_header` followed by `dt_entry_count`
/// `dt_table_entry` records. Each entry's first four words are `dt_size`, `dt_offset`, `id`, `rev`
/// (the rest is `custom[4]`); we slice the blob by offset/size and take id/rev straight from the
/// table. Any truncation or out-of-range offset is a hard error — never a silent partial read.
fn split_dt_table(image: &[u8]) -> Result<Vec<Overlay<'_>>> {
    // Header layout: magic, total_size, header_size, dt_entry_size, dt_entry_count,
    // dt_entries_offset, page_size, version — all big-endian u32.
    let header_size = be32(image, 8).context("dtbo header truncated (header_size)")? as usize;
    let dt_entry_size = be32(image, 12).context("dtbo header truncated (dt_entry_size)")? as usize;
    let dt_entry_count =
        be32(image, 16).context("dtbo header truncated (dt_entry_count)")? as usize;
    let dt_entries_offset =
        be32(image, 20).context("dtbo header truncated (dt_entries_offset)")? as usize;

    if header_size < 32 {
        bail!("dtbo header_size {header_size} is smaller than the 32-byte dt_table_header");
    }
    // A future version may grow dt_entry_size; we only need the first 16 bytes (size/offset/id/rev)
    // and stride by the declared size, so a larger entry stays forward-compatible.
    if dt_entry_size < 16 {
        bail!("dtbo dt_entry_size {dt_entry_size} too small to hold size/offset/id/rev");
    }

    let mut out = Vec::new();
    for i in 0..dt_entry_count {
        let eoff = dt_entries_offset + i * dt_entry_size;
        let dt_size =
            be32(image, eoff).with_context(|| format!("dtbo entry {i} truncated (dt_size)"))?
                as usize;
        let dt_offset = be32(image, eoff + 4)
            .with_context(|| format!("dtbo entry {i} truncated (dt_offset)"))?
            as usize;
        let id = be32(image, eoff + 8).with_context(|| format!("dtbo entry {i} truncated (id)"))?;
        let rev =
            be32(image, eoff + 12).with_context(|| format!("dtbo entry {i} truncated (rev)"))?;

        let end = dt_offset
            .checked_add(dt_size)
            .filter(|&e| e <= image.len())
            .with_context(|| {
                format!(
                    "dtbo entry {i} blob [{dt_offset}..+{dt_size}] overruns the {}-byte image",
                    image.len()
                )
            })?;
        let blob = &image[dt_offset..end];
        if fdt_total_size(blob).is_none() {
            bail!("dtbo entry {i} at offset {dt_offset} is not an FDT blob");
        }
        out.push(Overlay {
            blob,
            id: BoardId {
                id: Some(id),
                rev: Some(rev),
            },
        });
    }
    if out.is_empty() {
        bail!("dtbo image declares zero entries");
    }
    Ok(out)
}

/// Parse a bare concatenation of overlay blobs (no table header). Each blob begins with the FDT
/// magic and declares its own `totalsize`; we walk by that, skipping zero padding between blobs.
/// Identity falls back to the blob's `aospdiff,board-id`/`-rev` root property.
fn split_bare_fdt(image: &[u8]) -> Result<Vec<Overlay<'_>>> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos + 8 <= image.len() {
        let Some(size) = fdt_total_size(&image[pos..]) else {
            // Not at a blob start. If we've already collected some, treat the rest as trailing
            // padding/garbage and stop; otherwise the image isn't an FDT image at all.
            if out.is_empty() {
                bail!("not a dtbo image: no FDT magic at offset 0");
            }
            break;
        };
        if size < 8 || pos + size > image.len() {
            bail!("overlay at offset {pos} declares totalsize {size}, which overruns the image");
        }
        let blob = &image[pos..pos + size];
        // No table to trust here; identity is whatever the blob carries as a root property.
        let id = Fdt::parse(blob)
            .map(|f| BoardId::from_fdt(&f))
            .unwrap_or(BoardId {
                id: None,
                rev: None,
            });
        out.push(Overlay { blob, id });
        pos += size;
        // Skip 4-byte-aligned zero padding before the next blob.
        while pos < image.len() && image[pos] == 0 {
            pos += 1;
        }
    }
    if out.is_empty() {
        bail!("no FDT blobs found in image");
    }
    Ok(out)
}

/// The identity an overlay/base is matched on. `None` fields mean the metadata was absent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BoardId {
    pub id: Option<u32>,
    pub rev: Option<u32>,
}

impl BoardId {
    /// Read the board id/rev metadata from a parsed blob's root node.
    pub fn from_fdt(fdt: &Fdt) -> BoardId {
        BoardId {
            id: fdt.root.prop(BOARD_ID).and_then(|p| p.as_u32()),
            rev: fdt.root.prop(BOARD_REV).and_then(|p| p.as_u32()),
        }
    }

    /// Whether an overlay with this id matches a `base` board. The id must be present and equal;
    /// rev, when both sides carry it, must also match (it's a finer tiebreak).
    pub fn matches(&self, base: &BoardId) -> bool {
        match (self.id, base.id) {
            (Some(a), Some(b)) if a == b => match (self.rev, base.rev) {
                (Some(x), Some(y)) => x == y,
                _ => true, // rev absent on a side -> id match is enough
            },
            _ => false,
        }
    }
}

/// Pick the index of the overlay in `overlays` that matches `base_id`. Refuses (no guessing) when
/// zero or more than one match — the caller maps that to exit code 3.
///
/// Real base `.dtb`s carry no board id (the bootloader supplies it from hardware), so `base_id`
/// is often empty. In that case a *single* overlay is unambiguous and taken; two or more need an
/// explicit `--overlay N`, and the error lists the entries with their id/rev so the choice is easy.
/// When `base_id` does carry an id, an exact match is required — a lone but mismatching overlay is
/// still a refusal, so a real id conflict is never papered over.
pub fn select_overlay(base_id: BoardId, overlays: &[Overlay]) -> Result<usize> {
    let Some(bid) = base_id.id else {
        return match overlays {
            [_] => Ok(0),
            _ => bail!(
                "base carries no board id and the image has {} overlays — pick one with --overlay N:\n{}",
                overlays.len(),
                format_entries(overlays)
            ),
        };
    };

    let hits: Vec<usize> = overlays
        .iter()
        .enumerate()
        .filter(|(_, ov)| ov.id.matches(&base_id))
        .map(|(i, _)| i)
        .collect();
    match hits.as_slice() {
        [one] => Ok(*one),
        [] => bail!(
            "no overlay in the image matches base board id {bid:#x}; choose one with --overlay N:\n{}",
            format_entries(overlays)
        ),
        many => bail!(
            "{} overlays match base board id {bid:#x} ({many:?}); disambiguate with --overlay N",
            many.len(),
        ),
    }
}

/// A one-per-line listing of the overlays for an ambiguity error: index, id/rev, and blob size.
fn format_entries(overlays: &[Overlay]) -> String {
    let fmt = |v: Option<u32>| v.map(|n| format!("{n:#x}")).unwrap_or_else(|| "-".into());
    overlays
        .iter()
        .enumerate()
        .map(|(i, ov)| {
            format!(
                "  [{i}] id={} rev={} ({} bytes)",
                fmt(ov.id.id),
                fmt(ov.id.rev),
                ov.blob.len()
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The overlay-merge seam. The real impl shells out to `fdtoverlay`; tests inject a fake.
pub trait OverlayMerger {
    /// Apply `overlay` onto `base`, returning the merged DTB bytes.
    fn merge(&self, base: &[u8], overlay: &[u8]) -> Result<Vec<u8>>;
}

/// The authoritative merger: shells out to `fdtoverlay` so phandle fixups are honoured correctly.
pub struct FdtoverlayMerger;

impl OverlayMerger for FdtoverlayMerger {
    fn merge(&self, base: &[u8], overlay: &[u8]) -> Result<Vec<u8>> {
        let dir = unique_tempdir()?;
        let base_path = dir.join("base.dtb");
        let overlay_path = dir.join("overlay.dtbo");
        let out_path = dir.join("merged.dtb");
        // fdtoverlay edits the -o output in place from -i input; write all three under our dir.
        let result = (|| -> Result<Vec<u8>> {
            std::fs::write(&base_path, base).context("writing base dtb for fdtoverlay")?;
            std::fs::write(&overlay_path, overlay).context("writing overlay for fdtoverlay")?;
            run_fdtoverlay(&base_path, &out_path, &overlay_path)?;
            std::fs::read(&out_path).context("reading merged dtb from fdtoverlay")
        })();
        // Best-effort cleanup regardless of outcome.
        let _ = std::fs::remove_dir_all(&dir);
        result
    }
}

fn run_fdtoverlay(base: &Path, out: &Path, overlay: &Path) -> Result<()> {
    let output = Command::new("fdtoverlay")
        .arg("-i")
        .arg(base)
        .arg("-o")
        .arg(out)
        .arg(overlay)
        .output()
        .context("failed to run `fdtoverlay` (is dtc on PATH?)")?;
    if !output.status.success() {
        bail!(
            "fdtoverlay failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

/// Create a unique temp dir for one merge. Uniqueness comes from pid + a process-local counter
/// (no `Date.now()`/rng needed, and merges can run concurrently).
fn unique_tempdir() -> Result<std::path::PathBuf> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("aospdiff-overlay-{}-{}", std::process::id(), n));
    std::fs::create_dir_all(&dir).context("creating temp dir for fdtoverlay")?;
    Ok(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DTBO: &[u8] = include_bytes!("../tests/fixtures/dtbo.img");
    const BASE: &[u8] = include_bytes!("../tests/fixtures/aosp-base.dtb");
    const OVERLAY_FELIX: &[u8] = include_bytes!("../tests/fixtures/overlay-felix.dtb");
    const OVERLAY_OTHER: &[u8] = include_bytes!("../tests/fixtures/overlay-other.dtb");

    /// The AOSP base board id, read from its root property (bare-fixture convention).
    fn base_id() -> BoardId {
        BoardId::from_fdt(&Fdt::parse(BASE).unwrap())
    }

    /// Build a minimal but real Android `dtbo.img` from `(blob, id, rev)` entries. A deliberate gap
    /// is left between the entry table and the blobs so the test proves we follow `dt_offset`
    /// rather than assuming a contiguous layout.
    fn build_dt_table(entries: &[(&[u8], u32, u32)]) -> Vec<u8> {
        let be = |v: u32| v.to_be_bytes();
        let header_size = 32usize;
        let entry_size = 32usize;
        let entries_offset = header_size;
        // 64-byte gap between the entry table and the first blob.
        let blobs_start = entries_offset + entries.len() * entry_size + 64;

        let mut img: Vec<u8> = Vec::new();
        img.extend_from_slice(&be(DT_TABLE_MAGIC));
        img.extend_from_slice(&be(0)); // total_size, backfilled below
        img.extend_from_slice(&be(header_size as u32));
        img.extend_from_slice(&be(entry_size as u32));
        img.extend_from_slice(&be(entries.len() as u32));
        img.extend_from_slice(&be(entries_offset as u32));
        img.extend_from_slice(&be(2048)); // page_size
        img.extend_from_slice(&be(0)); // version

        let mut off = blobs_start;
        for (blob, id, rev) in entries {
            img.extend_from_slice(&be(blob.len() as u32));
            img.extend_from_slice(&be(off as u32));
            img.extend_from_slice(&be(*id));
            img.extend_from_slice(&be(*rev));
            img.extend_from_slice(&[0u8; 16]); // custom[4]
            off += blob.len();
        }
        img.resize(blobs_start, 0); // pad the gap
        for (blob, _, _) in entries {
            img.extend_from_slice(blob);
        }
        let total = img.len() as u32;
        img[4..8].copy_from_slice(&be(total));
        img
    }

    #[test]
    fn splits_bare_image_into_blobs() {
        let overlays = split_dtbo(DTBO).unwrap();
        // The bare fixture image is overlay-other ++ overlay-felix.
        assert_eq!(overlays.len(), 2);
        // Each blob is itself a parseable FDT, and identity came from its root property.
        for ov in &overlays {
            assert!(Fdt::parse(ov.blob).is_ok());
        }
        assert_eq!(overlays[1].id.id, Some(0xfe11));
    }

    #[test]
    fn rejects_non_image() {
        assert!(split_dtbo(b"\x00\x01\x02\x03not an fdt").is_err());
    }

    #[test]
    fn parses_real_android_dt_table_header() {
        // ids/revs come from the entry table, and blobs are sliced by dt_offset despite the gap.
        let img = build_dt_table(&[(OVERLAY_OTHER, 0x0ce5, 0), (OVERLAY_FELIX, 0xfe11, 1)]);
        let overlays = split_dtbo(&img).unwrap();
        assert_eq!(overlays.len(), 2);
        assert_eq!(
            overlays[0].id,
            BoardId {
                id: Some(0x0ce5),
                rev: Some(0)
            }
        );
        assert_eq!(
            overlays[1].id,
            BoardId {
                id: Some(0xfe11),
                rev: Some(1)
            }
        );
        // The felix blob was recovered byte-for-byte from its dt_offset/dt_size.
        assert_eq!(overlays[1].blob, OVERLAY_FELIX);
        assert!(Fdt::parse(overlays[1].blob).is_ok());
    }

    #[test]
    fn selects_from_real_table_by_base_id() {
        let img = build_dt_table(&[(OVERLAY_OTHER, 0x0ce5, 0), (OVERLAY_FELIX, 0xfe11, 1)]);
        let overlays = split_dtbo(&img).unwrap();
        // base id 0xfe11/rev 1 -> the felix entry (index 1).
        assert_eq!(select_overlay(base_id(), &overlays).unwrap(), 1);
    }

    #[test]
    fn single_overlay_auto_selects_without_base_id() {
        // Real base dtbs carry no board id; a lone overlay is unambiguous and taken.
        let img = build_dt_table(&[(OVERLAY_FELIX, 0xfe11, 1)]);
        let overlays = split_dtbo(&img).unwrap();
        let no_id = BoardId {
            id: None,
            rev: None,
        };
        assert_eq!(select_overlay(no_id, &overlays).unwrap(), 0);
    }

    #[test]
    fn multiple_overlays_without_base_id_error_lists_entries() {
        let img = build_dt_table(&[(OVERLAY_OTHER, 0x0ce5, 0), (OVERLAY_FELIX, 0xfe11, 1)]);
        let overlays = split_dtbo(&img).unwrap();
        let no_id = BoardId {
            id: None,
            rev: None,
        };
        let err = select_overlay(no_id, &overlays).unwrap_err().to_string();
        assert!(err.contains("--overlay N"), "got: {err}");
        // The listing names the felix entry's id so the human can pick it.
        assert!(err.contains("0xfe11"), "got: {err}");
    }

    #[test]
    fn truncated_dt_table_entry_is_rejected() {
        let mut img = build_dt_table(&[(OVERLAY_FELIX, 0xfe11, 1)]);
        img.truncate(40); // header (32) + a partial entry
        assert!(split_dtbo(&img).is_err());
    }

    #[test]
    fn dt_table_offset_out_of_range_is_rejected() {
        let mut img = build_dt_table(&[(OVERLAY_FELIX, 0xfe11, 1)]);
        // Corrupt the first entry's dt_offset (bytes 36..40) to point past the image.
        let bogus = (img.len() as u32 + 0x1000).to_be_bytes();
        img[36..40].copy_from_slice(&bogus);
        assert!(split_dtbo(&img).is_err());
    }

    #[test]
    fn selects_the_matching_overlay() {
        let overlays = split_dtbo(DTBO).unwrap();
        let idx = select_overlay(base_id(), &overlays).unwrap();
        // overlay-felix carries the matching board id 0xfe11; it's second in the image.
        assert_eq!(overlays[idx].id.id, Some(0xfe11));
    }

    #[test]
    fn refuses_when_no_overlay_matches() {
        // A bare image holding only the non-matching overlay; base id 0xfe11 finds no match.
        let overlays = split_dtbo(OVERLAY_OTHER).unwrap();
        let err = select_overlay(base_id(), &overlays).unwrap_err().to_string();
        assert!(err.contains("no overlay"), "got: {err}");
    }

    #[test]
    fn refuses_when_multiple_overlays_match() {
        // Two copies of the felix overlay concatenated -> ambiguous, must refuse.
        let mut img = OVERLAY_FELIX.to_vec();
        img.extend_from_slice(OVERLAY_FELIX);
        let overlays = split_dtbo(&img).unwrap();
        let err = select_overlay(base_id(), &overlays).unwrap_err().to_string();
        assert!(err.contains("2 overlays match"), "got: {err}");
    }

    #[test]
    fn board_id_matches_on_id_and_rev() {
        let a = BoardId {
            id: Some(0xfe11),
            rev: Some(1),
        };
        let base = BoardId {
            id: Some(0xfe11),
            rev: Some(1),
        };
        assert!(a.matches(&base));
        // Different id -> no match.
        assert!(
            !BoardId {
                id: Some(0x1),
                rev: Some(1)
            }
            .matches(&base)
        );
        // Same id, different rev -> no match.
        assert!(
            !BoardId {
                id: Some(0xfe11),
                rev: Some(2)
            }
            .matches(&base)
        );
        // Missing id -> never matches.
        assert!(
            !BoardId {
                id: None,
                rev: Some(1)
            }
            .matches(&base)
        );
    }

    /// A recorded merger proving the seam: callers don't care that the real one shells out.
    struct FakeMerger;
    impl OverlayMerger for FakeMerger {
        fn merge(&self, base: &[u8], _overlay: &[u8]) -> Result<Vec<u8>> {
            Ok(base.to_vec()) // pretend the overlay was a no-op
        }
    }

    #[test]
    fn merge_goes_through_the_seam() {
        let merged = FakeMerger.merge(BASE, OVERLAY_FELIX).unwrap();
        assert_eq!(merged, BASE);
    }

    #[test]
    fn real_fdtoverlay_merges_and_keeps_symbols() {
        // Gated on the tool: the dev shell / nix flake check has fdtoverlay; skip if absent so a
        // bare `cargo test` outside the shell still passes.
        if Command::new("fdtoverlay")
            .arg("--version")
            .output()
            .is_err()
        {
            eprintln!("skipping: fdtoverlay not on PATH");
            return;
        }
        let merged = FdtoverlayMerger.merge(BASE, OVERLAY_FELIX).unwrap();
        let fdt = Fdt::parse(&merged).unwrap();

        // The overlay's additions landed on the hsi2c node...
        let hsi2c = fdt.node_at("/soc/hsi2c@10d60000").unwrap();
        assert_eq!(hsi2c.prop("status").and_then(|p| p.as_str()), Some("okay"));
        assert!(hsi2c.prop("vendor,overlay-applied").is_some());
        // ...and __symbols__ survived the merge, so cross-overlay refs still resolve.
        assert!(fdt.has_symbols());
        assert_eq!(fdt.path_for_label("gpa9"), Some("/soc/gpio@10d10000"));
    }
}
