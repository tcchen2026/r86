# Cached RV32 execution core

The private instruction set belongs to [Core::step](../sim/rv32.rs).
[System.scala](../rtl/src/main/scala/r86chip/System.scala) connects one
in-order core, separate caches and a single burst port. The [build
guide](../rtl/README.md) specifies the default two-bank configuration.
The [Nano](../board/nano20/README.md) uses the same stages with a smaller
branch target table, a two-way data cache and the ISS one-bank instruction set.

## State and direct decode

| Stage | Work |
| --- | --- |
| F1 | Match two ways of the 4,096-set branch target table. Send the registered PC to the instruction cache. |
| F2 | Pair the cache response with the prediction. Rewind younger requests on a miss. |
| D | Issue the registered head of the four-entry queue. Read both banked operands and the selected segment. |
| A | Forward operands, perform simple arithmetic, correct early branches and present the linear page to the synchronous data table. |
| P | Check segment bounds and the interpreter cursor, select the native page, start cache and jump-table reads, and form direct and displaced JALR targets. |
| M | Check cache tags and page permissions. Resolve jump-table hits, compare operands and finish common RV arithmetic. |
| X | Resolve control flow, run the status ALU and decide between commit, replay, service and a terminal trap. |
| W | Carry committed register and store writes to RAM and train the front end. |

[Front.scala](../rtl/src/main/scala/r86chip/Front.scala) holds a decode-time
JAL or guest return prediction once across stalls. Native PC bits 13:2
index two ways on Console. Each row has a valid bit, a tag through
bit 22, a special-target bit, target bits 22:2 and a two-bit counter.
Nano uses PC bits 10:2 and stores tag and target through bit 21 to fit
one 36-bit row per way. Its replacement hint uses just bits 7:2.
Ordinary predictions stay in the current region (8 MiB on Console,
4 MiB on Nano). Training discards
cross-region targets except for returns, which use the full return address.
Aliased tags cannot change execution because X checks the full PC. Only the
commit path trains a row, including a JAL predicted at decode. Train
the matching way. On a miss prefer an empty way, then the way opposite
the last write to this set. A bank-0 `jalr x0,0(x1)` predicts from the
last bank-0 x1 write, which can lag
a nearby restore. For the first indirect jump after a successful XWOP,
a 256-entry distributed RAM predicts the native target using the opcode.
A prefix handler can reuse an established dispatch row with XWBYTE.
A missing byte leaves the association intact. Cold entries use the
last BTB target. This table holds no guest PC,
instruction bytes or decode results. A special row uses the low counter
bit to select the return address or the opcode prediction. A matching
row predicts taken when the high counter bit is set.
Reset sweeps the table. In F1 compare the registered training set with the
fetch PC to suppress collisions. A corrects branch direction and checks
the full word target of a zero-displacement JALR against its operand.
Displaced JALR uses the adder in P. The final RV branch comparison in M
can take a load or bounded pointer from X. Other late producers delay
the branch in A. X checks the resolved target. Fetch
rewinds on a miss. Queue its line after the last older word issues.
A redirect, stop or older slow access cancels the pending fill.
The sequencer can start an I refill once the last older data-port
user and committed store have drained. Register-only work can finish
during that refill. Hits and errors still enter the queue immediately.
A failed fetch has zero instruction bits. A squashed fault has no effect.

[Core.scala](../rtl/src/main/scala/r86chip/Core.scala) tracks producers
through A, P, M, X and W. During a stall each asynchronous register-file
port keeps reading the row for its A operand. The W bypass compares
that same row including its bank. This also covers the second read of
an indexed load. Both x0 registers read zero. Other
registers are uninitialized at reset. An address waits for its base in A.
A cursor read waits for writes in P and M. XWADDR computes its bounded
pointer in P and can supply the next load's base from M. XWBYTE and
XWOP also wait for X and select fresh bytes from the matching D way.
The prefix check uses the remaining span and cache line boundary.
XWSAVE writes a bounded grant into a 16-row distributed RAM.
XWRECALL checks its bounds and reinstalls a matching grant in X.
Both pass through the normal window write interlock. A cursor clear
resets the valid mask in one clock.
A consumer that needs its operands only in M can use the preceding load or RV
result from X. W supplies older late results in P and M. Its value
stays stable while a blocked X holds those stages.
X issues a missing-line request as the pipeline drains. A load can read
in parallel with a store to a different physical block RAM row.
Back-to-back stores use only the tags. A load that overtook an unresolved
store to the same word or lost a data read replays. XPROBE uses the
segment and translation stages without taking the cache or device ports.
M supplies a pointer or miss result. No guest service starts for a probe.

An indexed GLD holds A for one extra cycle. The Zba adder combines
the old base and scaled index, then the second read port supplies the
old destination. The memory response feeds the status ALU in X, including
the final beat of an unaligned load. Only a successful read can commit
the register lane or flags. RV arithmetic never changes guest status.

M forwards RV32 shifts and sign and zero extensions. Other Zbb and Zbs
operations complete in X. Native rotates share the two-clock guest
shift funnel. The first clock registers a partial shift and the second
commits the result. Only guest shifts can write status. For a double
shift the second register
supplies the incoming bits. A five-bit copy of
bank-1 x9 supplies a variable count without a third read port. Update
it on the same edge as the W registers for every committed write to
that register, including cross-bank writes and guest loads.

