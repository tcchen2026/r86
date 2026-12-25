#!/bin/sh
# Run the RV32 JIT's differential tests on QEMU's RV32 `virt` machine.
# Needs the Rust target riscv32im-unknown-none-elf and qemu-system-riscv32.
set -eu
[ -f Cargo.toml ] || { echo "run from the repository root" >&2; exit 2; }
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-tmp/target-intern}"
cargo rustc --release --no-default-features --features mcu,jit-rv32-check \
    --bin r86-rv32-check --target riscv32im-unknown-none-elf -- \
    -C link-arg=-Tesp32/firmware/qemu.ld -C relocation-model=static
exec timeout "${CHECK_TIMEOUT:-600}" qemu-system-riscv32 -M virt -m 256 \
    -cpu rv32,zba=true,zbb=true,zcb=true -bios none -display none \
    -serial stdio -monitor none \
    -kernel "$CARGO_TARGET_DIR/riscv32im-unknown-none-elf/release/r86-rv32-check"
