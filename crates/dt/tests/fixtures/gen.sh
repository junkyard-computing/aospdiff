#!/usr/bin/env bash
# Regenerate the .dtb test fixtures from their .dts sources. Run inside the dev shell
# (`nix develop`) so dtc/fdtoverlay are on PATH. The .dtb outputs are committed so the test
# suite stays hardware-free and needs no dtc at `cargo test` time.
set -euo pipefail
cd "$(dirname "$0")"

# Base AOSP + mainline trees, both with -@ so __symbols__ survives.
dtc -@ -I dts -O dtb -o aosp-base.dtb aosp-base.dts
dtc -@ -I dts -O dtb -o mainline.dtb  mainline.dts

# Same base tree but WITHOUT -@: no __symbols__, to exercise the "labels unavailable" path.
dtc -I dts -O dtb -o no-symbols.dtb aosp-base.dts

# Overlays for the dtbo.img split/select test: each a /plugin/ blob with id/rev metadata.
dtc -@ -I dts -O dtb -o overlay-felix.dtb overlay-felix.dts
dtc -@ -I dts -O dtb -o overlay-other.dtb overlay-other.dts
# dtbo.img is just the overlay blobs concatenated (each starts with the fdt magic).
cat overlay-other.dtb overlay-felix.dtb > dtbo.img

echo "fixtures regenerated:"
ls -l ./*.dtb dtbo.img
