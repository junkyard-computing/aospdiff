//! GPIO flag constants from `dt-bindings/gpio/gpio.h`.
//!
//! Unlike IRQ sense (an enum), the gpio flags cell is a bitfield, so naming joins each set bit.

/// `(bit, name)` pairs for the gpio flags cell. Bit 0 is polarity; the rest are line attributes.
const GPIO_FLAG_BITS: &[(u32, &str)] = &[
    (1 << 0, "GPIO_ACTIVE_LOW"),
    (1 << 1, "GPIO_OPEN_DRAIN"),
    (1 << 2, "GPIO_OPEN_SOURCE"),
    (1 << 3, "GPIO_TRANSITORY"),
    (1 << 4, "GPIO_PULL_UP"),
    (1 << 5, "GPIO_PULL_DOWN"),
    (1 << 6, "GPIO_PULL_DISABLE"),
];

/// Render a gpio flags cell as names. Bit 0 clear is the (implicit) `GPIO_ACTIVE_HIGH`; set bits
/// are joined with `|`. Any bits outside the known set are appended as a hex remainder so nothing
/// is silently dropped.
pub fn gpio_flags_display(flags: u32) -> String {
    let mut parts = Vec::new();
    if flags & 1 == 0 {
        parts.push("GPIO_ACTIVE_HIGH".to_string());
    }
    let mut known = 0u32;
    for &(bit, name) in GPIO_FLAG_BITS {
        if flags & bit != 0 {
            parts.push(name.to_string());
            known |= bit;
        }
    }
    let unknown = flags & !known & !1; // bit 0 already accounted for either way
    if unknown != 0 {
        parts.push(format!("{unknown:#x}"));
    }
    parts.join(" | ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_high_when_bit0_clear() {
        assert_eq!(gpio_flags_display(0), "GPIO_ACTIVE_HIGH");
    }

    #[test]
    fn active_low_when_bit0_set() {
        assert_eq!(gpio_flags_display(1), "GPIO_ACTIVE_LOW");
    }

    #[test]
    fn joins_multiple_flags() {
        // ACTIVE_LOW | OPEN_DRAIN = 1 | 2 = 3
        assert_eq!(gpio_flags_display(3), "GPIO_ACTIVE_LOW | GPIO_OPEN_DRAIN");
    }

    #[test]
    fn unknown_bits_are_kept_as_hex() {
        // bit 7 (0x80) is not a named flag; it must survive as a remainder, not vanish.
        let s = gpio_flags_display(0x80);
        assert!(s.contains("GPIO_ACTIVE_HIGH"));
        assert!(s.contains("0x80"));
    }
}
