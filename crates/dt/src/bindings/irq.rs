//! Interrupt constants from `dt-bindings/interrupt-controller/{irq,arm-gic}.h`.

/// The IRQ sense bits live in the low nibble of the flags cell; higher bits (e.g. a PPI CPU mask)
/// are not sense and are masked off before naming.
pub const IRQ_TYPE_SENSE_MASK: u32 = 0x0f;

/// Name the IRQ sense in a flags cell (`<irq.h>`), e.g. `8` → `IRQ_TYPE_LEVEL_LOW`. Returns `None`
/// for an unrecognised sense so the caller can fall back to the raw number.
pub fn irq_type_name(flags: u32) -> Option<&'static str> {
    match flags & IRQ_TYPE_SENSE_MASK {
        0x0 => Some("IRQ_TYPE_NONE"),
        0x1 => Some("IRQ_TYPE_EDGE_RISING"),
        0x2 => Some("IRQ_TYPE_EDGE_FALLING"),
        0x3 => Some("IRQ_TYPE_EDGE_BOTH"),
        0x4 => Some("IRQ_TYPE_LEVEL_HIGH"),
        0x8 => Some("IRQ_TYPE_LEVEL_LOW"),
        _ => None,
    }
}

/// The render-ready sense: the name if known, else the raw value.
pub fn irq_type_display(flags: u32) -> String {
    irq_type_name(flags).map_or_else(|| format!("{flags:#x}"), str::to_string)
}

/// Name the GIC interrupt class in the first cell of a 3-cell GIC specifier (`<arm-gic.h>`):
/// `0` → `GIC_SPI`, `1` → `GIC_PPI`.
pub fn gic_type_name(kind: u32) -> Option<&'static str> {
    match kind {
        0 => Some("GIC_SPI"),
        1 => Some("GIC_PPI"),
        _ => None,
    }
}

/// The render-ready GIC class: the name if known, else the raw value.
pub fn gic_type_display(kind: u32) -> String {
    gic_type_name(kind).map_or_else(|| format!("{kind:#x}"), str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_known_irq_senses() {
        assert_eq!(irq_type_name(8), Some("IRQ_TYPE_LEVEL_LOW"));
        assert_eq!(irq_type_name(4), Some("IRQ_TYPE_LEVEL_HIGH"));
        assert_eq!(irq_type_name(1), Some("IRQ_TYPE_EDGE_RISING"));
    }

    #[test]
    fn masks_high_bits_before_naming() {
        // A PPI flags cell often carries a CPU mask in the high bits; only the low nibble is sense.
        assert_eq!(irq_type_name(0xf04), Some("IRQ_TYPE_LEVEL_HIGH"));
    }

    #[test]
    fn unknown_sense_falls_back_to_number() {
        assert_eq!(irq_type_name(0x5), None);
        assert_eq!(irq_type_display(0x5), "0x5");
    }

    #[test]
    fn names_gic_classes() {
        assert_eq!(gic_type_name(0), Some("GIC_SPI"));
        assert_eq!(gic_type_name(1), Some("GIC_PPI"));
        assert_eq!(gic_type_display(9), "0x9");
    }
}
