# JIT capacity calibration

Use this diagnostic when a change to decoding, emission, admission or metadata
might alter how much translated code fits. It measures storage. Use the boot
benchmarks separately for throughput.

## Capture once

On Linux, install the Rust targets `arm-unknown-linux-musleabihf` and, for
`--live`, `aarch64-unknown-linux-musl`. QEMU user mode must provide
`qemu-arm` and, for `--live`, `qemu-aarch64`. The script uses rust-lld and
defaults to `CARGO_TARGET_DIR=tmp/target-intern`. From the repository root,
choose a local read-only seed with no writable VM using it and a new directory.

```sh
python3 benchmarks/jit_capacity/run.py --hdd private/vhds/win2000-clean.vhd \
  --out tmp/capacity-base --live
```

The A32 run uses `r86-run --hdd-frozen`, a 128 MiB guest, network disabled
and 1,260,000,000 deterministic steps. The clock switches to six ticks per step
at 800M. Override `--mem-mib` and `--steps` for a different workload. The
optional `--live` runs the same boot command under Thumb and A64 and saves
each log. QEMU uses the host memory grant for A64 cache selection.
Check the frame hashes and guest endpoints before interpreting differences.

`jit-capacity` enables capacity diagnostics without adding generated profiling
instructions. Linux A32 writes a new file only when `R86_JIT_CORPUS` is set.
Each line contains hexadecimal EIP and RAM offset, decimal A32 code bytes
and hex guest bytes, separated by spaces. Only flat PM32 blocks with zero
CS base and flat writable ES, SS and DS are recorded. Keep the directory
private and outside Git. The corpus contains guest software. It contains no
host pointers or executable JIT output.

## Recalibrate after an emitter change

```sh
python3 benchmarks/jit_capacity/run.py --baseline tmp/capacity-base --out tmp/capacity-after
```

Replay needs just the host Rust toolchain and Python. It checks the original
corpus hash, re-emits the guest blocks without executing them, and compares
the selected rows byte for byte. A change in coverage stops the size comparison
and leaves the new measurements for inspection. Keep the original corpus in
place. Use `--corpus PATH` to measure a standalone corpus or establish a fresh
baseline after moving it. A32 sizes are recorded at capture time. Recapture to
measure an A32 change, a new guest workload, or a new admission policy.

- `manifest.json` stores the sample SHA-256 and commands. Fresh boots also record
  the disk, firmware and binary hashes and occupancy at capacity events.
- `matched.bin` has one byte per line. A one marks the first occurrence of a
  complete shared block, deduplicated by EIP, RAM offset and source bytes.
  All replay backends must consume the same bytes and instruction count.
- `capacity.csv` reports the matched subset, raw code bytes, arena bytes,
  bytes per block and blocks per MiB. The latter is
  `1,048,576 × matched_blocks / arena_bytes`. Compare more than one guest
  phase before changing a default. A32 determines the input boundaries.

## Interpreting a limit

- **A32** can exhaust either block records or executable bytes. Include
  negative entries in the live record count. Inspect `records` versus `code`
  events before raising a limit.
- **Thumb** reserves word-aligned source and code separately in the arena.
  Its four-way block index can evict a live entry while the arena still has
  space. Check `evicted_total` and `records` together. A density estimate
  alone cannot size the index.
- **r86chip** reports native words in bytes. The [runtime cache](../../r86chip/jit/cache.rs)
  also reserves an eight-byte refund record per four-byte word. Budget three
  times the code capacity for the two arrays. The admission index is separate.
  Replay omits the runtime's speculative successor compilation.
- **A64** reports emitted bytes before packing, alignment and entry tables.
  Use live `tables` per MiB and the reported code capacity to estimate the
  entry pool. Each dense table uses 16 KiB. Watch the independent page-record
  limit too. A partial last generation may have atypical density.

`compiled_total` in a reset log is cumulative. Difference consecutive counts
for generation sizes. `bytes`, `records`, `pages` and `tables` describe that
generation immediately before reset. Check the final A64 snapshot separately.
No diagnostic changes cache limits.
