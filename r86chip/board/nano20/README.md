# Tang Nano 20K

The [board](https://wiki.sipeed.com/hardware/zh/tang/tang-nano-20k/nano-20k.html)
uses a GW2AR-LV18QN88C8/I7, a 27 MHz oscillator and 8 MiB of
[in-package SDR SDRAM](https://dl.sipeed.com/fileList/TANG/Nano_20K/6_Chip_manual/DS226E-GW2AR%20series%20of%20FPGA%20Products.pdf#page=18).
[sdram.v](sdram.v) transfers each 32-byte line in one 32-bit BL8 burst.
The forwarded SDRAM clock is inverted. Capture DQ on the falling CPU
edge and register the result on the next rising edge. A core timing
report cannot qualify the external data path.

The [one-bank core](../../sim/rv32.rs) runs the shared interpreter
with bounded instruction fetch and arithmetic status operations. It
has a 512-set two-way branch target table. Both caches use block RAM
throughout, including tags, dirty bits and replacement state.
The 48 KiB instruction cache has three ways and the 16 KiB data cache
has two. Both use 32-byte lines. The [packed metadata](../../design/RTL.md)
fits with the monitor and tables in 46 BSRAMs. There is no
guest code generation. See the [memory layout](../../design/ADDRESS_SPACE.md#one-physical-memory-for-the-pc).

The [monitor](../tang138/monitor.vh), memory bridge, disk protocol and
host tools are shared with the [Console](../tang138/README.md).
The Nano has its own signature, capacity and debugger selection.
Use one UART owner at 1 Mbaud. The host serves a frozen disk, supplies
optional PS/2 events and reads a reference frame after cache drain.
The FPGA drives DVI through the HDMI connector. There is no audio,
physical keyboard or TF interface.

## Video and self-test

[top.v](top.v) uses the second PLL for 324 MHz and a divide-by-five
pixel clock. The [pin pairs](nano.cst) follow the
[Sipeed constraints](https://github.com/sipeed/TangNano-20K-example/blob/main/hdmi/src/hdmi.cst).
[video.v](video.v) uses a 1024×768 raster with 1344 clocks per line,
806 lines, negative syncs and 64.8 MHz pixels (59.82 Hz). See the
[DMT timing](https://github.com/torvalds/linux/blob/master/drivers/gpu/drm/drm_edid.c#L359-L362).
The image is centered without scaling. The serializer sends bit zero
first on blue, green and red according to [DVI 1.0](https://glenwing.github.io/docs/DVI-1.0.pdf#page=29).

With `--dvi`, [firmware](../../firmware/pc_runtime.rs) publishes the
mode and palette. DMA reads the existing linear, tightly packed 8-bit
indexed VRAM in 32-byte bursts. The offset and width must be multiples
of 32 and the complete source must fit VRAM and the raster. Other modes
including DOS text produce black. Live updates reach SDRAM on eviction.
There is no page flip or cache drain per refresh. At the final EBREAK
the CPU drains dirty lines, and the monitor waits for complete scans.

[tmds.v](tmds.v) decodes the three **actual encoder outputs** before
the OSER10s. It checks the raster, counts FIFO underruns and computes
CRC-32 on RGB bytes in display order including black borders. The host
compares the last complete scan with a separately rendered frame.
These counters cannot check the serializers, connector, cable or sink.
Use a display for a physical link check. To exercise the encoder,
palette, clock crossing and starvation recovery without a board, run
the following after setting `N` and `OUT` as below.

```sh
verilator --cc --exe --build --top-module nano_video --Mdir "$OUT/vsim" \
  -Wno-WIDTH "$N/video.v" "$N/tmds.v" r86chip/rtl/r86_ram.v "$N/video_test.cpp"
"$OUT/vsim/Vnano_video"
```

For the four differential pairs, set `GOWIN_IDE` to the installed
`IDE` directory. This simulation exercises clock enable, reset release,
bit order and lane alignment through the vendor models.

```sh
iverilog -g2012 -s serializer_test -o "$OUT/serial" "$N/serializer_test.sv" \
  "$N/serializer.v" "$GOWIN_IDE/simlib/gw2a/prim_sim.v"
vvp "$OUT/serial"
```

## Build

Run from the repository root. Use a fresh directory, cached Chisel
dependencies and the installed Gowin Education CLI. The build does
not access USB. The core runs at 60 MHz. The build sets maximum fanout
to 64 and checks the applied setup uncertainties of 1.700 ns for the
core and 0.950 ns for pixels. Require zero setup and hold violations.
The [board checks](../tang138/check.py) also exercise dependent
register reads across stalls. A clean timing report alone did not
predict correct behavior on all physical builds.

Align RV32 firmware functions to the 32-byte instruction cache line.
The [shared allocator](../../firmware/machine_heap.rs) keeps header
checks separate from the code that uses the payload.

```sh
export CARGO_TARGET_DIR=tmp/target-intern
export CHISEL_FIRTOOL_PATH="$HOME/.cache/llvm-firtool/1.146.0/bin"
N=r86chip/board/nano20
B=r86chip/board/tang138
OUT=$PWD/tmp/r86chip/nano
python3 -B "$N/build.py" "$OUT/build"
cargo build --locked --offline --release --no-default-features \
  --features host,tang-nano20k --bin r86-run
export CARGO_TARGET_RISCV32IM_UNKNOWN_NONE_ELF_RUSTFLAGS="-C target-feature=+zba,+zbb,+zbs,+relax,+unaligned-scalar-mem -Cllvm-args=-enable-ext-tsp-block-placement=true -Cllvm-args=-enable-post-misched=true -Cllvm-args=-ext-tsp-block-placement-max-blocks=20000 -Cllvm-args=-inline-threshold=500 -Cllvm-args=-align-all-functions=5"
CARGO_PROFILE_RELEASE_DEBUG=2 cargo rustc --locked --offline --release \
  --no-default-features --features tang-nano20k --bin r86chip-machine \
  --target riscv32im-unknown-none-elf -- -C link-arg=-Tr86chip/firmware/machine.ld \
  -C link-arg=--relax -C relocation-model=static
RUN=$OUT/r86-run
FW=$OUT/machine.elf
cp "$CARGO_TARGET_DIR/release/r86-run" "$RUN"
cp "$CARGO_TARGET_DIR/riscv32im-unknown-none-elf/release/r86chip-machine" "$FW"
```

## Windows 3.1

Use the idle raw seed with SHA-256
`4b2393266beeb1daf32c653923a41a57fb93a72d0bb49f13ad9497fdca56e1e3`.
Keep the disk, RAM images and captures private. The guest gets 4 MiB.
Use a fresh output directory per workload. The checkpoints are
Program Manager at 30,000,000 attempts, File Manager at 39,000,000 and
Notepad with typed text at 59,000,000. Keep the same firmware, seed,
clock and RAM settings.

```bash
STEPS=30000000
args=(--ram-mib 8 --no-cdrom --clock-ticks-per-step 4)
if [ "$STEPS" = 39000000 ]; then
  args+=(--replay r86chip/experiments/workloads/win31-open.keys)
elif [ "$STEPS" = 59000000 ]; then
  args+=(--replay r86chip/experiments/workloads/win31-notepad.keys)
fi
"$RUN" r86chip "$FW" --hdd-frozen --hdd "$DISK" --steps "$STEPS" \
  "$OUT/reference" "${args[@]}" --rtl-at 0,10000000,20000000
"$RUN" r86chip "$FW" --hdd-frozen --hdd "$DISK" --steps "$STEPS" \
  "$OUT/cold" "${args[@]}" --board-iss --dvi
cmp "$OUT/reference/frame.bin" "$OUT/cold/frame.bin"
python3 -B r86chip/experiments/system_rtl.py --tang "$OUT/build" "$OUT"/reference/rtl-*
```

The first run checks the interpreter against host execution at CPU
boundaries, then compares RAM and the frame. The uninterrupted ISS
run uses the exact board image. The optional RTL replays check RAM,
MMIO and retirement through the SDRAM command model.

Use the Nano serial number from its `20K_s_FRIEND` by-id link.
Close its UART before JTAG. Program FPGA SRAM only. Check the full
loader result before opening the UART. The observed final configuration
status was `00006020`. The check overwrites volatile test locations.

```bash
(cd "$OUT/build" && sha256sum --check nano.sha256)
openFPGALoader -v -b tangnano20k --usb-serial-num "$SERIAL" -m "$OUT/build/project/impl/pnr/nano.fs"
python3 -B "$B/board.py" --nano20k status
python3 -B "$B/check.py" --nano20k
python3 -B "$N/pattern.py"
python3 -B "$B/board.py" --nano20k video
python3 -Bu "$B/board.py" --nano20k run "$FW" "$OUT/board" \
  --runner "$RUN" --hdd "$DISK" --steps "$STEPS" "${args[@]}" --compare "$OUT/cold" --verify --dvi
```

The standalone pattern writes volatile memory while the core is held,
starts the CPU and verifies a 256-color image with CRC-32 `286f8289`.
It returns the CPU to hold while the raster continues. Use `video`
between runs with no other process on the UART.

Require an exact match for the disk operation stream, firmware state,
RGBA frame and native retirement count. All JIT and bank-1 counters
must be zero. Use [the same timing rules as the Console](../tang138/README.md#timing-scope).
The firmware renders the frame before stopping. Upload and UART frame
readback are outside the measured interval. Between completed runs
`python3 -B "$B/board.py" --nano20k hold` holds only the RV32 core.

## Measured interpreter baseline

Source `ec93f95`, 60 MHz, indexed DVI, 1 Mbaud, frozen seed and cold
checkpoints above. Active clocks exclude only disk stalls. Both ratios
use completed x86 instructions. RV retirement includes the firmware,
device work and final frame rendering. All three runs matched the ISS
and reported zero translated instructions and zero DVI underruns.

| Checkpoint | Completed x86 | Retired RV32 | Active clocks | RV32/x86 | Clocks/x86 | Active s |
|---|---:|---:|---:|---:|---:|---:|
| Program Manager | 29,939,508 | 1,952,804,404 | 2,635,771,689 | 65.225 | 88.037 | 43.930 |
| Program Manager repeat | 29,939,508 | 1,952,804,404 | 2,635,754,130 | 65.225 | 88.036 | 43.929 |
| Notepad with input | 58,937,917 | 5,397,385,444 | 7,363,092,516 | 91.577 | 124.930 | 122.718 |

The Program Manager ISS replay of this ELF executed the primary opcode
table jump 32,308,043 times in 30,000,000 attempts. Prefixes can return
to the same dispatch. The index mask, scaled add, table load and indirect
jump account for 129,232,172 RV32 instructions (6.62% of retirement).
This mixed-mode boot measures the board. The [32-bit interpreter
objective](../../design/INTERPRETER.md#performance-objective-and-acceptance)
uses a separate workload corpus.
