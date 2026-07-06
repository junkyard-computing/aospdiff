# aospdiff — build plan

Host-side **AOSP-vs-mainline differ family** for Pixel Fold (felix / gs201) bring-up. The stock
AOSP image fully drives the same silicon, so AOSP-side artifacts are the authoritative oracle and
"what mainline is missing" is just the diff. One binary `aospdiff` with subcommands, each a crate,
all wired through a shared `differ-core` engine that follows one `resolve → match → diff → to-do
list` shape. **`dt` is the first member**; `defconfig` / `driver-bind` / `boot-log` land later as
sibling crates reusing the same core.

Full spec: [../jboot-mainline/prompts/aospdiff.md](../jboot-mainline/prompts/aospdiff.md)
(supersedes `dtdiff.md`). This plan commits to the language, workspace shape, the resolved design
decisions, and a **TDD milestone sequence**.

> Repo currently lives in `dtdiff/`; rename to `aospdiff/` is pending (the workspace, binary, and
> docs already use `aospdiff`).

---

## Decisions (locked)

- **Language: Rust**, joining the host-tool family (felixprobe/hwdiff, uartd). Edition 2024,
  `clap` derive, minimal deps, a per-repo `flake.nix`. **Host-native build only** — no
  aarch64-musl cross; these tools eat `.dtb` files on the host. The simpler half of felixprobe's
  flake.
- **Cargo workspace, single binary, subcommands.** One install, one `--help`, one `--json`
  contract, one exit-code table. `crates/aospdiff` is the thin binary; each domain is its own
  crate (`crates/dt`, later `defconfig`/`driver-bind`/`boot-log`); all wired through
  `crates/differ-core`.
- **`differ-core` is domain-agnostic.** It owns matching, field-diff, the verdict model, the
  renderer, the exit-code contract, CLI plumbing, and the `Resolve` trait — **but not
  resolution** (phandle→label is DT-only). Each crate supplies a key-extractor, a `Resolve` impl,
  and its decoders. This trait seam is what makes the three later siblings *reuse* core rather
  than re-glue a formatter.
- **`NeedsReview` / `Unmappable` is a first-class verdict in the core diff model** — the "flag it,
  don't silently mismap" rule lives in core, not per tool.
