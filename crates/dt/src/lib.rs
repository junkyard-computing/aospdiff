//! `dt` — the `aospdiff dt …` subcommand, the first consumer of [`differ_core`].
//!
//! Owns the DT specifics: a pure-Rust flattened-FDT reader (with `__symbols__` label resolution),
//! the `fdtoverlay` shell seam for overlay merge, the irq/gpio specifier decoders against bundled
//! `dt-bindings` tables, and the `node`/`irq`/`gpio`/`resolve`/`phandle` wiring. `differ-core`
//! stays domain-agnostic; everything DT-shaped lives here.

pub mod bindings;
pub mod clockmap;
pub mod cmd;
pub mod fdt;
pub mod node;
pub mod overlay;
pub mod resolve;
pub mod specifier;
