# Tang Console 138K

This target is the GW5AST-LV138PG484AC1/I0 **C revision** with the
[Tang 40-pin SDRAM module](https://wiki.sipeed.com/hardware/zh/tang/tang-PMOD/FPGA_PMOD#TANG_SDRAM).
Check the [package marking](https://wiki.sipeed.com/hardware/zh/tang/common-doc/get_started/install-the-ide.html)
before using the C device database. The [Console schematic](https://akizukidenshi.com/goodsaffix/Tang_Mega_138K_Console_32001A__Schematics.pdf#page=5)
and [486Tang constraints](https://github.com/nand2mario/486tang/blob/b3de0a803cd44b61f482872df3546e604b8edf01/src/boards/console.cst)
agree on all 38 SDRAM0 pins, including F21 for chip select.

[The top level](top.v) connects the two-bank [system](../../rtl/src/main/scala/r86chip/System.scala)
to SDRAM0 and the debugger UART. SDRAM0 provides 32 MiB of native RAM.
The PC reserves the first 8 MiB for firmware, heap, stack and video.
Micro95 uses 28 MiB of native RAM and 20 MiB of guest RAM.
Windows 98 and Windows 2000 use all 32 MiB and expose 24 MiB to the guest.
Both 256 KiB caches use BSRAM only, including the tags and replacement
state. The guest data table uses one synchronous BSRAM array. Small
asynchronous tables use SSRAM. Only the first SDRAM chip is active.
The host supplies the disk and reads the final frame. HDMI, TF, DDR3
and interactive input are outside this build.

The [Nano 20K](../nano20/README.md) shares the UART monitor and host
tools. Pass `--nano20k` before the command only for that target.

## Board image

Build in a new directory from the repository root with the cached
[Chisel toolchain](../../rtl/README.md). Use Gowin V1.9.11.03
[Education](https://www.gowinsemi.com.cn/software/3) with its noncommercial
terms. On this Debian 13 host the `gw_sh` wrapper under
`/work/fpga/gowin-edu-1.9.11.03` scopes Qt offscreen mode and the system
FreeType preload to that process. The script has no USB access.

```sh
B=r86chip/board/tang138
OUT=$PWD/tmp/r86chip/console
export CHISEL_FIRTOOL_PATH="$HOME/.cache/llvm-firtool/1.146.0/bin"
python3 -B "$B/build.py" "$OUT/build"
(cd "$OUT/build" && sha256sum --check console.sha256)
IMAGE=$OUT/build/project/impl/pnr/console.fs
```

[build.tcl](build.tcl) generates the PLL, synthesizes Verilog-2001, places,
routes and writes the configuration. [build.py](build.py) checks the part,
PLL ratio, global clock, setup, hold, JTAG, 41 pins and cache RAM type.
The 50 MHz input on V22 feeds a PLL. Check `core_clk` in `console.tr`
and `clk` on a primary network in `console.rpt.txt`. The asynchronous lock
input to the first synchronizer is the only false path. The tool reports
generic routing on the oscillator input to the PLL. Internal timing
and SDRAM tests do not establish external timing at all corners.

The default core and SDRAM clock is 60 MHz. Use `--mhz 30` for software
diagnostics. The option sets the PLL, timing constraints, refresh interval
and UART divisor together. Use `project/impl/pnr/console.rpt.txt` for
resources and `console.tr` for the actual setup and hold margins of
the selected image. The build requires zero violations with 0.950 ns
setup uncertainty.

The [SDRAM controller](sdram.v) forwards the inverted clock with an ODDR.
Each 32-byte line transfers in two BL8 bursts. The second burst requests
auto-precharge. The [bridge](memory.v) streams each pair of halfwords to
the cache or monitor. It gathers a complete write line before activation.

To measure the same RTL without USB, generate a project with
`build.py --project-only` or reuse the build above. Replay a checked
[PC window](../../experiments/B1_JIT.md#from-a-pc-observation-to-rtl)
with the board memory path. Use a fresh window directory for each result.

```sh
python3 -B r86chip/experiments/system_rtl.py --tang "$OUT/build" "$WINDOW"
```

[window_tb.sv](window_tb.sv) checks startup, commands, burst order,
refresh and readback after cache drain. The core starts after SDRAM
initialization. Each recorded MMIO word waits one cycle. UART, media
delay and physical pin delays are outside this model. Both synthetic
RAM timing fields are zero in `rtl-run.json`.

With the MCU USB cable connected, choose the Sipeed debugger serial
from the by-id path ending in `-if01-port0`. Close the UART before JTAG.
Use an installed openFPGALoader with Tang Console support. This command
replaces the volatile FPGA image. Check the loading log before using UART.

```sh
openFPGALoader -v -b tangconsole --usb-serial-num "$SERIAL" -m "$IMAGE"
python3 -B "$B/board.py" status
python3 -B "$B/check.py"
```

On the tested debugger the successful final status was `00026220`.
A timeout could already appear between SRAM erase and transfer even
when the loader printed DONE. In that case the local openFPGALoader
1.2.0 build flushed JTAG and waited one second after the FPGA RELOAD
idle clocks in `Gowin::programSRAM`, before `eraseSRAM`. The cause
of the intermittent timeout remains unconfirmed.

The check uses pyserial, clang and LLD. It writes volatile test locations,
checks SDRAM address bits, indirect jumps, XALU, dirty eviction, disk
read-ahead and write ordering, then drains the cache and holds the CPU.
The [stack](cache_stack.S), [dependent store](cache_hold.S) and
[scaled index](cache_index.S) checks exercise adjacent instructions
while a source register or an address waits for an older result.
The [mixed-width regression](cache_mixed.S) also checks 512 pairs of
intermediate results and the final 64 KiB plus 64-byte RAM span against
ISS checksums. It stresses partial writes and split accesses.
Leave the MCU and flash alone. Keep one UART owner and use `board.py hold`
between runs. This resets RV32 and discards any dirty lines. The monitor
also supports `read` while held or drained, aligned sector `write` while
held and `start` at 0x1000. The fixed 1 Mbaud 8N1 [link](link.v) replies
only to requests. CRC protects each packet. The host escapes Ctrl-X
to keep binary payloads out of the debugger terminal.

## PC firmware

Build the runner and PC firmware from the same source. Keep the idle
seed read-only and all disk, RAM and frame artifacts private. Use the
existing image only when no process has it open writable. The same ELF
serves all disks. A board run starts with an empty translation cache at
the reset vector. Only the running firmware can translate guest code.
The host supplies the ELF, PC settings, optional input schedule and
disk sectors. Simulation checkpoints never reach the board.

Use the [firmware build](../../experiments/B1_JIT.md#firmware-build) to set
`RUN` and `FW` with the same options as the Windows differential tests.

### Micro95

Use the 16 MiB raw seed with SHA-256
`4f3f15106c80a18c7e52ca8ec82dd149af3ba9e7872d68d89c53f8217e976db4`.
The emulated device ticks per step and guest RAM match the live RV32
desktop test.

```sh
DISK=private/vhds/micro95.img
"$RUN" r86chip "$FW" --hdd-frozen --hdd "$DISK" --steps 86750000 \
  "$OUT/reference" --ram-mib 28 --clock-ticks-per-step 4 --no-cdrom
"$RUN" r86chip "$FW" --hdd-frozen --hdd "$DISK" --steps 86750000 \
  "$OUT/cold" --board-iss --ram-mib 28 --clock-ticks-per-step 4 --no-cdrom
cmp "$OUT/reference/frame.bin" "$OUT/cold/frame.bin"
python3 -Bu "$B/board.py" run "$FW" "$OUT/board" --runner "$RUN" \
  --hdd "$DISK" --steps 86750000 --ram-mib 28 --clock-ticks-per-step 4 \
  --no-cdrom --compare "$OUT/cold"
```

[board.py](board.py) starts [r86-run](../../sim/pc.rs) with
`--hdd-frozen --board-stdio` and loads the cold RAM image. The host
serves a requested sector through the end of its aligned 2 KiB block.
Only an immediately consecutive read can consume buffered data. Writes,
flushes and nonconsecutive requests discard the remainder. Guest writes
stay in the runner's disposable overlay. `disk.log` tracks actual guest
operations. [Firmware](../../firmware/pc_runtime.rs) records the CPU
boundary and rendered RGBA frame before EBREAK. Readback waits for
cache drain.

The first run checks the ISS against the independent x86 interpreter
at observation boundaries. The second uses `--board-iss` to run the
same reset image as the board, without observation calls. A directory
passed to `--compare` checks the ordered guest disk requests, final
firmware state, complete frame and retired RV32 count. A single
`frame.bin` checks only the display. Both references stay on the host.

The debugger has no hardware flow control. The [link](link.v) shares
one packet buffer between requests and replies. It holds eight sectors
on the Console and four on the Nano. The host limits each disk packet
to four sectors to bound USB bursts.
On a damaged or missing disk reply it checks the request state
and MMIO word counter. A pending request blocks all further MMIO words.
Only an unchanged, still pending request can receive the same answer
again. A packet has at most four attempts. The runner never repeats a
write or flush. The monitor client sends start and reset only once.

For the Start menu, keep these settings and change all three runs to
`--steps 88500000 --replay r86chip/experiments/workloads/micro95-start.keys`.
Use new output directories. Ctrl+Esc goes down at the desktop checkpoint
and both keys are released 250,000 steps later.

### Windows 98 and Windows 2000

Use the [32 MiB PC workloads](../../experiments/B1_JIT.md#reproduce)
with the same runner and ELF. Pass the corresponding frozen disk,
`--steps`, `--ram-mib 32` and `--replay` to `board.py run`. Use the
default CD and clock settings, `--timeout 24000` for long disk service
and the corresponding reference. Omit `--rtl-at` on the board and
in the `--board-iss` run. For the Windows 2000 desktop alone, use
`--ram-mib 32 --steps 3800000000` and omit the replay on every run.
This checkpoint precedes the first input in the full script. The shorter
`--steps 160000000` run uses the same settings without input. Compare
it only with the same early checkpoint, never with a desktop time.

## Timing scope

For Micro95, use the first 250,000-step observation with the complete desktop on
the host interpreter at four ticks per step. The fixed 86,750,000-step
endpoint includes 86,690,162 completed x86 instructions. The benchmark
starts from SeaBIOS. It includes the final render and has no periodic scanout.
`status.json` excludes UART upload and readback from all three durations.

- `seconds_without_disk_wait` is `(cycles - disk_stall) / hz` from release
  through the trap. Only cycles with `disk_request && !disk_ready` are removed.
  IDE emulation, MMIO transfers, SDRAM waits and JIT work remain charged.
- `seconds_with_disk_wait` is `cycles / hz` over the same interval.
  `disk_seconds` is the blocked portion.
- `seconds` is host elapsed time through the drained stop including disk
  service. `memory_busy` overlaps other events. Never subtract it.
- `x86_steps` includes attempts and waits. Use `x86_completed` for
  throughput. `x86_translated` counts completed x86 instructions in
  generated blocks. `retired` includes both RV32 banks, all firmware
  and the runtime translator.

The desktop is a rendered frame with icons and taskbar. The busy cursor
can still be visible. The Start menu check confirms key handling in a
separate cold run. The Windows 98 and 2000 workloads include scripted
waits and application activity. Their totals measure the full scripts.
