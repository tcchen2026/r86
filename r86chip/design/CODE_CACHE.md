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
old EIPs in place. EIP zero is a valid key.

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
| Four-way index records | 32,768 through 24 MiB of guest RAM, otherwise 16,384 | 32,768 |
| Native words in bytes | 2 MiB | 8 MiB |
| Restart sites | 640 KiB | 8 MiB |

Each RV32 chip index entry uses 32 bytes plus a four-byte EIP.
Larger PC guests use the 576 KiB difference for page watches.
The [capacity measurements](../experiments/JIT_COST.md#pc-block-index)
used an earlier arena layout and include the cost of clearing the index.

Evicting a key leaves its native code and restart information
intact. Before reusing an arena, invalidate hardware transfers, clear the
index and release watches. Requalify the root before publishing it.

## Writes and re-entry

1. The first translation on a physical source page promotes its watch.
   Revoke cached writable aliases, including chip data grants. Track the
   union of 64-byte ranges used by translated code and negative entries.
   A watch remains with the physical backing across address-space changes.
2. A writer overlapping a covered range retires the page version.
   Lookup checks the live software mapping and version. Immediately
   before entering bank 1, synchronize pending changes before installing
   the first jump. A changed code epoch flushes jumps and returns at that
   point. An isolated CPL switch drops the return stack and selects
   jump entries for the new CPL. Retain those rows only with the same
   mapping epoch, mode, paging controls, CS base and CS limit.
   A 32-bit mask tracks published linear pages across all retained CPLs
   by page number modulo 32. INVLPG or replacement of a live paged
   fetch entry checks the old group. If it may be in use and CS has
   base zero, [XJTPAGE](../sim/rv32.rs) advances that group's generation
   across all CPLs and discards the return stack. A counter wrap
   flushes the full jump table. This can leave extra bits set in the
   software mask, which only causes extra invalidations. A nonzero CS
   base can shift page boundaries, so a mask hit requires a full flush.
   Large invalidations always flush. A later transfer must repeat
   the interpreter's A-bit check, even during a lookup after engine
   synchronization. A split fetch can resume the current chain after
   a collision. Keep its conservative mask for local links and returns.
3. Remove a stale index hit and return to cold dispatch. A page version
   change retires positive and negative entries, including unchanged
   callers whose direct successors may have changed. A new translation
   starts with fresh exits. The chip keeps no source copies or undo log.
4. Direct links stay on the qualified guest page and reserve the target
   record's instruction count. GLINK replaces the branch while retaining
   its condition. GCMP can reach a nearby body directly. For a farther
   body or a 32-instruction target, replace the first word of the taken
   slow exit with GLINK. GCMP reaches it with zero charge. The fallthrough
   has its own patch.
   A miss can patch the caller only if the arena generation survived lookup.
5. Publish emitted and patched words with FENCE.I before resuming bank 1.
   [Native instruction coherence](RTL.md) and guest source validity have
   separate lifetimes.

[Cache tests](../jit/cache.rs) cover eviction and page version changes.
[jit_checks.py](../experiments/jit_checks.py) observes aliases, remapping,
restart, invalidation and guest-visible execution with the JIT off and on.
The `execute-collision` case calls between two pages sharing a fetch slot.
The `split-self-invlpg` case checks a later invalidation from the chain
that resumed after a split fetch. The write tests call modified code
repeatedly to observe the deferred flush on native re-entry.
