# r86chip

One in-order RV32IM core runs the shared Rust PC, x86 interpreter and
translator. One execution thread owns the machine. The current FPGA
target is the Sipeed Tang Retro Console 138K. Budget the **core, tables,
prediction and cache controllers together** at 15,000 LUT4 sites, with
10,000 preferred. Count block RAM and the board interfaces separately.

## Current system

- The [Rust ISS](sim/rv32.rs) defines the private ISA. Follow the
  [Guide](#guide) before changing it. Use [ISA.md](design/ISA.md) to
  find tests and consumers.
- [Bank 0](design/TRANSLATOR.md) runs firmware. The second register bank
  keeps guest registers live across native blocks. Both share the
  [same RV32 memory view](design/ADDRESS_SPACE.md). Guest loads and stores
  use explicit [segment and page proofs](design/GUEST_MEMORY.md).
- The translator shares the RV32 admission policy, decoder, physical
  write tracking and block index. It links hot CS32 code on the same
  source page. [Invalidation](design/CODE_CACHE.md) retires unchecked
  links. The [runtime](design/RUNTIME.md) handles cold code, events, I/O
  and exceptions through the existing PC. Real mode, VM86 and CS16 stay
  in the shared interpreter.
- [System.scala](rtl/src/main/scala/r86chip/System.scala) connects the
  [six-stage pipeline and caches](design/RTL.md) to a single burst
  RAM port and an uncached word port. The default system has two banks,
  256 KiB I and 64 KiB D.
- [Windows validation](experiments/B1_JIT.md) distinguishes uninterrupted
  firmware execution on the ISS from individual RTL windows.
  [Cost and fit](experiments/JIT_COST.md) covers routed occupancy and
  TinyCore comparisons. [Open work](TODO.md) includes real external RAM,
  display and interactive measurements. There is no board boot result.

## Checks

Choose the checks that exercise the change. Run from the repository root.

```sh
export CARGO_TARGET_DIR=tmp/target-intern
SIM=$PWD/$CARGO_TARGET_DIR/release/r86chip-sim
OUT=$PWD/tmp/r86chip/check
cargo test --locked --release --no-default-features --features r86chip --bin r86chip-sim -- --test-threads 1
cargo build --locked --release --no-default-features --features r86chip --bin r86chip-sim
python3 -B r86chip/experiments/rtl.py --out "$OUT/rtl" --simulator "$SIM"
python3 -B r86chip/experiments/xlate_rtl.py --rtl "$OUT/rtl" --simulator "$SIM"
python3 -B r86chip/experiments/cache_rtl.py --out "$OUT/cache" --simulator "$SIM"
python3 -B r86chip/experiments/system_rtl.py --out "$OUT/system" --gowin
```

[rtl.py](experiments/rtl.py) checks retirement, trap and RAM against a
sequential oracle. Add `--four-state` to check unknowns with Icarus.
[xlate_rtl.py](experiments/xlate_rtl.py) checks translator words.
[cache_rtl.py](experiments/cache_rtl.py) varies capacity and burst stalls.
[system_rtl.py](experiments/system_rtl.py) runs firmware and optionally
routes the timing probe. Use the pinned Chisel build under `rtl/`,
Verilator, Icarus, GW5A-capable Yosys and the Rust
`riscv32im-unknown-none-elf` target.

# Guide

- The Rust instruction interpreter (ISS) is the executable gold standard for
  the chip's ISA. The current model is `Core::new` and `Core::step` in
  [r86chip/sim/rv32.rs](sim/rv32.rs), with its observable-behavior tests
  in [rv32_tests.rs](sim/rv32_tests.rs). Chisel implements this model;
  prose, generated RTL and auxiliary test oracles do not define competing ISAs.
- When changing the ISA, first change the Rust ISS and its focused tests, then
  update affected firmware/emitter users and validate them on the ISS, then
  change Chisel. Compare the resulting RTL with the ISS using the same native
  binaries and architectural observations. Diagnose disagreements; do not
  change expected results merely to match RTL. Correct model bugs in the ISS
  first, with a regression case.
- Keep the ISS readable as the instruction-set documentation: explain each
  added instruction, its encoding and operands, state changes, ordering and
  fault cases alongside the implementation. Document register ownership,
  memory visibility and model-versus-hardware assumptions. Update these comments
  with every ISA change before updating the hardware.
- Other documents must link to the ISS for instruction encodings, semantics
  and architectural state instead of maintaining duplicate normative tables.
  Keep rationale, software policy, microarchitecture, measurements and build
  instructions in documents. Label proposed extensions as proposals until they
  exist in the ISS. The functional model does not establish hardware latency,
  resource use or timing closure.
- Backward compatibility is not a requirement for our private ISA, firmware
  ABI or prototype APIs. Do not preserve obsolete encodings, modes or fallback
  paths for compatibility. Update consumers and rebuild firmware/generated code
  when the model changes; historical experiment records are evidence, not
  compatibility obligations. Required RV32 and guest x86 semantics still apply.
- For the chip's accelerated interpreter, fetch and decode the original x86
  bytes on every execution. Do not introduce a decoded-instruction cache to
  meet its instruction-count target. Ordinary byte caches and software-filled
  guest translation tables are allowed; the separate JIT path remains separate.
  Target an average of at most 20 retired native instructions per completed
  interpreted x86 instruction on representative 32-bit OS workloads. Count fetch,
  decode, dispatch, execution and amortized misses/services, and report cycles
  and whole-machine costs too. Do not substitute ALU-only measurements for this
  target or hide software work inside an unmeasured long-latency instruction.
  The core budget is now 15,000 LUT4s (see the status above); 300 MHz and 100 x86
  MIPS are targets, not established timing or permission to inflate the core. The intended memory
  acceleration needs a small software-filled guest TLB; a hardware page walker
  is not required. Fix workloads, endpoints and counting rules before measuring;
  use total native / total guest counts, including misses and fallbacks. JIT
  execution cannot satisfy the interpreter target. See
  [the objective and acceptance criteria](design/INTERPRETER.md#performance-objective-and-acceptance).
- Follow **different instructions, different views**:
  the opcode selects the native or guest view, and the relevant architectural
  state qualifies the operation. Native RV loads/stores retain native meaning
  in interpreter, generated code and software services alike. Guest operations
  must match the current x86 access context; changes invalidate stale TLB proofs.
  Keep firmware/r86 runtime addresses separate from guest linear/physical
  addresses. A miss must reach software at a precise boundary, never silently
  use a guest address as a native pointer. Standalone interpreter firmware can use one RF bank.
  The translator uses two. Banking saves context and never selects the
  address space, x86 mode, privilege or rollback. See the
  [design principle and its limits](design/ADDRESS_SPACE.md#different-instructions-different-views).
  XLD/XSW, published guest-context/segment proofs and a same-bank software
  service have tested ISS/Chisel implementations. The current single Rust
  interpreter uses XALU status calculation, XTLOOK translation primitives and
  qualified XLD reads and fresh instruction-byte fetches. Fetch X proofs come
  from the shared software fetch cache and follow its invalidation lifetime.
  Word/dword immediates and displacements use the ISS-defined same-page fetch
  form; the existing ModR/M decoder uses that same leaf. Cross-page or rejected
  fetches continue through the original software helper with precise EIP/faults.
  Data and fetch proofs have separate hardware capacity and explicit fill
  instructions; publication replaces only its selected view, never unions
  permissions. Shared context/window changes and software invalidation retire
  both views as defined by the ISS.
  The existing 32-bit address helper also consumes the ISS-defined bounded
  effective-address primitive. It reads fresh addressing bytes and the actual
  `Cpu.regs` native array, not a second guest frame. Rust applies segment
  overrides, performs operand accesses and commits x86 state. Rejection stays
  within that helper; POP-memory's updated-ESP case keeps its software path.
  XLD miss service returns within one inline-asm boundary
  to the same Rust memory operation. Stores retain shared write notifications;
  fused XSW remains a separately tested hardware building block.
- Keep **one x86 interpreter and one semantic implementation**. All x86 modes
  share `src/x86/interp.rs`; select chip leaf primitives at build time with
  `r86chip-native`. Do not introduce a second assembly decoder/dispatch loop,
  an accelerated-subset engine, a second live GPR/flags frame, or whole-x86-step
  fallback between interpreters. Uncommon instructions remain handlers in the
  same interpreter. A memory miss continues that operation through the existing
  walker/MMIO/fault path, without refetching/redecoding the instruction. The
  separate JIT experiment is not another interpreter.
- Keep hardware EFLAGS scratch state local to a primitive; `Cpu` owns committed
  x86 flags. Hardware translation proofs must follow software cache privilege,
  context, permission revocation and invalidation lifetimes. Do not flush/rebuild
  them after each software operation. The first integration leases both tables
  for a batch and flushes at entry; all additional work remains measured. See
  [interpreter policy](design/INTERPRETER.md).
- Keep the r86chip interpreter compact. Use **256 KiB** as an initial size
  target, not a hard cap that justifies a measured execution regression.
  Select code growth by benefit: retain specialization/inlining only when
  matched full-workload results show a clear gain worth its added text; do not
  preserve every expansion or undo useful ones indiscriminately. Report native
  counts and available same-binary RTL cycles alongside bytes. Count cold paths,
  inlined helpers and reachable compiler-outlined blocks, excluding separately
  linked MMU/device code; include CPU-state/native-leaf helpers conservatively.
  Use `r86chip/experiments/native_size.py` and report main-loop and whole-firmware
  sizes separately. Renaming/moving helpers or dropping guest behavior is not
  a size optimization.
