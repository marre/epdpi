#!/usr/bin/env bash
set -euo pipefail

cd -- "$(dirname -- "${BASH_SOURCE[0]}")"
case "${1:-row}" in
    row) feature=prepared-row-check; image=inkplate5v2-prepared-row-check.elf ;;
    clock-probe) feature=clock-probe; image=inkplate5v2-clock-probe.elf ;;
    direct-clock-probe) feature=direct-clock-probe; image=inkplate5v2-direct-clock-probe.elf ;;
    direct-fast-probe) feature=direct-fast-probe; image=inkplate5v2-direct-fast-probe.elf ;;
    direct-stop-probe) feature=direct-stop-probe; image=inkplate5v2-direct-stop-probe.elf ;;
    direct-clear-dry) feature=direct-clear-dry; image=inkplate5v2-direct-clear-dry.elf ;;
    direct-clear-powered) feature=direct-clear-powered; image=inkplate5v2-direct-clear-powered.elf ;;
    direct-image-powered) feature=direct-image-powered; image=inkplate5v2-direct-image-powered.elf ;;
    direct-image-speed) feature=direct-image-powered; image=inkplate5v2-direct-image-speed.elf; export CARGO_PROFILE_RELEASE_OPT_LEVEL=3 ;;
    mono-dry) feature=mono-dry-check; image=inkplate5v2-mono-dry-check.elf ;;
    mono-dry-240) feature=mono-dry-240; image=inkplate5v2-mono-dry-240.elf ;;
    mono-first-refresh) feature=mono-first-refresh; image=inkplate5v2-first-refresh.elf ;;
    library-refresh) feature=library-refresh; image=inkplate5v2-library-christmas.elf ;;
    direct-library-refresh) feature=direct-library-refresh; image=inkplate5v2-direct-library-christmas.elf ;;
    comparison-refresh) feature=comparison-refresh; image=inkplate5v2-image-comparison.elf ;;
    *) printf 'Usage: %s [row|clock-probe|direct-clock-probe|direct-fast-probe|direct-stop-probe|direct-clear-dry|direct-clear-powered|direct-image-powered|direct-image-speed|mono-dry|mono-dry-240|mono-first-refresh|library-refresh|direct-library-refresh|comparison-refresh]\n' "$0" >&2; exit 2 ;;
esac
if [[ "$feature" == direct-clock-probe || "$feature" == direct-fast-probe || "$feature" == direct-stop-probe || "$feature" == direct-clear-dry || "$feature" == direct-clear-powered || "$feature" == direct-image-powered || "$feature" == direct-library-refresh || "$feature" == library-refresh ]]; then
    cargo +esp build --release --features "$feature" \
        --bin inkplate5v2-bringup --target xtensa-esp32-none-elf -Zbuild-std=core,alloc
    cp target/xtensa-esp32-none-elf/release/inkplate5v2-bringup "target/$image"
    exit 0
fi
revision=7d89defe15b838fd0171f168c84c5d684748b65a
upstream=https://github.com/esp-rs/esp-hal.git
checkout=$(mktemp -d /tmp/inkplate-esp-hal.XXXXXXXX)
trap 'rm -rf -- "$checkout"' EXIT

patch_file="$PWD/patches/i2s-prepared-start.patch"
git -C "$checkout" init -q
git -C "$checkout" fetch --no-tags --depth=1 "$upstream" "$revision"
git -C "$checkout" checkout -q --detach FETCH_HEAD
git -C "$checkout" apply "$patch_file"

# Use one source tree for the HAL and its companion crates so their shared
# native dependencies, including esp-rom-sys, have only one Cargo identity.
configs=()
for crate in esp-hal esp-backtrace esp-bootloader-esp-idf esp-println; do
    configs+=(--config "patch.\"$upstream\".$crate.path=\"$checkout/$crate\"")
done

cargo +esp "${configs[@]}" build --release --features "$feature" \
    --bin inkplate5v2-bringup --target xtensa-esp32-none-elf -Zbuild-std=core,alloc
cp target/xtensa-esp32-none-elf/release/inkplate5v2-bringup \
    "target/$image"
