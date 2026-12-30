# Frozen PC differential checks

One RV32 hart runs SeaBIOS, the shared Rust x86 interpreter, PC devices
and [resident translator](../design/TRANSLATOR.md). The host runs an
independent copy with the same boot inputs. Guest instructions, page
walks, faults, BIOS calls and VGA rendering execute inside the firmware.
Use the [ISS](../sim/rv32.rs) for instruction semantics and
[the RTL guide](../design/RTL.md) for implementation details. The
[Tang Console guide](../board/tang138/README.md) specifies the physical
Micro95 workload, disk protocol and timing scope.

## Firmware build

Run from the repository root with fresh output directories. Enable Zba, Zbb, Zbs,
native unaligned RAM accesses and relaxation of in-range calls to JAL.
Rust 1.95 warns that `+relax` and `+unaligned-scalar-mem` are unstable.
The [entry code](../firmware/machine_entry.S) keeps relaxation disabled
while initializing gp. Both boards use a higher LLVM inlining threshold.
The [allocator](../firmware/machine_heap.rs) keeps the metadata checks
on free and reallocation in separate functions. When changing compiler
options, include an unsupported ATAPI MODE SENSE page in the checks.
The Windows 2000 workload exercises this path after 460 million steps.

```sh
export CARGO_TARGET_DIR=tmp/target-intern
cargo build --offline --locked --release --no-default-features \
  --features host,mcu,clock-rate,r86chip --bin r86-run
TUNE="-Cllvm-args=-enable-ext-tsp-block-placement=true -Cllvm-args=-enable-post-misched=true -Cllvm-args=-ext-tsp-block-placement-max-blocks=20000 -Cllvm-args=-inline-threshold=500"
CARGO_TARGET_RISCV32IM_UNKNOWN_NONE_ELF_RUSTFLAGS="-C target-feature=+zba,+zbb,+zbs,+relax,+unaligned-scalar-mem $TUNE" \
CARGO_PROFILE_RELEASE_DEBUG=2 cargo rustc --offline --locked --release --no-default-features \
  --features machine,r86chip-flags,clock-rate,mcu --bin r86chip-machine \
  --target riscv32im-unknown-none-elf -- -C link-arg=-Tr86chip/firmware/machine.ld \
  -C link-arg=--relax -C relocation-model=static
RUN=$CARGO_TARGET_DIR/release/r86-run
FW=$CARGO_TARGET_DIR/riscv32im-unknown-none-elf/release/r86chip-machine
```

## Reproduce

Use an idle read-only seed with no writable opener. The Win2000 seed is
`tmp/usb/win2000-clean.vhd`. Set `WIN98` to the mounted read-only Windows
98 VHD. SHA-256 identifiers, in that order, are

```text
33435c5cad4dd95c8bf3e7cb7244d5f86434c6bc6c32ca29c2b9654d15cef3d0
3eb4e7a3eeb13dd21a304ec9f6a90c6c647fc2b7a11164d48ea463a5dd197921
```

```sh
D=$PWD/tmp/r86chip/pc
mkdir -p "$D"
W=r86chip/experiments/workloads
"$RUN" r86chip "$FW" --hdd-frozen --hdd tmp/usb/win2000-clean.vhd \
  --steps 6270196608 "$D/win2000" --ram-mib 32 --replay "$W/win2000-small.keys" \
  --rtl-at 0,160000000,950000000,1360000000,1950000000,2650000000,3800000000,4520000000,5710000000,5870000000,6110000000,6260000000
"$RUN" r86chip "$FW" --hdd-frozen --hdd "$WIN98" \
  --steps 1210196608 "$D/win98" --ram-mib 32 --replay "$W/win98-small.keys" \
  --rtl-at 110000000,130000000,550000000,620000000,710000000,830000000,960000000,1040000000,1120000000,1140000000,1170000000,1180000000,1190000000,1200000000
python3 -B r86chip/experiments/system_rtl.py --out "$D/rtl" "$D"/win*/rtl-*
```

Select only the windows required for an experiment. Omit `--rtl-at`
for the uninterrupted comparison alone. Reuse a build with `--system
PATH/TO/Vr86_system`. The single RAM model supports independent
`--latency` (request wait) and `--beat` (clocks per 32-bit transfer).
Defaults are 24 and 1. A slow example is 48 and 8. Diagnostic write-back
after the trap counts separately.

For the 128 MiB guest comparisons, pass `--ram-mib 136`. Use
`win2000-notepad.keys` through 2,630,196,608 steps and `win98-notepad.keys`
through 930,196,608. A change in memory size changes boot and input timing.

## Live execution

- [Boot and slicing](../firmware/pc.rs) use [one RAM](../design/ADDRESS_SPACE.md), VGA,
  disk first and the repository SeaBIOS ROMs. Time is deterministic.
  The device clock charges six ticks per step after 800 million, one
  before that, plus normal I/O waits. TSC follows guest steps.
- The [runner](../sim/pc.rs) opens both disks frozen with separate
  in-memory overlays. The [firmware](../firmware/pc_runtime.rs) accesses
  one native word port. A command selects a sector followed by 128 data
  words, or requests a flush. The emulator owns IDE commands and timing.
