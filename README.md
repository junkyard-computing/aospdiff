# aospdiff

A host-side **AOSP-vs-mainline differ family** for Pixel Fold (felix / gs201) bring-up. One
binary, `aospdiff`, with subcommands — `dt` first; `defconfig` / `driver-bind` / `boot-log` land
later as sibling crates sharing the same engine.

## Why this exists

felix bring-up is **differential**: the stock AOSP image already drives the same silicon, so the
AOSP-side artifacts are the authoritative oracle and "what mainline is missing" is just the diff.
For device tree specifically, mainline gs201/felix DT is incomplete; the felix **AOSP dtbs** (base
`gs201-*.dtb` + the `dtbo.img` overlays) are the real description of how the hardware is wired.

Doing that by hand means, repeatedly: `fdtoverlay` the base + the right overlay, `dtc -I dtb -O
dts`, resolve raw phandles to node names (`0x1dd`→`gpa9`, `0x36d`→`max77759_gpio`), then eyeball
the AOSP node against the mainline node to see what's missing — clocks, pinctrl, interrupts, reg,
sub-nodes. Every one of those steps is automatable. `aospdiff dt` turns it into one command, and
the `resolve → match → diff → to-do list` shape is built as a family so the later siblings reuse
it rather than re-glue a formatter.

## Architecture — the `Resolve` seam is the design

```
crates/differ-core/   domain-agnostic engine + CLI shell
  match.rs            pair entities across two sources by a domain-supplied key   (pure)
  diff.rs             field-level add/remove/change                               (pure)
  verdict.rs          Verdict: Ok | NeedsReview | Unmappable                      (pure)
  resolve.rs          trait Resolve { fn resolve(&self, raw) -> Resolved }
  render.rs           to-do-list renderer: text + --json                          (pure)
  cli.rs              OutputArgs (--json) + the exit-code contract
crates/dt/            the `aospdiff dt …` subcommand — first consumer
  fdt.rs              pure-Rust flattened-FDT reader + __symbols__                 (pure)
  resolve.rs          impl Resolve: phandle / &ref -> label via __symbols__
  overlay.rs          split dtbo.img, select by id/rev, shell `fdtoverlay`        (shell seam)
  specifier.rs        irq/gpio cell decode against bundled bindings               (pure)
  bindings/           bundled dt-bindings constant tables (GIC, IRQ_TYPE, gpio)
  clockmap.rs         CMU base-addr -> mainline compatible table; else NeedsReview
  node.rs             `dt node`: select + resolve + diff
  cmd.rs              node / irq / gpio / resolve / phandle wiring
crates/aospdiff/      the binary: clap root, registers each crate's subcommand
```

