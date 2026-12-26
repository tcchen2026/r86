# Code validity and publication

[Engine](../jit/runtime.rs) uses the shared RV32 [block index](../../src/x86/jit/rv32/store.rs)
and physical [code watches](../../src/x86/jit/validity.rs). The
[chip cache](../jit/cache.rs) owns the emitted words and restart metadata.
The [ISS](../sim/rv32.rs) defines the jump table, return stack and fences.

## Admission and identity

Look up an executable mapping before consulting the index. The key
includes EIP, CS base, CS limit and the actual RAM byte backing the entry.
The block checks dynamic segment and access rights at execution. A page
version cannot qualify a different backing after a remap.

Each index set groups four EIPs in 16 bytes. A matching EIP selects a
record for the remaining key checks. A null version pointer invalidates
that record even if the EIP matches, so removal and reset can leave
old EIPs in place. EIP zero is a valid key. The installed slot also
selects the two saved link patches for that block.

A direct-mapped heat table counts eligible visits. The sixteenth visit
can promote a root. A block consisting of a single CALL, RET or indirect
jump can start a group only on an already watched page. This preserves
write grants for data pages containing callback stubs. Compile the root
before taking the watch, then stamp the page before installing the group.
Cold hits confer no permissions and install no watches. Compile
up to eight blocks of up to 32 guest instructions from an approved page.
A speculative successor cannot walk a second page. A [split
instruction](TRANSLATOR.md) validates its continuation on each execution.

| External RAM use | PC | Direct kernel |
|---|---:|---:|
| Heat slots | 8,192 | 32,768 |
| Four-way index records | 16,384 | 32,768 |
| Native words in bytes | 1.5 MiB | 8 MiB |
| Source copies | 384 KiB | 4 MiB |
| Restart sites | 512 KiB | 8 MiB |
| Link undo records | 256 KiB | 512 KiB |

On RV32 each index entry uses 40 bytes plus a four-byte EIP and 16
bytes for undo. The [capacity measurements](../experiments/JIT_COST.md#pc-block-index)
include the cost of clearing the index when the code arena fills.

Evicting a key leaves its native code and restart information
intact. Before reusing an arena, invalidate hardware transfers, clear the
index and release watches. Requalify the root before publishing it.

## Writes and re-entry

1. The first translation on a physical source page promotes its watch.
   Revoke cached writable aliases, including chip data grants. Track the
   union of 64-byte ranges used by translated code and negative entries.
   A watch remains with the physical backing across address-space changes.
2. A writer overlapping a covered range retires the page version. Before
   another chain starts, a changed code epoch invalidates jump and return
   entries. An isolated CPL switch drops the return stack and selects
   jump entries for the new CPL. Retain those rows only with the same
   mapping epoch, mode, paging controls, CS base and CS limit. Targeted
   invalidation tests the published range across all retained CPLs.
3. A stale index hit compares the exact saved source bytes. Discard
   changed or negative entries without taking a new watch. Restore a
   matching caller's original exits before renewing its watch and version.
   A same-page callee may have changed independently.
4. Direct links stay on the qualified guest page and reserve the target
   record's instruction count. GLINK replaces the branch while retaining
   its condition. GCMP can reach a nearby body directly. For a farther
   body or a 32-instruction target, put GLINK in the reserved word before
   the slow exit and redirect GCMP there with zero charge. Restoring the
   original branch bypasses that word. The fallthrough has its own patch.
   A miss can patch the caller only if the arena generation survived lookup.
5. Publish emitted and patched words with FENCE.I before resuming bank 1.
   [Native instruction coherence](RTL.md) and guest source validity have
   separate lifetimes.

[Cache tests](../jit/cache.rs) cover eviction and link restoration.
[jit_checks.py](../experiments/jit_checks.py) observes aliases, remapping,
restart, invalidation and guest-visible execution with the JIT off and on.
