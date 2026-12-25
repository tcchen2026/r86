#!/bin/bash
# Build the RAM-only loader and r86 for a board:
#   bash esp32/build.sh <esp32s31|esp32p4> <directory>
# Writes loader.bin and r86.bin there. The P4 must be revision 3.1 or later.
# Needs ESP-IDF at $IDF_PATH (default ~/esp-idf) and riscv32im-unknown-none-elf.
set -eu
[ -f Cargo.toml ] || { echo "run from the repository root" >&2; exit 2; }
case "${1:-}" in
esp32s31) features=mcu,jit-rv32 ;;
esp32p4) features=mcu,esp32p4 ;;
*) sed -n '2,5p' "$0" >&2; exit 2 ;;
esac
chip=$1
mkdir -p "$2"
out=$(realpath "$2")
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-tmp/target-intern}"
cargo rustc --release --no-default-features --features "$features" \
    --bin r86-esp32 --target riscv32im-unknown-none-elf \
    --config 'target.riscv32im-unknown-none-elf.rustflags=["-Ctarget-feature=+c,+zba,+zbb"]' -- \
    -C link-arg=-Tesp32/firmware/$chip.ld -C relocation-model=static
set +eu # ESP-IDF's script fails under either.
. "${IDF_PATH:-$HOME/esp-idf}/export.sh" >/dev/null 2>&1
set -eu
riscv32-esp-elf-objcopy -O binary \
    "$CARGO_TARGET_DIR/riscv32im-unknown-none-elf/release/r86-esp32" "$out/r86.bin"
idf.py -C esp32/loader -B "$out/loader" -DIDF_TARGET=$chip \
    -DSDKCONFIG="$out/loader/sdkconfig" build >"$out/loader.log" 2>&1 ||
    { grep -E 'error|undefined|overflow' "$out/loader.log" >&2; exit 1; }
cp "$out/loader/r86_loader.bin" "$out/loader.bin"
