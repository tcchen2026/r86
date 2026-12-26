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
side-effect-free resident walk. A paged read publishes read permission
only. Even a dirty PTE may have its accessed bit cleared by the guest
before a later write. The write must still qualify independently.

A read-modify-write requires both rights before the first read. With a
live read-only grant a newer PTE may name another page. Leave that
operation to the interpreter. [`probe_resident_data`](../../src/x86/mmu.rs)
returns a checked physical address and an optional page grant. A failed
walk returns neither. A plain scalar store can use the checked address
once for a disjoint watched range or a VGA write. The bus still checks
the exact range and records the write. No writable page grant survives
that operation. String instructions follow the [paired access rule](RUNTIME.md).

See [memory tests](../sim/guest_memory_tests.rs),
[translation tests](../sim/tlb_tests.rs), [fresh-byte tests](../sim/ea_tests.rs)
and [firmware fixtures](../experiments/jit_checks.py).
