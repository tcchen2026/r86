#!/bin/sh
# Boot a raw disk image on QEMU's RV32 `virt` machine for a fixed number of
# x86 steps and report RV32 instructions per step.
#   sh esp32/machine.sh <jit|interp> <steps> <disk.img> <run directory> [keys] [MiB]
# The image is only read. Compare the `result:` lines of the two engines.
set -eu
[ -f Cargo.toml ] || { echo "run from the repository root" >&2; exit 2; }
[ $# -ge 4 ] || { sed -n '2,6p' "$0" >&2; exit 2; }
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-tmp/target-intern}"
mkdir -p "$4"
echo "$1 $2 ${6:-16}" >"$4/run.txt"
ln -sfn "$(realpath "$3")" "$4/disk.img"
rm -f "$4/keys.txt"
if [ -n "${5:-}" ]; then cp "$5" "$4/keys.txt"; fi
cargo rustc --release --no-default-features --features mcu,jit-rv32 \
    --bin r86-rv32-machine --target riscv32im-unknown-none-elf -- \
    -C link-arg=-Tesp32/firmware/qemu.ld -C relocation-model=static
elf=$(realpath "$CARGO_TARGET_DIR/riscv32im-unknown-none-elf/release/r86-rv32-machine")
cd "$4"
exec qemu-system-riscv32 -M virt -m 256 -icount shift=0 \
    -cpu rv32,zba=true,zbb=true,zcb=true -bios none -display none \
    -serial stdio -monitor none \
    -semihosting-config enable=on,target=native -kernel "$elf"
