# XNEXT on the one-bank ISS

The opt-in [instruction](../sim/rv32.rs) and [tests](../sim/rv32_tests.rs)
measure the cost of a fixed dispatch convention in the shared Nano
interpreter. The default ISS and the boards reject this word. Keep the
experimental ELF off hardware.

[xnext.py](xnext.py) places the vector at the first aligned address
after the reviewed RV32 load image. It derives all 256 destinations
from LLVM's primary switch, including cold handlers. No
guest code, execution profile or disk enters this step. At run time the
interpreter reads current x86 bytes on every dispatch. The existing
handlers still execute the instruction, process remaining prefixes,
handle faults and account for guest time.

The compiler keeps the live Cpu in s2 and the empty segment override in
s9. Each native slot starts with the original override reset and EIP store.
It supplies a3 and s11 only where the handler can read them before
overwriting them. The old indirect target in a0 is dead at every entry.
The header can load the native Cpu EIP before testing the budget because
the Cpu stays resident and the budget exit restores s4 before using it.
A window miss resets the override before rejoining the original recall
and software fetch path. A successful recall retries without another debit.

## Reproduce

From the repository root, use the `CARGO_TARGET_DIR` and target Rust
flags from the [Nano build](../board/nano20/README.md#build), then run
its firmware `cargo rustc` command. The measured link used rustc 1.95.0,
LLVM 22.1.2. Set `DISK`
to the idle [frozen seed](../board/nano20/README.md#windows-31).
The binder checks the load image and headers before writing a new file.
Recheck the compiler ABI and control flow if the link changes.

```bash
set -eu
export CARGO_TARGET_DIR=tmp/target-intern
FW=$CARGO_TARGET_DIR/riscv32im-unknown-none-elf/release/r86chip-machine
mkdir -p tmp/r86chip
OUT=$(mktemp -d tmp/r86chip/xnext.XXXXXX)
cargo test --locked --offline --release --no-default-features \
  --features r86chip-iss-xnext --bin r86chip-sim -- xnext_ fetch_window_
cargo build --locked --offline --release --no-default-features \
  --features host,tang-nano20k,r86chip-iss-xnext --bin r86-run
RUN=$CARGO_TARGET_DIR/release/r86-run
python3 -B r86chip/experiments/xnext.py "$FW" "$OUT/next.elf"
args=(--hdd-frozen --hdd "$DISK" --steps 30000000)
opts=(--ram-mib 8 --clock-ticks-per-step 4 --no-cdrom)
"$RUN" r86chip "$FW" "${args[@]}" "$OUT/base" "${opts[@]}" --board-iss --dvi
"$RUN" r86chip "$OUT/next.elf" "${args[@]}" "$OUT/new" "${opts[@]}" --board-iss --dvi
for f in disk.log config.bin frame.bin; do cmp "$OUT/base/$f" "$OUT/new/$f"; done
"$RUN" r86chip "$OUT/next.elf" "${args[@]}" "$OUT/check" "${opts[@]}" --rtl-at 0,10000000,20000000
cmp "$OUT/check/frame.bin" "$OUT/new/frame.bin"
```

Use fresh output directories and the same Nano replay files for the
39M and 59M runs. Set `--rtl-at` to 30000000 and 50000000 respectively
for the paired runs. This option also exports windows. No RTL ran here.

## Results

Each cold row includes startup, all firmware work and final rendering.
Ratios use completed x86 instructions from [the ABI](../firmware/machine_abi.rs).
The disk stream, firmware result and frame matched byte for byte.

| Cold endpoint | Completed x86 | Base RV32 | XNEXT RV32 | RV32/x86 before → after | Fewer RV32 |
|---|---:|---:|---:|---:|---:|
| Program Manager | 29,939,508 | 1,952,804,404 | 1,713,255,332 | 65.225 → 57.224 | 12.27% |
| File Manager | 38,938,930 | 2,647,656,110 | 2,337,291,341 | 67.995 → 60.025 | 11.72% |
| Notepad with input | 58,937,917 | 5,397,385,444 | 4,941,844,898 | 91.577 → 83.848 | 8.44% |
| Pooled, including three boots | 127,816,355 | 9,997,845,958 | 8,992,391,571 | 78.220 → 70.354 | 10.06% |

The independent host comparisons matched RAM, frames and respectively
12,086, 14,285 and 19,201 CPU observations. Summing only paired intervals
after the first input at 30M attempts, File Manager used 619,695,894
versus 690,511,591 words over 8,999,422 completions (10.26% fewer).
Notepad used 3,215,536,632 versus 3,431,528,106 over 28,998,409 completions
(6.29% fewer). These mixed-mode runs do not establish the
[32-bit workload target](../design/INTERPRETER.md#performance-objective-and-acceptance).

The [size tool](native_size.py) sees the original sections. Add the
4,232-byte executable LOAD for slots, exits and shared tails. Including
it, the loop occupies 60,932 bytes, interpreter 294,888, conservative
body 301,216 and firmware executable code 769,572. Separate CPU, native
leaf, MMU and firmware read-only data sizes remain 6,072, 256, 25,560
and 341,120 bytes. Measured ELF SHA-256 values follow.

```text
e4e1c4d99d1a1430d53c42a4b0e722e94cfba004e0262b1db0f7b00bc247fef3  base
9cc6756c7cb08413fbb1d8a2882c88c3758f5489eead08092aa4a87d01d92cc4  next
```

## Hardware questions

The desktop run reached 29,349,501 slots, 1,439,898 refill exits and
8,080 budget exits. A single GPR write port would have to schedule
57,854,035 writes beyond the first per XNEXT. The two stores at each
slot leave the port free. Forwarding, stalls and precise traps still
require RTL verification.

At 60 MHz, a 40-second desktop allows 2.4 billion active clocks.
At this retirement count that requires an average of 1.40084 clocks
per word or less, 3.79% above the
[measured baseline](../board/nano20/README.md#measured-interpreter-baseline).

The [host counters](../sim/xnext_stats.rs) score charged backedges after
resolution. A 512-entry table indexed by the previous three successful
native slot addresses predicted 72.89%, 70.19% and 69.55% of targets.
Reusing only the last target predicted 5.89%, 5.58% and 4.02%.
Neither estimate models fetch latency, target availability or contention.
No prediction changes execution. The extra instruction footprint, pipeline
cost and routed clock remain open.

A separate demand-only LRU trace using the Nano geometry raised estimated
instruction misses from 5.78M to 7.10M on the desktop and from 26.42M to
30.28M through Notepad. Corresponding data misses fell from 3.13M to
3.01M and 5.25M to 5.13M. These estimates exclude speculative fetches,
refill latency and video arbitration.
