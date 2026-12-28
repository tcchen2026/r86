# r86 on RV32

The [RV32 JIT](src/x86/jit/rv32) targets RV32IMC with Zba, Zbb and Zcb.
It translates x86 protected-mode code. Real mode, virtual-8086 mode and
unsupported instructions use the shared interpreter.

## Supported hardware

| Target for `esp32/build.sh` | Hardware | How it runs |
| --- | --- | --- |
| `esp32s31` | ESP32-S31, v0.0 and later v0.x | Serial RAM load, host disk, fixed step count |
| `esp32p4` | ESP32-P4, v3.1 and later v3.x | Serial RAM load, host disk, fixed step count |
| `neststation` | OSPTEK NestStation 3.95-inch P4+C5 | Serial RAM load with display, controls and SD |
| `neststation-flash` | The same NestStation with the [16 MiB P4 layout](esp32/loader/partitions.neststation.csv) | Standalone boot with a writable SD image |

The chip targets use UART0 and PSRAM. The default 8 MiB guest needs at
least 16 MiB of PSRAM. ESP32-P4 revisions before v3.1 are unsupported.
The launcher checks the revision range encoded by ESP-IDF in the loader.

The supported **development board** is the
[OSPTEK NestStation](https://github.com/osptek/devkit-p4c5_station_3.95).
The tested unit has a P4 v3.2 at 400 MHz, 32 MiB of 250 MHz PSRAM,
16 MiB of flash and a 480 × 480 ST7102 display. Use the P4 USB serial
connector. The C5 keeps its own firmware. Use the NestStation targets
only on this board because they configure its GPIOs, regulators and display.

## Build environment

Run from the repository root. Use Rust with the bare-metal RV32 target,
ESP-IDF with support for your chip and the matching esptool Python package.
The tested setup uses Rust 1.95, ESP-IDF `055ba9d3f9` and esptool 5.3.1.
The [SeaBIOS ROMs](firmware/seabios) are in Git. Provide your own bootable
raw disk. Use a fresh output directory for each target.

```sh
rustup target add riscv32im-unknown-none-elf
. "$HOME/esp-idf/export.sh"
export CARGO_TARGET_DIR=tmp/target-intern
port=/dev/ttyACM0
```

Set `port` to the actual device. **Opening the port can reset the board.**
Start with an idle board. Serial RAM loads and flash programming both
discard the previous session. The build script itself never opens the port.

## NestStation from RAM

Put a raw `.img` or `.raw` file on a FAT SD card. Use a nonempty multiple
of 512 bytes. Convert any VHD container to a separate raw image first.
Insert the card before booting and center the stick during startup.

```sh
out=tmp/nest-ram
bash esp32/build.sh neststation "$out"
python esp32/board.py "$out" --port "$port" --sd --live
```

Bare `--sd` uses the [flash selection rule](#neststation-from-flash).
To choose a specific file in RAM, use `--sd r86/disk.img` with a path
relative to the card root. Both runs keep the image frozen. The host
releases the port when the 20 MiB VM starts. The guest then boots through
SeaBIOS. Leave the serial monitor closed while using the board.

The display scales complete frames to RGB565. Move the stick to point
and press it to left-click. The speaker stays muted.

| SW1 | SW2 | SW3 | SW4 | SW5 | SW6 |
| --- | --- | --- | --- | --- | --- |
| Esc | Tab | Ctrl+Esc | Left click | Right click | Enter |

For diagnostics, replace `--sd --live` with `--probe` for color bars,
input readings and a list of images. Use `--sd --check-sd` to preview
the selected path, size and CRC32 read-only before installing flash
firmware. Each diagnostic starts a fresh RAM load.

## NestStation from flash

**Back up the SD image first.** On every boot the standalone app opens
the first visible `.img` **read/write**. It checks the card root first,
then `r86/` if the root has no match. Selection follows FAT directory
order, ignores case on the extension and skips directories, dotfiles,
hidden and system files. Keep one candidate for predictable selection.
The firmware embeds no filename. A failed open, empty image or partial
sector stops startup. It never creates or expands a disk.

```sh
out=tmp/nest-flash
bash esp32/build.sh neststation-flash "$out"
```

**Back up the P4 before replacing its firmware.** Check the device and
flash size first. The following example uses an idle, unencrypted P4 v3.2
with the 16 MiB layout above. Keep the backup private. Stop on any error,
a different partition table or a protected device.

```bash
(
    set -eu
    backup=$(mktemp -d "$HOME/neststation-backup.XXXXXXXX")
    echo "$backup"
    python -m esptool --chip esp32p4 --port "$port" flash-id
    python -m esptool --chip esp32p4 --port "$port" -b 230400 read-flash 0 0x1000000 "$backup/p4.bin"
    python -m esptool --chip esp32p4 --port "$port" verify-flash 0 "$backup/p4.bin"
    dd if="$backup/p4.bin" of="$backup/partitions.bin" bs=1024 skip=32 count=3
    cmp "$backup/partitions.bin" "$out/flash/partition_table/partition-table.bin"
)
```

On first installation use the project's second-stage bootloader. It gives
the P4 regulator 2 ms to settle. The factory bootloader on the tested
board could fault before starting the application. Keep power connected
and leave the partition table, NVS, PHY data and C5 intact.

```sh
python -m esptool --chip esp32p4 --port "$port" -b 230400 write-flash \
    0x2000 "$out/flash/bootloader/bootloader.bin" 0x10000 "$out/flash/r86_loader.bin"
```

For an application update with that bootloader already installed, write
only `0x10000 "$out/flash/r86_loader.bin"`. Check the write verification.
The board can now boot without a host. At 115200 baud the startup log
reports `loader: flash boot`, the selected path and the sector count with
`read/write`. The line `r86 on RV32, jit, live, 20 MiB` marks VM startup.
The files `loader.bin`, `r86.bin` and `autorun.bin` are never flash images.

## Serial runs on either chip

Set `chip` to `esp32s31` or `esp32p4`. Keep the host connected throughout
the run. The host serves disk reads and saves the log and final frame.

```sh
chip=esp32s31
out="tmp/$chip-ram"
bash esp32/build.sh "$chip" "$out"
python esp32/board.py "$out" --port "$port" --disk disk.img --run "jit 250000000 8"
```

The three fields select `jit` or `interp`, guest steps and guest MiB.
Use `sh esp32/check.sh` with QEMU's `qemu-system-riscv32` for differential
tests without a board. [machine.sh](esp32/machine.sh) runs a complete PC
on QEMU with the same step count and memory size.

## Disk lifetime

Flash boots write guest sectors directly into the selected SD file.
ATA FLUSH CACHE and guest power-off call FatFs `f_sync`. Shut down the
guest before resetting the board, removing the card or disconnecting
power. The serial message `guest powered off` follows a successful sync.
Opening a new serial connection can itself reset the board.

Serial RAM runs (including `--live`) and QEMU use a
[frozen disk](src/disk.rs). The base image stays read-only.
Each distinct modified sector uses 512 bytes plus indexing
and allocation overhead in the firmware heap. The guest can read its own
writes. A guest reboot keeps them while the same disk remains attached.
Board reset or power loss clears them, even after a guest flush.
Write-heavy applications can exhaust the shared heap in these runs.
