#!/usr/bin/env bash
set -euo pipefail

cd -- "$(dirname -- "${BASH_SOURCE[0]}")"
opt_level=""
bin=inkplate5v2-bringup
case "${1:-direct-stop-probe}" in
    encoder-bench) feature=encoder-bench; bin=inkplate5v2-encoder-bench; image=inkplate5v2-encoder-bench.elf; opt_level=s ;;
    clock-probe|direct-stop-probe) feature=clock-probe; image=inkplate5v2-direct-stop-probe.elf ;;
    library-refresh) feature=library-refresh; image=inkplate5v2-library-christmas.elf; opt_level=s ;;
    library-refresh-profiled) feature=library-refresh-profiled; image=inkplate5v2-library-profiled.elf; opt_level=s ;;
    library-refresh-profiled-fast-i2c) feature=library-refresh-profiled-fast-i2c; image=inkplate5v2-library-profiled-fast-i2c.elf; opt_level=s ;;
    library-refresh-o2) feature=library-refresh; image=inkplate5v2-library-o2.elf; opt_level=2 ;;
    library-refresh-o3) feature=library-refresh; image=inkplate5v2-library-o3.elf; opt_level=3 ;;
    direct-library-refresh) feature=direct-library-refresh; image=inkplate5v2-direct-library-christmas.elf ;;
    *) printf 'Usage: %s [encoder-bench|clock-probe|direct-stop-probe|library-refresh|library-refresh-profiled|library-refresh-profiled-fast-i2c|library-refresh-o2|library-refresh-o3|direct-library-refresh]\n' "$0" >&2; exit 2 ;;
esac
if [[ -n "$opt_level" ]]; then
    export CARGO_PROFILE_RELEASE_OPT_LEVEL="$opt_level"
    printf 'Release optimization level: %s\n' "$opt_level"
fi
cargo +esp build --release --features "$feature" \
    --bin "$bin" --target xtensa-esp32-none-elf -Zbuild-std=core,alloc
cp target/xtensa-esp32-none-elf/release/"$bin" "target/$image"
printf 'Built feature %s: target/%s\n' "$feature" "$image"
sha256sum "target/$image"
