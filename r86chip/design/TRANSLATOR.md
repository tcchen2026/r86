# Resident translation

[compile.rs](../jit/compile.rs) consumes the shared
[decoder](../../src/x86/jit/decode.rs). The [ISS](../sim/rv32.rs)
defines native instructions. This document covers the firmware ABI.
See [execution and events](RUNTIME.md), [publication and invalidation](CODE_CACHE.md)
and [measurements](../experiments/B1_JIT.md).

Translate protected-mode CS32 with SS.B set. The shared interpreter owns
real mode, VM86, CS16, single stepping, interrupt shadows, guest exception
delivery and unhandled instructions. PM32 still uses segment overrides,
byte and word lanes, and 66h and 67h. Address-size overrides wrap the
offset at 16 bits before adding a segment base. Address-size-overridden
strings remain in software.

## One live register set

| Location | Ownership during translation |
| --- | --- |
| Bank 0 | Firmware, PC devices, page walker and interpreter |
| Bank 1 x8 through x15 | Guest EAX through EDI in encoding order |
| x16 | Exit EIP or service argument, including a port, offset, selector or repeat count |
| x17 | String stride in elements, +1 or -1 |
| x18 | Non-arithmetic EFLAGS |
| x19 | Allowed POPFD changes for a quiet interrupt window |
| x20 through x23 | Common arithmetic constants from `compile::LITERALS` |
| x24 through x29 | Zero-extended selectors in ES, CS, SS, DS, FS, GS order |
| x1 through x7 | Temporaries, dead at guest boundaries |
| Committed hardware status | CF, PF, AF, ZF, SF, OF |

[native.rs](../jit/native.rs) imports and exports explicit GPR arrays.
Generated code never addresses a Rust CPU object. A bank switch leaves the
guest registers in place. A lookup or a successful service can resume the
same invocation without an export. Firmware loads the constants on first
entry after reset, including [cold replay](../experiments/B1_JIT.md).
It publishes each selector with its segment bounds and access rights.

## Blocks

A header holds the source EIP. Firmware and XJT enter at XTICK. A linked
edge uses GLINK or GCMP to reserve the same block and enter its body.
Both paths reserve the entire block before any guest effect. On expiry
the saved PC identifies the destination XTICK and its preceding EIP.
Every operation that can request service or decline a guard names its
starting EIP and unconsumed instruction count in a side table. Refills
resume the native word. Interpreter handoff refunds the unexecuted suffix,
including the current instruction.

For DS and SS the emitter can combine a 32-bit address, a load and a
register operation in GLD. This handles scaled indices and partial
register updates. A simple dword MOV already fits XLDD. Other segments
use explicit offsets. RMW loads require both read and write grants. Once
a load succeeds, the matching store cannot need guest service unless a
mapping or segment changed. Guest effects stay private until the last
fallible operation. CMPXCHG8B verifies both halves, rejects offset wrap
and writes the original values on a failed comparison. LOCK uses the same
single-owner memory rule as the shared decoder.

PUSHA probes all eight slots for write access before the first store.
The frame touches at most two adjacent linear pages with distinct data
TLB rows. A page-split slot hands off before any store. No mapping change
can intervene between the final probe and the stores. POPA reads the
entire frame, including the skipped SP slot, before publishing any GPR.
Both use the original ESP until the frame succeeds.

POP to memory reads the old stack top and computes the destination
with post-pop ESP. Commit ESP only after the store succeeds. For BT,
BTS, BTR and BTC on memory, a register bit index is signed. Adjust the
offset by whole operands, wrap to the address size, then check the
segment and access rights. Publish CF after the last fallible access.

Memory shifts and rotates by CL test the effective count before requesting
write access. A zero count still reads. A nonzero whole turn of a byte
or word updates CF and OF with no store. The interpreter handles those
read-only cases for dynamic counts. Immediate counts select the required
grant at translation time.

Use XSH for one-bit rotates through carry. Other carry counts stay
in the interpreter. Register SHLD and SHRD on dwords use XSHD. Omit a
masked-zero immediate while retaining the guest instruction charge.

GCMP combines a final register CMP and JB, JAE, JE or JNE when the
operands fit. Keep any earlier operand loads at their original service
sites. A comparison commits its flags on both paths, including when the
successor cannot run. The taken and fallthrough exits link
independently. See [code validity](CODE_CACHE.md) for the page and
version checks. Unlinked exits use XJT and a firmware lookup on a miss.
A CALL records a return EIP and a nearby continuation stub only after
the stack write succeeds. RET tests the actual stacked EIP. A hardware
prediction never authorizes execution without the corresponding validity
checks.

A branch whose displacement starts on the next page reads that displacement
through CS on every execution, including the untaken path. Other split
instructions can form one-instruction blocks when both fetch windows already
exist. Each such block checks exactly its continuation bytes through the
current fetch mapping before any effect. Failed checks return to the original
instruction. Only the first page supplies persistent source dependencies.
