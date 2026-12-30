# Guest memory and software service

The [ISS](../sim/rv32.rs) defines permissions, lookup, rejection order
and service records. See [address ownership](ADDRESS_SPACE.md) and the
[cached implementation](RTL.md). One hardware thread runs native and
guest accesses. Firmware owns page walks and x86 fault delivery.

## From a guest offset to RAM

Publish the current guest context and segment bounds. A memory operation
needs the correct segment, full offset span, access rights, linear page
and native backing. A 32-bit expand-down segment uses its exclusive lower
bound. The translator declines 16-bit expand-down data and alignment-check
cases that need software. Both instruction reads and data accesses see
fresh bytes through the native data path.

The fetch and data tables have separate tags and grants. Publication
replaces a row. The firmware checks the complete native page against
the appropriate native window before publishing a translation. Segment changes
republish affected descriptors. Context changes, invalidation and
[write watches](CODE_CACHE.md) revoke stale proofs. The device aperture
can never serve as guest RAM.

[Engine::sync](../jit/runtime.rs) publishes the low word of the mapping
epoch as the address-space identity. A change in the high word forces a
translation flush. At a protected-mode CPL change, revoke fetch rows,
republish all segments and drop the limited write and return stack.
The data table and [jump table](CODE_CACHE.md) can retain entries
tagged with the original CPL. A data fill or
INVLPG replaces or revokes the indexed row even when a different CPL is
active. Consume pending invalidations independently of the CPL change.
The [two-bank interpreter](../interp/probe.rs) switches the CPL field
at a supervisor/user transition without changing the mapping identity.
Mark every segment dirty for the next translated entry, even if the
interpreter returns to the original CPL first. Nano flushes data on a
supervisor/user transition. The optional [native-load scope](../interp/native.rs)
flushes at entry.

For the PC, the data window starts one MiB before RAM. Only
[direct_page](../../src/devices/vga.rs) can grant a whole video page.
A changed VGA generation revokes the marked software rows and all chip
data grants. Planar accesses, incomplete pages and devices with read
side effects stay in software. The fetch window in firmware excludes
all video storage. A device grant cannot authorize a code watch.

## Consumers

- The [interpreter](INTERPRETER.md) uses scoped native leaves when
  configured. A rejected load returns inside the same Rust memory helper.
  The shared walker handles faults, unaligned accesses, MMIO and A/D
  updates. Every store keeps software write notifications.
- The [translator](TRANSLATOR.md) leaves registers resident. A guest
  rejection redirects to the service vector in the same bank. Firmware
  returns through XLEAVE and reads the suspended operation. Only a page
  rejection with already-qualified segmentation and span can use
  [memory_service](../jit/runtime.rs) for direct continuation.
- A native bus fault inside a promised RAM page is a backing failure.
  Stop and diagnose it. Software must never turn that failure into a
  guest page fault.

## Read and write lifetime

Use the shared [MMU](../../src/x86/mmu.rs) grants before trying a
side-effect-free resident walk. The chip walks current page tables on
a software miss. It omits the saved PDE/PTE copies used by backends
that revalidate old translations (`jit_rechecks`). A read service publishes read permission
only in the hardware table. A later write needs the shared write grant
or its own walk. A guest can clear A even on a dirty PTE.

A read-modify-write requires both rights before the first read. With a
live read-only grant a newer PTE may name another page. Leave that
operation to the interpreter. [`probe_resident_data`](../../src/x86/mmu.rs)
returns a checked physical address and an optional page grant. A failed
walk returns neither. A plain scalar store can use the checked address
for a disjoint watched range or a VGA write. The bus checks the exact
range and records the write. String instructions follow the
[paired access rule](RUNTIME.md).

On watched RAM, [chip_store](../../src/machine.rs) requires every touched
64-byte range to be free of code dependencies. If the current read token
agrees with the write walk, XTFILL.D can preserve page reads and allow
writes wholly inside the first such range. The software TLB keeps its
read-only entry. This limited permission cannot extend to VGA or across a
range boundary. The next data fill, XTINVAL, context change or translation
flush clears it. Before adding any [code dependency](CODE_CACHE.md), even a
negative entry, firmware invalidates the last such linear address. This
also handles physical aliases.

A watched RAM store retains an independently qualified read translation
with the page's global bit. This displaces a different page in the same
slot. Dropping the read grant or retaining the old page can change
whether a later read sets A again. The one-shot store pointer alone
proves no read access, especially on write-only PAM shadows.
The [firmware tests](../experiments/jit_checks.py) cover both cases in
`watched-write-read` and `watched-write-collision`.

See [memory tests](../sim/guest_memory_tests.rs),
[translation tests](../sim/tlb_tests.rs), [fresh-byte tests](../sim/ea_tests.rs)
and [firmware fixtures](../experiments/jit_checks.py).
