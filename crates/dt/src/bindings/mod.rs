//! Bundled `dt-bindings` constant tables — the "named lookup table" that `regmap` is to felixprobe.
//!
//! A compiled DTB stores interrupt/gpio specifiers as bare cells (`<4 8>`); the human wants
//! `gpa9 4 IRQ_TYPE_LEVEL_LOW`. These tables turn the numbers back into the names from the kernel's
//! `include/dt-bindings/` headers, so `dt irq`/`dt gpio` print paste-ready output. Only the
//! constants felix bring-up needs are bundled; an unknown value renders as a number, never a guess.

pub mod gpio;
pub mod irq;