- Input accepts PS/2 set-2 bytes, `mouse-move` and `mouse-button`. Both machines
  stop before the next programmed input. Firmware consumes a length-bounded
  list in the loader area. The host oracle independently applies the
  original events. The scripts open Notepad and type `r86chip 123`.
  The small Win2000 workload clicks inside the edit area. The small Win98
  workload then drags the Welcome window. No save command is sent.
- Compare steps, TSC, EIP, effective EFLAGS, all eight guest GPRs, CR0 and
  CR3 every 4,096 steps or sooner on serial output, input or observation
  boundaries. Compare every guest RAM byte each 10 million steps and at
  the end. Check the final width and every RGBA byte against host scanout.
  `frame.bin` has little-endian u32 width and height followed by RGBA.
  Histograms in `STEP.hist` are cumulative [firmware counters](../firmware/machine_abi.rs).

## From a PC observation to RTL

At zero start from the loaded ELF. At a later 10-million-step boundary
save an exact native RAM image and the live bank-0 registers at the
observation ECALL. The resume PC skips the ECALL. The temporary t6 is
declared clobbered. The [entry code](../firmware/machine_entry.S) and
runtime reestablish guest proofs after hardware reset. Retain compiled
code and RAM metadata. These are same-binary test images. Do not load
them as portable VM snapshots.

Run to the first normal observation at or after 524,288 additional steps,
or the final step if earlier. Record the actual disk words. On a second
ISS pass, check I/O ordering, write payloads, end state and RAM against
the uninterrupted run and independent interpreter. Only then publish
`iss-run.json`. [system_rtl.py](system_rtl.py) runs each checked window
with cold hardware caches. The RTL bench matches accepted I/O words,
terminal trap PC, retirement count and synchronized native and guest RAM
hashes. `window.ram` and `window.io` can contain private guest data.
Keep them local. The `panel` field records a matching 640×340, packed
RGB565 VGA image at the video base on both boundaries. This check does
not implement periodic scanout or delivery to an LCD.

Use [compare_pc.py](compare_pc.py) on two checked runs of one workload.
Give the start steps explicitly, so a missing sample fails the comparison.
The tool checks each RTL result against its own ISS result, then compares
the loader settings, initial guest and video RAM, PS/2 input, disk words,
completion counts, final guest hash and RAM timing. To check final
pixels as well, run [the store monitor](#timing-framebuffer-stores)
on both sides. Add `--same-image`
when only the hardware changed. This also requires identical native RAM
and ISS results. Aggregate clocks per x86 use the sum of completed
instructions across the selected intervals.

```sh
python3 -B r86chip/experiments/compare_pc.py old/win98 new/win98 \
  620000000 710000000 960000000 1140000000 1180000000
```

[Measured intervals](JIT_COST.md) include compilation, services, interpreter
work and device emulation in each sample. A sample with no disk traffic
says nothing about storage throughput. No window measures physical media
latency, interactive input-to-display time or a continuous RTL boot.

### Timing framebuffer stores

Use `--video-box X Y WIDTH HEIGHT` with a `panel: true` PC window.
Coordinates start at the upper left. Build the simulator with this option
once, then reuse it with other rectangles. The [store monitor](../rtl/tests/video_box.sv)
binds to the core in Verilator only. It adds no ports to the board design.

```sh
python3 -B r86chip/experiments/system_rtl.py --out "$D/video-rtl" \
  --latency 48 --beat 8 --video-box 116 70 6 9 "$D/win98/rtl-1140000000"
python3 -B r86chip/experiments/system_rtl.py --system "$D/video-rtl/sys/obj/Vr86_system" \
  --latency 48 --beat 8 --video-box 220 178 5 9 "$D/win2000/rtl-6260000000"
```

The [testbench](../rtl/tests/video_box.h) follows byte enables on committed
cache stores. It checks all 640×340 RGB565 pixels against synchronized RAM.
The top-level `frame_fnv64` covers all 435,200 bytes in display order.
When both replays use the monitor, [compare_pc.py](compare_pc.py)
requires matching final frame hashes even if the rectangles differ.
Rebuild and rerun older monitored images missing the hash.
In `rtl-run.json`, `video_box.first_change` and `last_change` count clocks
from reset release to the first and last value changes inside the rectangle.
Zero means no change. These include temporary changes. `changed_pixels`
counts pixels whose final value differs from the starting image.
`stale_pixels` counts pixels whose final value differs from external RAM
just before the diagnostic write-back. A reader of external RAM alone
can miss updates still resident in the data cache. Neither timestamp
includes display scanout.

## Focused faults

[jit_checks.py](jit_checks.py) runs the same ELF with JIT disabled and
enabled. The guests check memory, code writes, aliases, remaps, narrow
operands, split instructions, paired page walks, string restart, precise
exceptions and interrupt boundaries. The indexed load and PUSHAD cases
check restart after a missing page. The selector case changes a descriptor
behind the same selector. The CL shift case checks a read-only page with
a masked count of zero. Compare final guest RAM hash, GPRs, flags, EIP,
steps and TSC. After a TinyCore JIT preparation, select the affected cases.

```sh
python3 -B r86chip/experiments/jit_checks.py --template tmp/r86chip/tiny-jit \
  --case indexed-load-restart --case pushad-restart --case resident-selectors \
  --case shift-cl-readonly --case link-collision
```