- **Compiled DTBs only (both sides).** No `.dts`/`.dtsi` source parsing in v1 (that's a near-clone
  of dtc's cpp/macro frontend for zero bring-up value). Both sides must be built with `dtc -@` so
  `__symbols__` survives — that's what renders `0x1dd`→`gpa9` paste-ready.
- **DTB tooling is hybrid, and lives in `crates/dt` (not core):**
  - **Overlay merge → shell out to `fdtoverlay`.** Honoring `__fixups__`/`__local_fixups__` is a
    correctness risk a hand-rolled merger gets wrong; `fdtoverlay` is authoritative and already in
    the flake.
  - **DTB read + resolve + diff → pure Rust.** Flattened-FDT reading is trivial and `__symbols__`
    gives label→path directly; owning it makes label fallback and diffs golden-file testable.
- **v1 leads with `node` + `irq`/`gpio`** (the novel value that ate this session by hand);
  `resolve`/`phandle` are thin helpers off the same engine.
- **All work is TDD**: every milestone is red→green→refactor. Everything is **hardware-free** —
  inputs are files, so golden-file tests over a bundled felix `base.dtb` + `dtbo.img` fixture
  cover the whole suite (CI needs no device).

---

## Resolved design questions

Open in the spec; defaults chosen for predictable machine-caller behavior:

1. **Node matching key = `reg` base address.** Compatible strings and unit-addresses drift between
   AOSP and mainline; the physical address doesn't. Fall back to path, then compatible, when a
   node has no `reg`. `dt node <selector>` accepts path / `compatible` / `reg` and resolves to the
   same keyed entity on both sides.
2. **Overlay selection from `dtbo.img`.** The image is multi-blob; `fdtoverlay` takes one. Split
   on the fdt magic → match each overlay's `id`/`rev`/`custom` against the base to pick the felix
   one; `--overlay N` overrides. If none/many match, refuse with a clear message (exit 3), never
   guess.
3. **Missing `__symbols__` is detected, not papered over.** Without it, refs render as node paths,
   and output is annotated "labels unavailable (rebuild with `dtc -@`)" so a path is never emitted
   as if it were a label.
4. **Representation impedance → `NeedsReview`, never a guess.** Clocks (one big AOSP
   `clock-controller` w/ thousands of IDs vs per-CMU mainline + `google,gs101.h`) and pinctrl
   (positional bank subnodes) are flagged. Where a mapping table exists (CMU base addr → mainline
   compatible), apply it; otherwise flag.
5. **`irq`/`gpio` decode needs bundled `dt-bindings` constant tables** (GIC SPI/PPI, `IRQ_TYPE_*`,
   gpio flags) + per-provider `#interrupt-cells`/`#gpio-cells` awareness — the "bundled named
   lookup table" that `regmap` is to felixprobe. Bundled into the `dt` crate.
6. **Exit codes:** `0` clean / no missing props · `1` differences found · `2` usage · `3`
   selector not found / unresolvable input. `--json` on every subcommand.

---

## Architecture — the `Resolve` seam is the design

```
Cargo.toml                 # [workspace]; shared dep versions
flake.nix                  # host-native pkg + dev shell (cargo/rustc/rustfmt/clippy)
.github/workflows/ci.yml   # clippy -D warnings · tests · build
crates/
  differ-core/             # domain-agnostic engine + CLI shell
    src/lib.rs
    src/match.rs           # pair entities across two sources by a domain-supplied key  (pure)
    src/diff.rs            # field-level add/remove/change                              (pure)
    src/verdict.rs         # Verdict: Ok | NeedsReview | Unmappable                     (pure)
    src/resolve.rs         # `trait Resolve { fn name(&self, raw) -> Resolved }`
    src/render.rs          # to-do-list renderer: text + --json                         (pure)
    src/cli.rs             # clap dispatch, exit-code contract
  dt/                      # the `aospdiff dt …` subcommand — first consumer
    src/lib.rs
    src/fdt.rs             # pure-Rust flattened-FDT reader + __symbols__               (pure)
    src/overlay.rs         # split dtbo.img, select, shell `fdtoverlay`                 (shell seam)
    src/resolve.rs         # impl Resolve: phandle/ref -> label via __symbols__
    src/specifier.rs       # irq/gpio cell decode against bundled bindings              (pure)
    src/bindings/          # bundled dt-bindings constant tables (GIC, IRQ_TYPE, gpio)
    src/clockmap.rs        # CMU base-addr -> mainline compatible table; else NeedsReview
    src/cmd.rs             # node / irq / gpio / resolve / phandle wiring
  aospdiff/                # the binary: clap root, registers subcommands from each crate
    src/main.rs
tests/fixtures/            # felix base.dtb + dtbo.img + a mainline gs201-felix.dtb (dtc -@)
```

**The one external seam** is `crates/dt/src/overlay.rs` shelling out to `fdtoverlay`; everything
else is pure and unit-testable. The `fdtoverlay` call sits behind a small trait so tests inject a
recorded merge (or run the real tool, gated) — the rest of `dt` operates on an in-memory FDT.

`differ-core` never imports anything DT-specific. Adding `defconfig` later = a new crate that
implements `Resolve` (Kconfig symbol → help/prompt), a key-extractor (symbol name), and a parser
(`.config` / `defconfig`) — and registers a subcommand. No core changes.

Deps: `clap` (derive), `serde` + `serde_json`, `anyhow`. (No `dtc`/libfdt crate — `fdtoverlay`
is shelled; the reader is in-tree.)

---

## TDD milestones

Each: write failing test(s) → minimal code → refactor. Pure units first, then golden-file
integration over the bundled fixtures.

| # | Milestone | Test-first focus | Spec acceptance |
|---|---|---|---|
| 0 | Scaffold | workspace builds; `cargo test` runs; CI green on empty crates | — |
| 1 | `differ-core` match | pair entities by a supplied key; report unmatched both ways | node match |
| 2 | `differ-core` diff + verdict | add/remove/change over fields; `NeedsReview`/`Unmappable` carried through | hard-part |
| 3 | `differ-core` render + CLI | text to-do list + `--json` shape stable; exit codes 0/1/2/3 | output |
| 4 | `dt` FDT reader | parse flattened FDT; walk nodes/props; build phandle→node and `__symbols__` label→path maps; flag absent symbols | resolve |
| 5 | `dt` resolve | `phandle <dtb> 0xNN` → owning node; `<&ref>` → label (path fallback annotated) | phandle/resolve |
| 6 | `dt` overlay | split `dtbo.img` — real Android `dt_table_header` (id/rev per entry) or bare fdt-magic concat; select by id/rev (lone overlay auto, else `--overlay N`); shell `fdtoverlay` behind the seam; refuse on no/many match | resolve |
| 7 | `dt` specifier decode | irq/gpio cells → bank+line+flags by name via bundled bindings; per-provider cell counts | `dt irq`/`dt gpio` |
| 8 | `dt node` (the heart) | match `hsi2c@10d60000` by reg across AOSP-resolved + mainline; diff clocks/pinctrl/interrupt/USI; resolved names; missing-list | **success criteria** |
| 9 | Impedance flagging | AOSP big-clock-controller id → `NeedsReview` unless clockmap hit; pinctrl positional banks flagged | hard-part |
| 10 | Packaging | `flake.nix` host pkg + dev shell; `nix flake check` runs `cargo test` | — |
| 11 | Docs | README (rationale + family + usage), worked `dt node` example | deliverable |

---

## Acceptance → tests (spec §Success criteria)

| # | Scenario | Test |
|---|---|---|
| 1 | `aospdiff dt node hsi2c@10d60000` lists exactly what mainline needs vs AOSP (clocks, pinctrl, interrupt, USI), names resolved | golden integration over fixtures (M8) |
| 2 | MAX77759 IRQ → `gpa9 4 IRQ_TYPE_LEVEL_LOW`; in-switch → `max77759_gpio 5 ACTIVE_LOW` | `dt irq`/`dt gpio` golden (M7) |
| 3 | AOSP clock id with no mainline equivalent → `NeedsReview` w/ the `CLK_GOUT_*` hint, never a fabricated mapping | unit verdict + M9 |
| 4 | `--json` on each subcommand emits the stable contract; exit `1` when diffs exist, `0` clean | M3 + integration |

---

## Tooling & packaging

Rust, edition 2024, minimal deps. NixOS host → `flake.nix` exposing the runnable `aospdiff` +
dev shell (cargo/rustc/rustfmt/clippy); `.github/workflows/ci.yml` runs clippy `-D warnings`,
tests, and the host build via `nix develop` (toolchain matches the flake). `fdtoverlay` (from
dtc / pkgs) is a dev-shell + runtime dependency; document it.

---

## Out of scope / deferred

- **`.dts`/`.dtsi` source parsing** — compiled DTBs only in v1; revisit if a no-dtc workflow is
  ever needed.
- **Pure-Rust overlay merge** — `fdtoverlay` owns fixup correctness; do not reimplement.
- **The sibling differs** (`defconfig`, `driver-bind`, `boot-log`) — separate crates, later; this
  plan only proves the core seam by landing `dt`.
- **Auto-translation of the clock/pinctrl representation gap** — flagged as `NeedsReview`, never
  guessed; a human resolves it (pair with reading the driver).
- **Arbitrary SoCs** — felix/gs201 (gs101 as the mainline template) first.

---

## Open questions / risks (carry into the build)

- **Overlay↔base match keys.** The real Android `dt_table_header`/`dt_table_entry` is now parsed
  (`src/overlay.rs`), so each overlay's `id`/`rev` is read straight from the table. Still
  unverified on a *real felix* image: whether felix populates `id`/`rev` usefully or hides board
  identity in `custom[]`, and that a real base `.dtb` carries no id to match against (hence the
  lone-overlay auto-select + `--overlay N` fallback). Confirm against `out/felix/dist/dtbo.img`
  early; if identity lives in `custom[]`, extend `dt_table_entry` parsing to read it.
- **`__symbols__` survival through `fdtoverlay`.** The merged blob must retain base + overlay
  symbols for full label resolution; verify the merged fixture resolves the cross-overlay refs
  (e.g. the MAX77759 nodes added by the overlay), not just base-internal ones.
- **clockmap coverage.** The CMU base-addr → mainline-compatible table starts small (the felix
  CMUs in play this session); everything outside it is correctly `NeedsReview`, not wrong — but
  log what was flagged so the table grows from real misses, never silently truncates.
