#!/usr/bin/env bash
set -euo pipefail

cd -- "$(dirname -- "${BASH_SOURCE[0]}")"
case "${1:-direct-stop-probe}" in
    direct-clock-probe) feature=direct-clock-probe; image=inkplate5v2-direct-clock-probe.elf ;;
    direct-fast-probe) feature=direct-fast-probe; image=inkplate5v2-direct-fast-probe.elf ;;
    direct-stop-probe) feature=direct-stop-probe; image=inkplate5v2-direct-stop-probe.elf ;;
    library-refresh) feature=library-refresh; image=inkplate5v2-library-christmas.elf ;;
    direct-library-refresh) feature=direct-library-refresh; image=inkplate5v2-direct-library-christmas.elf ;;
    *) printf 'Usage: %s [direct-clock-probe|direct-fast-probe|direct-stop-probe|library-refresh|direct-library-refresh]\n' "$0" >&2; exit 2 ;;
esac
cargo +esp build --release --features "$feature" \
    --bin inkplate5v2-bringup --target xtensa-esp32-none-elf -Zbuild-std=core,alloc
cp target/xtensa-esp32-none-elf/release/inkplate5v2-bringup "target/$image"
