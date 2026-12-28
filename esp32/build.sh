#!/bin/bash
# Build r86 without connecting to a board.
#   bash esp32/build.sh <esp32s31|esp32p4|neststation> <directory>
#   bash esp32/build.sh neststation-flash <directory>
# RAM builds produce loader.bin and r86.bin. Flash images go under flash/.
# The P4 must be revision 3.1 or later.
# Needs ESP-IDF at $IDF_PATH (default ~/esp-idf) and riscv32im-unknown-none-elf.
set -eu
[ -f Cargo.toml ] || { echo "run from the repository root" >&2; exit 2; }
build=loader
nest=OFF
isa=+c,+zba,+zbb
tune=()
case "${1:-}/$#" in
esp32s31/2) chip=$1; features=mcu,jit-rv32 ;;
esp32p4/2) chip=$1; features=mcu,esp32p4 ;;
neststation/2|neststation-flash/2)
    chip=esp32p4
    features=mcu,neststation
    nest=ON
    if [ "$1" = neststation-flash ]; then build=flash; fi
    # The P4 handles unaligned guest RAM accesses directly.
    isa=$isa,+unaligned-scalar-mem,+relax
    # Use static layout for the large interpreter switch and schedule
    # independent RV32 instructions after register allocation.
    tune=(-Cllvm-args=-enable-ext-tsp-block-placement=true
          -Cllvm-args=-enable-post-misched=true
          -Cllvm-args=-ext-tsp-block-placement-max-blocks=20000)
    ;;
*) sed -n '2,6p' "$0" >&2; exit 2 ;;
esac
mkdir -p "$2"
out=$(realpath "$2")
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-tmp/target-intern}"
tune+=("-Ctarget-feature=$isa")
printf -v rustflags '"%s",' "${tune[@]}"
cargo rustc --release --no-default-features --features "$features" \
    --bin r86-esp32 --target riscv32im-unknown-none-elf \
    --config "target.riscv32im-unknown-none-elf.rustflags=[$rustflags]" -- \
    -C link-arg=-Tesp32/firmware/$chip.ld -C relocation-model=static
set +eu # ESP-IDF's script fails under either.
. "${IDF_PATH:-$HOME/esp-idf}/export.sh" >/dev/null 2>&1
set -eu
riscv32-esp-elf-objcopy -O binary \
    "$CARGO_TARGET_DIR/riscv32im-unknown-none-elf/release/r86-esp32" "$out/r86.bin"
boot=
if [ "$build" = flash ]; then
    boot="$out/autorun.bin"
    python esp32/board.py "$out" --sd --live --pack "$boot"
fi
idf.py -C esp32/loader -B "$out/$build" -DIDF_TARGET=$chip -DR86_NESTSTATION=$nest \
    -DR86_AUTORUN="$boot" -DSDKCONFIG="$out/$build/sdkconfig" build >"$out/$build.log" 2>&1 ||
    { tail -40 "$out/$build.log" >&2; exit 1; }
if [ "$build" = flash ]; then
    cfg="$out/flash/sdkconfig"
    grep -qxF 'CONFIG_APP_BUILD_TYPE_APP_2NDBOOT=y' "$cfg" &&
        grep -qxF 'CONFIG_ESPTOOLPY_FLASHSIZE_16MB=y' "$cfg" &&
        grep -qxF 'CONFIG_PARTITION_TABLE_FILENAME="partitions.neststation.csv"' "$cfg" ||
        { echo "expected a 16 MiB NestStation flash build; use a fresh output directory" >&2; exit 1; }
    startup="$out/flash/bootloader/bootloader.elf"
else
    startup="$out/loader/r86_loader.elf"
    grep -qx 'CONFIG_APP_BUILD_TYPE_RAM=y' "$out/loader/sdkconfig" &&
        riscv32-esp-elf-nm "$startup" | grep ' T bootloader_flash_unlock$' >/dev/null ||
        { echo "expected a RAM loader with the flash unlock override" >&2; exit 1; }
fi
if [ "$chip" = esp32p4 ]; then
    riscv32-esp-elf-nm "$startup" | grep ' T r86_rtc_delay_us$' >/dev/null ||
        { echo "missing P4 regulator delay in $startup" >&2; exit 1; }
fi
if [ "$build" = loader ]; then
    cp "$out/loader/r86_loader.bin" "$out/loader.bin"
else
    echo "Flash boots the first SD .img read/write. Back up the disk before use."
    echo "The initial installation needs the P4 clock fix in the second stage."
    grep '^0x' "$out/flash/bootloader-flash_args"
    echo "Later updates with the same second stage need only the application."
    cat "$out/flash/app-flash_args"
fi