M selects the link target, captures the charge and compares the selected
lanes for GCMP. X tests committed flags for GLINK and publishes the
subtraction status for GCMP. Both links
have word displacements. Only native B and XJcc need a taken-branch
alignment check. A taken edge with insufficient budget redirects to
firmware and records the destination XTICK. Prediction cannot reserve
a block.

A single asynchronous segment port serves fixed operands at D and
register-selected segments on a held A cycle. The four-entry fetch table
also serves [Ea32.scala](../rtl/src/main/scala/r86chip/Ea32.scala).
XEAINFO can follow an address operation through A without waiting for
its conditional register write. It reads the committed status in X.
Other consumers wait in A. XEA uses the inclusive CS span for the SIB and
displacement. XWEA uses the current cursor for 16-bit or 32-bit
addressing. Both preserve the first failing read. The sequencer latches
the base and index controls with each word request.
One synchronous table holds the CPL, page tag, native page and permissions.
Console uses 1,024 rows and an eight-bit epoch. Nano fits 512 rows in
one 36-bit-wide BSRAM and sweeps them on every flush. A separate valid bit and
26-bit tag qualify the latest fill's [limited write permission](GUEST_MEMORY.md)
in M. Check both the linear address and the access width. Reset and epoch
wrap sweep the data table before issue resumes.

The jump table has 2,048 rows indexed by EIP bits 10:0. Match both CPL
bits, the remaining EIP bits and the generation of the
[page group](CODE_CACHE.md#writes-and-re-entry) before using the target. A change of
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
- A cacheable load within a line uses one read per byte lane. Lanes
  below the starting byte read the next beat. M rotates the four
  bytes into place. A load spanning words replays behind an older
  store anywhere on its line. The physical row check covers both beats.
  For loads crossing lines or stores crossing words,
  [WordAccess](../rtl/src/main/scala/r86chip/WordAccess.scala)
  takes the data port in X after any older store. The high word address
  includes the carry across a 4 KiB page. Split stores probe both words
  before enabling either write. Guest accesses retain their own span,
  segment and translation checks.
- Both caches have 32-byte lines. D has byte enables and
  one dirty bit per line. The sequencer waits for pending stores before
  taking over the RAM ports. It reads all dirty bits with the tags.
  A writing lane suppresses a read unless the address check proves
  distinct rows. A load needs all lanes. On GW2AR narrow metadata
  arrays of up to 1,024 entries use one item per 16-bit SDPB row.
  The [mixed-width check](../board/tang138/cache_mixed.S) covers loads,
  partial stores and dirty eviction at overlapping addresses.
  Sync writes back every live dirty way before advancing to the next set.
  Data fills have priority. D tag writes occur only on reset or fill.
  Discard all D tag reads on those edges. The core stays held through
  `sSettle`, which presents the next address before execution resumes.
- Prefer an empty way. A two-way set points at the opposite way after
  a hit or fill. Three-way sets track the three pairwise comparisons.
  A hit or fill promotes the touched way to first place. Evict the way
  that lost both comparisons.
  Four-way sets use tree PLRU.
  A data hit or fill points each bit on its path away from that way.
  On an instruction fill the root points to the opposite pair, but
  the leaf points to the filled way. Fetches of the most recent I miss
  leave those bits alone. A later hit after a different I miss updates
  both bits as for data. The Nano packs the three I bits in one RAM and
  forwards the update on a same-set hit. The larger arrays use independent
  bit RAMs. Filling the set initializes all replacement bits.
- I folds low tag bits into the set index, preserving the low two
  index bits on Nano and the low bit on Console. Apply the same
  transform on read, fill and store snoop. External
  burst addresses and tag comparisons retain their original bits.
  A committed store probes a nine-bit tag mirror per instruction way.
  The Nano packs its three mirrors into one 36-bit row. An exclusive
  refill reads this row before replacing the selected field.
  Matches invalidate just those ways. Stale or aliased entries can cause
  extra invalidations. Fetch always checks the full tag and present bit
  and ignores a way whose tag read was suppressed by a physical row conflict.
  In `sChoose` the selected instruction way latches its own refill row.
  The beat index stays live. A refill can consume all eight words of a
  resident data line locally, retaining dirty ownership in D. FENCE.I
  restarts fetch after publication. It needs no global write-back or
  instruction-cache sweep.
- [RamPort](../rtl/src/main/scala/r86chip/Ram.scala) permits one outstanding
  request. The backend may stall the request, write beats or read responses.
  A clean miss can request its burst directly in `sChoose`. The last
  refill beat writes the tag and data together. On a write-back the
  data RAM presents the next word only when the current
  one transfers. RAM backing must remain stable. A line successfully fetched
  into D must accept its eventual write-back. The controller has no recovery
  protocol for failing writes to previously valid RAM.
- Failed fills drain the burst, leave the overwritten way absent and report
  the failure on access. The debug trap halts the core until reset. Hold
  sync high after stopping to write dirty lines back and wait for synced.
  External writers must not change resident RAM behind the caches.

## Implementation boundary

[r86_ram.v](../rtl/r86_ram.v) supplies the memory technology boundary.
The [Console build](../board/tang138/README.md) includes SDRAM and UART.
The separate three-pin routing probe excludes the board interfaces.
An ASIC requires actual SRAM macros, an I/O ring, constraints, DFT and
physical signoff. A mapped LUT count cannot predict die area.
