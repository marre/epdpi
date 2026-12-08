#!/usr/bin/env bash
set -euo pipefail

cd -- "$(dirname -- "${BASH_SOURCE[0]}")"
case "${1:-direct-stop-probe}" in
    direct-clock-probe) feature=direct-clock-probe; image=inkplate5v2-direct-clock-probe.elf ;;
    direct-fast-probe) feature=direct-fast-probe; image=inkplate5v2-direct-fast-probe.elf ;;
    direct-stop-probe) feature=direct-stop-probe; image=inkplate5v2-direct-stop-probe.elf ;;
    direct-clear-dry) feature=direct-clear-dry; image=inkplate5v2-direct-clear-dry.elf ;;
    direct-clear-powered) feature=direct-clear-powered; image=inkplate5v2-direct-clear-powered.elf ;;
    direct-image-powered) feature=direct-image-powered; image=inkplate5v2-direct-image-powered.elf ;;
    direct-image-speed) feature=direct-image-powered; image=inkplate5v2-direct-image-speed.elf; export CARGO_PROFILE_RELEASE_OPT_LEVEL=3 ;;
    library-refresh) feature=library-refresh; image=inkplate5v2-library-christmas.elf ;;
    direct-library-refresh) feature=direct-library-refresh; image=inkplate5v2-direct-library-christmas.elf ;;
    *) printf 'Usage: %s [direct-clock-probe|direct-fast-probe|direct-stop-probe|direct-clear-dry|direct-clear-powered|direct-image-powered|direct-image-speed|library-refresh|direct-library-refresh]\n' "$0" >&2; exit 2 ;;
esac
cargo +esp build --release --features "$feature" \
    --bin inkplate5v2-bringup --target xtensa-esp32-none-elf -Zbuild-std=core,alloc
cp target/xtensa-esp32-none-elf/release/inkplate5v2-bringup "target/$image"