`differ-core` owns matching, field diff, the `NeedsReview`/`Unmappable` verdict model ("flag it,
don't silently mismap"), the renderer, the exit-code contract, and the `Resolve` **trait** — but
**not resolution** (phandle→label is DT-only). Each crate supplies a key-extractor, a `Resolve`
impl, and its decoders. That trait seam is what makes the three later siblings *reuse* core. Adding
`defconfig` later is a new crate that implements `Resolve` (Kconfig symbol → prompt), a
key-extractor, and a parser — no core changes.

The **one external seam** is `dt/overlay.rs` shelling out to `fdtoverlay` (honouring
`__fixups__`/`__local_fixups__` correctly is a real correctness risk not worth hand-rolling).
Everything else is pure and unit-testable; the merge sits behind a trait so tests inject a recorded
merge.

## Install / build

NixOS host, native build (no cross — these tools eat `.dtb` files on the host):

```sh
nix build              # builds the aospdiff binary (wrapped with dtc/fdtoverlay on PATH)
nix run . -- dt --help
nix develop            # dev shell: cargo/rustc/rustfmt/clippy + dtc
nix flake check        # builds + runs the test suite
```

`fdtoverlay` (from `dtc`) is a runtime dependency of `dt … --dtbo …` (it's wired onto the binary's
PATH by the Nix wrapper, and into the dev shell).

## Usage

Both sides must be **compiled DTBs built with `dtc -@`** so the `__symbols__` node survives —
that's what renders `0x1dd`→`gpa9` paste-ready. Without it, refs fall back to node paths and the
output says so (it never emits a path as if it were a label).

### `dt node <selector>` — what is mainline missing?

Selector is a path (`/soc/hsi2c@10d60000`), a unit name / reg (`hsi2c@10d60000`, `0x10d60000` —
matched by **reg base address**, which is stable where compatibles and unit-addresses drift), or a
`compatible` string.

```text
$ aospdiff dt node hsi2c@10d60000 \
    --aosp gs201-b0.dtb --dtbo dtbo.img --mainline gs201-felix.dtb
hsi2c@10d60000  (AOSP → mainline)
  mainline is missing:
    - pinctrl-0 = hsi2c13_bus   [needs review: hsi2c13_bus is a positional pin bank
                                 (samsung,pins); verify the mainline pinmux]
    - pinctrl-names = default
    - samsung,clk-from-cmu = true
  changed:
    - clock-names: AOSP pclk, ipclk  vs  mainline pclk
    - clocks: AOSP cmu_peric1 6, cmu_peric1 7  vs  mainline cmu_peric1 6
    - compatible: AOSP google,gs201-hsi2c, samsung,exynos5-hsi2c  vs  mainline samsung,exynos5-hsi2c
```

Note `interrupt-parent`/`interrupts` are *absent* from the diff: the underlying phandle numbers
differ between the two blobs, but both resolve to `gic GIC_SPI 695 IRQ_TYPE_LEVEL_HIGH`, so there's
no false positive. The diff compares resolved names, not numbers.

The AOSP side auto-selects the felix overlay from the multi-blob `dtbo.img` by matching board
id/rev against the base, then merges via `fdtoverlay`; pass `--overlay N` to force one. If zero or
many overlays match, it refuses (exit 3) rather than guess.

### `dt irq` / `dt gpio` — decode a specifier to names

```text
$ aospdiff dt irq  gs201-b0.dtb max77759@66
gpa9 4 IRQ_TYPE_LEVEL_LOW

$ aospdiff dt gpio gs201-b0.dtb /usb-switch switch-gpios
max77759_gpio 5 GPIO_ACTIVE_LOW
```

Cell counts come from each provider's `#interrupt-cells`/`#gpio-cells`; names come from the bundled
`dt-bindings` tables (GIC class, `IRQ_TYPE_*`, gpio flags). An unknown value renders as a number,
never a guess.

### `dt phandle` / `dt resolve`

```text
$ aospdiff dt phandle gs201-b0.dtb 0x1dd
0x1dd -> gpa9  (/soc/gpio@10d10000)

$ aospdiff dt resolve gs201-b0.dtb      # per-node listing of resolved phandle-bearing props
```

### `--json` and exit codes

`--json` is available on every subcommand and emits the stable machine contract for the next agent
step. Exit codes are uniform across the binary:

| code | meaning                                              |
|------|------------------------------------------------------|
| `0`  | clean / no missing props                             |
| `1`  | differences found                                    |
| `2`  | usage error                                          |
| `3`  | selector not found / unresolvable input              |

## The hard part: representation impedance

AOSP and mainline model the SoC differently — most importantly **clocks** (AOSP uses one big
`clock-controller` with thousands of ids; mainline uses per-CMU controllers) and **pinctrl**
(positional bank subnodes). `aospdiff` can't always auto-translate these, so it emits the core's
`NeedsReview` verdict with a hint, never a fabricated mapping:

- A clock ref into a CMU that's in the bundled base-address → mainline-compatible table is clean; a
  ref into the big controller is `NeedsReview` ("AOSP clock id 0x589 … CLK_GOUT_* territory —
  verify by hand"). The table starts small and grows from real misses.
- A pinctrl reference to a `samsung,pins` positional bank is flagged for hand-verification of the
  mainline pinmux.

## Non-goals

- Not a DT *writer* — it tells you what's missing; you edit the mainline source.
- No `.dts`/`.dtsi` source parsing in v1 (compiled DTBs only); no hand-rolled overlay merger
  (`fdtoverlay` owns fixup correctness).
- Not arbitrary SoCs — felix/gs201 (gs101 as the mainline template) first.
- Not a substitute for the driver-side check (a property can resolve fine in DT yet the mainline
  driver not support it) — pair with reading the driver.

## Tests / fixtures

The whole suite is **hardware-free**: golden-file tests run over bundled synthetic felix-shaped
fixtures in `crates/dt/tests/fixtures/` (a base dtb, a mainline dtb, a `no-symbols` dtb, and a
multi-blob `dtbo.img`). Regenerate them from their `.dts` sources with
`crates/dt/tests/fixtures/gen.sh` inside `nix develop`. CI runs `cargo fmt --check`, `clippy -D
warnings`, and `cargo test`.

> Note on `dtbo.img` selection: the fixtures model overlay/base identity as an
> `aospdiff,board-id`/`-rev` root property. Real Android `dtbo.img` keeps id/rev/custom in a
> `dt_table_entry` header; wiring that is a known follow-up — the split/select/merge structure is
> unchanged by it. See `plan.md` for the carried risks.
