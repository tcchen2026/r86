# Cached RV32 execution core

The private instruction set belongs to [Core::step](../sim/rv32.rs).
[System.scala](../rtl/src/main/scala/r86chip/System.scala) connects one
in-order core, separate caches and a single burst port. The [build
guide](../rtl/README.md) specifies the measured configuration.

## State and direct decode

| Stage | Work |
| --- | --- |
| F | Read the instruction cache and both ways of the 4,096-set branch target table together. Rewind on a cache miss. |
| D | Issue the oldest of four words from a distributed RAM queue. Read both banked operands and the selected segment. |
| A | Forward operands, perform simple arithmetic, calculate the guest offset and linear address, read the small translation table and address the data cache. |
| M | Select the cache way, check the full segment span, page and rights, and read the backing translation and jump tables. |
| X | Resolve control flow, run the status ALU and decide between commit, replay, service and a terminal trap. |
| W | Carry committed register and store writes to RAM and train the front end. |

[Front.scala](../rtl/src/main/scala/r86chip/Front.scala) holds a decode-time
JAL or guest return prediction once across stalls. Bits 13:2 of the native PC
index two 52-bit rows. Each holds a valid bit, an 18-bit tag, a return
bit, a 30-bit word target and a two-bit direction counter. Only the
commit path trains a row, including a JAL predicted at decode. Train
the matching way. On a miss prefer an empty way, then the way opposite
the last write to this set. A bank-0
`jalr x0,0(x1)` sets the return bit. Such a row predicts from the last
bank-0 x1 write, which can lag a nearby restore. Jumps train the counter
to three. A matching row predicts taken when the high counter bit is set.
Reset sweeps the table. In F1 compare the registered training set with the
fetch PC to suppress collisions. A corrects branch direction and checks
the full word target of a zero-displacement JALR against its operand.
Displaced JALR uses the adder in M. X checks the resolved target. Fetch
rewinds on a miss. Request the line only when the queue and A, M and X
are empty, so an older redirect can discard the miss before it reaches
external RAM. Hits and errors still enter the queue immediately.
A failed fetch has zero instruction bits. A squashed fault has no effect.

[Core.scala](../rtl/src/main/scala/r86chip/Core.scala) tracks producers
through A, M, X and W. Two identical synchronous memories provide the register
reads. Bypass includes the bank and covers a same-edge write. x0 is forced
to zero. Register storage is uninitialized at reset. An address dependent
on a full ALU result waits for it. Loads can feed X directly. A load that
overtook an unresolved store is replayed.

An indexed GLD holds A for one extra cycle. The Zba adder combines
the old base and scaled index, then the second read port supplies the
old destination. The memory response feeds the status ALU in X, including
the final beat of an unaligned load. Only a successful read can commit
the register lane or flags. Ordinary late RV add, subtract and logic
results share this ALU without changing guest status.

The RV32 and guest shifts share a 32-bit funnel. For a double shift
the second register supplies the incoming bits. A five-bit copy of
bank-1 x9 supplies a variable count without a third read port. Update
it on the same edge as the W registers for every committed write to
that register, including cross-bank writes and guest loads.

M forms the link target and captures the charge. X tests committed flags
for GLINK or the current subtraction's CF or ZF for GCMP. Both links
have word displacements. Only native B and XJcc need a taken-branch
alignment check. A taken edge with insufficient budget redirects to
firmware and records the destination XTICK. Prediction cannot reserve
a block.

A single asynchronous segment port serves fixed operands at D and
register-selected segments on a held A cycle. The four-entry fetch table
also serves [Ea32.scala](../rtl/src/main/scala/r86chip/Ea32.scala) while X
holds the younger word. XEA uses the inclusive CS span for the SIB and
displacement, preserving the first failing read. The data table has a
128-entry distributed replica. Its epoch comes from the 1,024-entry backing
table. Both tags include the two CPL bits. A replica miss can refill and
replay without entering firmware only on a matching backing tag. A
matching row with insufficient rights is final. A separate valid bit and
26-bit tag qualify the latest fill's [limited write permission](GUEST_MEMORY.md)
in M. Check both the linear address and the access width. Reset and epoch
wrap sweep both memories before issue resumes.

The jump table has 2,048 rows indexed by EIP bits 10:0. Match both CPL
bits and the remaining EIP bits before using the target. A change of
guest context empties the guest return stack. Check the full return EIP
before using a popped address. A push or pop suppresses speculative use
of the synchronous RAM output until the new top is available.

[MulDiv](../rtl/src/main/scala/r86chip/MulDiv.scala) consumes one multiplier
byte per round for four rounds. Restoring division takes 32 rounds for
a nonzero divisor. Both paths share the 64-bit working register and
final sign correction. Including issue and result handling, X is occupied
for seven clocks on a multiply and 35 on a nonzero divide.

## Native memory

- Bit 31 clear selects cacheable RAM. Bit 31 set selects the single-word
  device handshake. Speculative fetch never touches devices.
- Native data accesses contained in one word use the ordinary byte lanes.
  For a split access [WordAccess](../rtl/src/main/scala/r86chip/WordAccess.scala)
  takes the data port in X after any older store. The high word address
  includes the carry across a 4 KiB page. Split stores probe both words
  before enabling either write. Guest accesses retain their own span,
  segment and translation checks.
- Both caches have four ways and 32-byte lines. D has byte enables and
  one dirty bit per line. The sequencer waits for pending stores before
  taking over the RAM ports. It reads all four dirty bits with the tags.
  Sync writes back every live dirty way before advancing to the next set.
  Data fills have priority. D tag writes occur only on reset or fill.
  Discard all D tag reads on those edges. The core stays held through
  `sSettle`, which presents the next address before execution resumes.
- Prefer an empty way. For full sets use tree PLRU in both caches.
  A data hit or fill points each bit on its path away from that way.
  On an instruction fill the root points to the opposite pair, but
  the leaf points to the filled way. Fetches of the most recent I miss
  leave those bits alone. A later hit after a different I miss updates
  both bits as for data. Independent bit RAMs accept consecutive hits.
  Filling the set initializes all replacement bits.
- A committed store probes a nine-bit tag mirror per instruction way.
  Matches invalidate just those ways. Stale or aliased entries can cause
  extra invalidations. Fetch always checks the full tag and present bit
  and ignores a way with a simultaneous tag write to the same set.
  In `sChoose` the selected instruction way latches its own refill row.
  The beat index stays live. A refill can consume all eight words of a
  resident data line locally, retaining dirty ownership in D. FENCE.I
  restarts fetch after publication. It needs no global write-back or
  instruction-cache sweep.
- [RamPort](../rtl/src/main/scala/r86chip/Ram.scala) permits one outstanding
  request. The backend may stall the request, write beats or read responses.
  On a write-back the data RAM presents the next word only when the current
  one transfers. RAM backing must remain stable. A line successfully fetched
  into D must accept its eventual write-back. The controller has no recovery
  protocol for failing writes to previously valid RAM.
- Failed fills drain the burst, leave the overwritten way absent and report
  the failure on access. The debug trap halts the core until reset. Hold
  sync high after stopping to write dirty lines back and wait for synced.
  External writers must not change resident RAM behind the caches.

## Implementation boundary

[r86_ram.v](../rtl/r86_ram.v) supplies the memory technology boundary.
The routing experiment includes all caches, tables and observation ports.
It excludes external RAM calibration, video scanout, storage and board I/O.
An ASIC requires actual SRAM macros, an I/O ring, constraints, DFT and
physical signoff. A mapped LUT count cannot predict die area.
