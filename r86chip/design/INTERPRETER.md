# Raw-byte interpretation: instruction budget and next accelerators

User constraint: **read and decode the original x86 bytes on every
execution; no decoded-instruction cache**. The current objective is an average
of **at most 10 retired native instructions per completed interpreted x86
instruction**, for representative 32-bit protected-mode OS work. Follow
[different instructions, different views](ADDRESS_SPACE.md#different-instructions-different-views).
Measure JIT execution separately. Keep the core and caches inside the
[project budget](../README.md). The [ISS](../sim/rv32.rs) defines the
native leaves and the [guest-memory interface](GUEST_MEMORY.md).

## Performance objective and acceptance

Build and validate the accelerated interpreter using one RV32 instruction
stream: native operations for firmware/r86 state, explicit guest operations
qualified for current x86 state, software-filled guest translation, and a
service ABI that does not require RF-bank swaps. Change the ISS and its tests
first, validate software consumers, then implement Chisel and compare the same
native binaries and architectural observations.

The measured target is:

```text
total retired native instructions / total completed interpreted x86 instructions <= 10
```

- Fix representative 32-bit protected-mode workloads, guest inputs, measurement
  endpoints and counting rules before optimizing. Cover kernel and user work,
  paging, integer/memory/control-flow mixes and real software, consistent with
  the Windows 98/2000/XP focus. The input/endpoint set is now pinned in
  [interpreter-corpus.json](../experiments/workloads/interpreter-corpus.json):
  TinyCore boot, the subsequent real i386 Lua/shell/I/O workload, and ReactOS
  firmware boot through the complete language-selection dialog. ReactOS is an
  NT-style workload, not a Windows 98/2000/XP compatibility result. Report mode
  and CPL splits, individual workloads and aggregate counts. Do not drop slow
  intervals or change inputs/endpoints after seeing accelerated results;
  isolated NOP/ALU loops are diagnostics, not acceptance workloads.
- Count fresh-byte fetch/decode, dispatch, operand access, execution, guest
  EIP/time/event accounting, and all native work in TLB refills and software
  fallbacks within the measured interval. Ordinary byte caches are allowed;
  cached decoded instructions and JIT execution cannot satisfy this goal.
- Report each workload and the ratio of aggregate counts, not an unweighted
  average of per-opcode ratios. Report REP iterations, faults and retries
  separately from completed guest instructions; do not inflate the denominator
  with service retries. Separate startup measurements from steady execution
  and also report whole-machine costs with their exact scope.
- Compare guest registers, flags, memory and observable behavior with the shared
  interpreter, including precise faults, mode/context changes and code writes.
  Hardware coverage is optional for rare modes; their software cost still counts
  when they occur in a measured workload.
- Report RTL clocks, service frequency, coverage and synthesis resources as
  well as native word counts. Report the complete latency of each operation.
- Use **256 KiB** as an initial linked native interpreter size target, including
  cold paths. The subsequent user direction is to select code
  growth by demonstrated benefit, rather than enforce this cap through slower
  execution or undo every useful expansion. Retain larger code only for a clear
  matched full-workload gain that justifies its size; include native counts and
  available same-binary RTL clocks. This size target excludes separately linked
  MMU and device functions, but includes helper code inlined into the interpreter.
  Include reachable compiler-generated `OUTLINED_FUNCTION_*` bodies: counting
  only named Rust functions undercounts size-optimized builds. The
  [linked-size tool](../experiments/native_size.py) follows those references
  transitively and includes separately linked CPU-state/native-leaf helpers
  in its conservative budget check, including Rust trait methods such as cold
  exception formatting. Report whole-firmware `.rodata` separately;
  this text budget is not a total firmware memory budget.
  Report the complete interpreter text, main loop, separate CPU/MMU text and
  whole firmware `.text` distinctly; the main loop alone is not the budget.
  Deduplicate symbol aliases by linked address/size and record the exact ELF
  and build options. Do not claim compliance by renaming/moving interpreter
  helpers, omitting guest semantics or counting only the accelerated handlers.
  Prefer removing duplicated work and cold-code expansion; specialization and
  inlining must earn both their execution cost and their code-size cost.

This objective has not been achieved. The current probe and measurements below
establish building blocks and a baseline, not a complete accelerated interpreter.

## One interpreter, build-time leaf primitives

All guest modes use the shared interpreter in `src/x86/interp.rs`.
The compiler specializes its loop on the batch stop rule. Nano needs
only the continuous loop. Console also uses the control-boundary
loop to return to the translator after a cold transfer.
On RV32 the [PC build](../experiments/B1_JIT.md)
selects `r86chip-flags`. It uses chip arithmetic for interpreted
instructions. XCOND.R evaluates Jcc, CMOVcc and SETcc directly from
the interpreter's EFLAGS and the opcode. It does not rely on status
left by an earlier native operation. The chip PC build also publishes the current software
fetch cursor to the [bounded pointer instructions](../sim/rv32.rs) at
outer batch entry and on refill. The CPU owns the cursor across JIT
handoffs within that batch. The cursor includes earlier offsets on the
same approved page down to CS offset zero. Cursor invalidation revokes
all widths together. XWADDR returns an address for a normal load.
An immutable firmware page can supply a cursor after a successful
execute translation. The ROM token stays out of the RAM fetch cache
and translator. A mapping change also revokes a cursor when the fetch
cache is empty.
The board builds use [XWOP and XWBYTE](../sim/rv32.rs) to read fresh bytes
directly. XWOP applies bounded size prefixes to the current CS default.
The decoder uses the sign bit for LOCK, tested in the affected handlers.
The continuous loop packs the last F2/F3 prefix into two spare bits.
The control-boundary loop keeps it separate for the per-opcode exit test.
On a software fetch-cache hit, XWSAVE records the checked RAM span.
On a window miss XWRECALL can reinstall a matching span. Retry XWOP
for an opcode or read the operand byte through the returned pointer.
The hardware retains no opcodes, operands or decoded instructions.
Clearing the cursor revokes all saved spans. Batch entry republishes
the software cursor.
The ordinary decoder continues at any remaining prefix. Keep EIP after
the last opcode live across dispatch for the first operand. The 0F path
recovers 66h presence from the effective operand size and the CS default.
The opt-in [XNEXT experiment](../experiments/XNEXT.md) measures fixed
native entry slots on the one-bank ISS. It leaves the board ISA unchanged.
The [XWEA adapter](../interp/mod.rs) reads the current GPR array and
instruction bytes, then returns the offset, default segment and consumed
length. Rust applies the segment override. A miss leaves the same
operation to the shared software path with its original fault order.
The JIT keeps its translation tables. Export bank 1 before interpreting.
Services that resume a resident invocation must preserve its status.

The chip interpreter counts attempted instructions with the batch
countdown. Publish elapsed TSC ticks before a timestamp observer and
at every exit, including faults, interrupt boundaries and JIT handoffs.
The bus sees the timestamp before each instruction.

Both board builds bind one hart to one machine. The default interpreter
uses [XPROBE](../sim/rv32.rs) for scalar and
stack addresses. [The adapter](../interp/probe.rs) installs the ordinary
RAM aperture and segment descriptors at start and after a cold reset.
Only aligned whole-page grants for the current access privilege enter
the hardware table. A software refill replaces the matching hardware
slot, including on a rejected grant. A privilege change or revocation
can discard extra hardware entries. A current-privilege scalar hit in
the software cache republishes its aligned RAM grant, including write
permission only when the write tag also matches. JIT refill queries
leave the row alone until the service determines the final grant.
Single string elements use the same helpers as scalar reads and writes.
Segment loads publish the new rights, base and limit together.
Unsupported descriptors miss.
Firmware accepts only pointers below bit 31. This excludes the miss
sentinel and covers the full native RAM aperture on both boards.
Use the result immediately through the existing backing-token accessors
and write notifications. POP, near RET, LEAVE and current-stack frame
reads share the stack probe. RET validates the target before changing
the stack pointer. On a miss, continue the same decoded operation
through the ordinary segment and MMU checks.

For standalone interpreter measurements, `r86chip-native` adds the
memory primitives described below. A hardware miss continues the current
access through the software cache, walker or MMIO handler. Each instruction
is decoded once. [interpreter_checks.py](../experiments/interpreter_checks.py)
compares either build with software. Pass `--arithmetic-only` for a
`r86chip-flags` template. This build uses XWEA with the bounded fetch
window. The `machine,r86chip` reference uses the software ModR/M decoder.

Bus instruction-origin attribution is a build-time diagnostic, selected by
`bus-instruction-context`. The ordinary `host` build enables it; chip firmware
can opt in. Firmware without it still preserves unclaimed-access behavior,
target-page counters and bounded warning records, but need not calculate/store
an otherwise unused diagnostic CS.base+EIP on every interpreted instruction.
This is the same interpreter and bus implementation, with no runtime mode test.

`Cpu` owns EFLAGS. The [arithmetic adapter](../interp/mod.rs) passes
the original operands to XALU.C and loads CF for ADC/SBB and INC/DEC.
For SHL, SHR and SAR a nonzero masked count selects XSH. A zero count
still reads the operand and leaves the destination and flags intact.
XFGET merges status into the caller's control flags in the same asm
block. Publish the flags only after a successful destination write.
Ordinary targets retain lazy software flags.

In the optional `r86chip-native` build the hardware data TLB mirrors
qualified software-cache proofs. It is leased to
one Cpu for a batch, with one entry flush and no GPR/flag transfer. Within a
batch, privilege changes, architectural translation invalidation, software row
replacement and writable-alias revocation expire the relevant hardware proofs.
Implicit supervisor accesses during user execution do not consume user proofs.
Selected segment-relative reads also use XLD with a register segment operand.
Batch entry publishes the existing flat-data segment proofs and current access
control. Segment/mode/privilege changes disable this read lease until the next
batch. A three-word native miss adapter rejoins the calling inline-asm block;
the original Rust operation then checks segmentation, walks or accesses MMIO.
There is no second x86 decode or live guest frame. Other accesses retain XTLOOK
and ordinary native loads/stores. A/D updates, split accesses and all bus write
hooks remain in their existing Rust helpers; XSW is not used by this consumer.

Original instruction-byte fetches also use the existing XLD CS/execute form.
Batch entry publishes CS's actual base and byte limit, independently of data
read rights. A successful software fetch can publish an X-only page proof;
the software fetch cache retires it on replacement, mapping or physical-range
invalidation. Data and fetch proofs now have separate small tables, with explicit
view-selected publication; neither fill can silently grant the other kind of
access. Shared invalidation expires both views. The byte fetch helper executes only within the active
Cpu's batch lease, so it needs no second per-byte ownership check. EIP advances
only after success. A miss continues that fetch in a target-only cold Rust
helper; it neither repeats the x86 instruction nor changes exception ordering.
Word/dword immediate and displacement fetches now use the ISS-defined same-page
unaligned fetch form. The existing ModR/M decoder consumes the same leaf, so a
hardware byte hit need not refresh a redundant software cursor. Cross-page or
otherwise rejected spans continue in the original software fetch helpers.
XLD reads current memory
bytes, so code writes and aliases are observed without a decoded cache or native
FENCE.I. The initial XLD consumer required no ISA change; subsequent table
separation changes fill encoding, and wide fetch extends the load contract in
the ISS and Chisel.

The existing 32-bit ModR/M address helper can use the ISS-defined XEA32 leaf.
It reads fresh SIB/displacement bytes through the same CS/X proofs, then reads
the needed slots of `Cpu.regs` through a native pointer published at batch entry.
There is no copied GPR frame or decoded cache. The helper consumes offset and
length/default-segment information within one inline-asm boundary, advances
EIP on success and applies the existing segment override. It still performs
the operand access and architectural commit in Rust. A rejection continues the
same address helper with its original EIP. Address-size 16 and POP-memory's
explicit updated-ESP calculation retain their software implementation. The
[ISS contract and tests](../sim/ea_tests.rs) define the supported scope; a retired custom word is not a single clock.

[interpreter_checks.py](../experiments/interpreter_checks.py) pairs the
software and native builds. The startup measurements in [JIT_COST.md](../experiments/JIT_COST.md)
cover a bounded prefix. The complete interpreter goal remains open.

The chip records attempts in bulk at each batch return. At observation,
[`Counts::completed`](../interp/mod.rs) subtracts fault attempts, halted
polls and partial REP chunks from cumulative attempts with wrapping arithmetic.
All the work of a REP counts, but only the last chunk completes a guest
instruction. A completed self-branch also counts. Guest TSC and event
deadlines still follow attempts. REP element counts, full mode/CPL splits
and precise corpus endpoints remain unfinished.

The opcode handlers now live directly in the batch loop. A helper error leaves
at the current instruction; successful execution does not construct a separate
per-instruction result. Prefixes use an arm of that same dispatch table, then
rejoin it after scanning the original bytes. The backedge counts a local u32
budget; absolute u64 steps are formed where observed, with larger budgets
continuing internally without an extra guest boundary. TSC still advances at
each attempted instruction, and fault/event ordering is unchanged.

On RV32, `Cpu` represents that deterministic TSC as a 64-bit base minus the
batch's remaining u32 attempts. The loop publishes its existing countdown
before each opcode fetch; it no longer loads/adds/stores a u64 on every attempt.
`Cpu::tsc()` returns the exact current value, including at a fault or partial
REP exit. `set_tsc()` reanchors a WRMSR/reset/import immediately; an early exit
does not charge the unused budget. Reanchoring at the next batch or u32 chunk
boundary preserves wraparound. Ordinary host builds retain direct u64 counting.
See [the implementation and its tests](../../src/x86/cpu.rs) and the shared
loop's observation-order test in [interp.rs](../../src/x86/interp.rs).
This is a software representation change, with no new instruction or live
guest frame; realtime device/TSC clock selection is unchanged.

On RV32, `Cpu` also keeps the GPRs and frequently accessed scalar state before
its large inline caches, using a target-only declared layout. The active fetch
cursor belongs with those scalars. This lets ordinary RV loads/stores reach
them with one base and short displacements. It changes neither guest-state
ownership nor the explicit firmware observation ABI. The ordinary host layout
is unchanged. The common dword immediate-ALU helper is inlined in the native
RV32 build to avoid
its measured call spills; its existing operation and fault/flag commit order
remain shared.

## Measuring the interpreter

[interpreter_cost.py](../experiments/interpreter_cost.py) subtracts matched
paging-enabled guest loop endpoints with translation disabled. Include
all helper work. A fast arithmetic body alone cannot establish the cost of
fresh decode, operand access, dispatch or exception handling.

[Guest memory](GUEST_MEMORY.md) describes data, fetch and permission
lifetimes. The [cached pipeline](RTL.md) uses a single synchronous
data table in block RAM. Keep invalidation, RMW qualification, precise
faults and write tracking in every comparison. Check whole-machine costs
against [the acceptance corpus](../experiments/workloads/interpreter-corpus.json).

## Budget fresh-byte decoding before adding hardware

At the 10-word target, first measure a compact software interpreter
using the guest-memory and arithmetic/status primitives. Do not assume a
hardware x86 decoder is required. If decoding still dominates, evaluate a
limited assist for common 32-bit integer instructions: identify operation,
length, widths, ModR/M fields and eligible SIB/displacement/immediate fields
from **fresh instruction bytes**.
Software selects fixed handlers and handles unsupported forms. This is a partial
x86 frontend alongside RV execution; it is more than adding an arithmetic opcode.
It need not generate an internal uop stream or store decoded instructions.

The frontend assessment must answer three concrete questions before choosing
additional encodings:

1. Can qualified fetching and field extraction avoid repeated byte loads and
   shifts at the routed clock? Only bytes actually required by an instruction may
   cause guest fetch faults; speculative lookahead across a page cannot invent
   a fault. Prefix limits, operand-size overrides and instruction length remain
   architectural obligations, including when the probe requests software service.
2. How are dynamically selected guest GPRs read/written cheaply with two read
   ports and one write port? Ordinary RV operands encode fixed register indices;
   a software ModR/M index cannot name a register directly. An indexed guest-RF
   assist or carefully sized handler table needs measured word/cycle/code costs.
3. How do handlers advance EIP, charge guest time and expose eligible event
   boundaries without a per-instruction full frame transfer? A failed access
   must retain the correct committed boundary. Native RF banking is no checkpoint.

Complex forms and uncommon modes use the same interpreter. Their helper costs
belong in the average: 90% at 10 words plus 10% at 100 averages
19; 85% at 10 plus 15% at 100 averages 23.5. Measure workload frequencies and
complete service costs, rather than selecting only cheap instructions.

At 300 MHz a target of 100 million x86 instructions per second would
allow three clocks per instruction. On a single-issue core ten retired
words alone require at least ten clocks. Keep the throughput, frequency
and interpreter instruction-count goals separate.
