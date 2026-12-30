# Execution, services and guest time

[Engine::run_batch](../jit/runtime.rs) chooses the execution path at a
guest instruction boundary. One core owns all memory and devices. The
[register ABI](TRANSLATOR.md) holds across native block links.

## Entry and events

Check eligibility and synchronize mapping identity, privilege, CS range,
changed segments, alignment checks and [code validity](CODE_CACHE.md).
Bound the invocation by both the caller's budget and the next event.
An initially cold entry can take a short batch. Subsequent cold visits
stop at the next control transfer or instruction cap. An unsupported
instruction or a shadow uses one shared interpreter step.

In an ineligible batch, recheck PM32 eligibility after a far return,
software interrupt, SYSENTER, SYSEXIT or SS load. Resume dispatch only
at the completed instruction boundary. Keep any pending attention and
the shadow after loading SS. Dispatch still checks the current mapping,
heat and block budget.

XTICK never runs a partial block on expiry. Completed steps advance the
guest TSC and the normal event scheduler. The CPU exports live state
before a guest fault, interpreter instruction or event boundary. Real
interrupt delivery and page-table A/D writes stay in shared software.

- RDTSC samples at the reserved instruction's guest time. INVLPG uses
  the shared privilege and invalidation paths. Do not resume a native
  continuation whose source mapping might have expired.
- Eligible ring-zero byte IN and OUT operations use
  [`HostBus::jit_byte_io`](../../src/machine.rs) at the actual guest step.
  Immediate OUT covers selected PIC and PIT ports. OUT DX,AL checks
  the live port each time and also admits enabled IDE PIO and bus-master
  registers. IDE models an interrupt latch without DMA. The shared port
  decoder retains PCI precedence. PS/2, USB and pending mapping changes
  force an exit before I/O. A newly due deadline or pending interrupt
  ends the invocation after the I/O.
- CLI, STI and POPFD require an appropriate control mask. STI needs room
  for its shadow. TF and AC changes take an interpreter boundary.

## Precise execution without region rollback

The [native boundary](../jit/native.rs) transfers the eight GPRs
between the explicit register array and the parked bank with
[XBLW and XBSW](../sim/rv32.rs). Install the service vector with the
mapping after a cold start. The optional `r86chip-native` interpreter
owns a separate vector, so that build saves and restores it at each entry.

A guest-memory miss redirects to a bank-1 service stub. XLEAVE returns
to bank 0. XGRET ends service before firmware reads its saved record or
makes another guest access. Use the [shared proofs](GUEST_MEMORY.md)
to retry, complete a qualified scalar store once or return the whole
instruction to the interpreter. Unexpected native traps are errors.
A data read can republish write access only when the live software
write translation names exactly the same backing token. A limited
write to a watched page cannot authorize writes to the full page.

MOV and POP into ES, DS, FS or GS can use the interpreter's
[`try_load_cached_segment`](../../src/x86/interp.rs). It accepts a null
selector of zero or a loadable, present descriptor in cached RAM with
its accessed bit set. Republish the changed segment before resuming
bank 1. The POP continuation advances ESP only on success. The selector
access is always a word, even in a dword stack slot. SS loads and any
required walk, accessed-bit write or exception stay in the interpreter.

REP MOVS and STOS skip memory entirely at zero count. Otherwise
`cached_string` accepts a complete forward operation only with flat
segments, eligible alignment, one page per range, and the shared
`try_cached_copy` or `try_cached_repeat` proof. A missing MOVS grant
on either side leaves both walks to the interpreter. One-sided refill
would miss a source A-bit update after the guest ages a page. With
overlapping physical ranges, even two cached grants must fall through.
The interpreter walks both pages before detecting the overlap and
can set A again. See `rep-overlap-walk` in the [firmware tests](../experiments/jit_checks.py).
Backwards traversal, multiple pages and long operations also use the
interpreter's original chunk and restart rules.

Repeated CMPSB and SCASB/W/D with 32-bit addresses compare in guest
order, in either direction. Keep the pointers and count in scratch.
Load only the next required element through the ordinary guest checks.
Commit the final subtraction flags and registers on termination, leaving
flags alone at zero count. A failed access or an unfinished interpreter
chunk returns to the original instruction with its input state intact.

[PC validation](../experiments/B1_JIT.md) runs the same setup and slice
boundaries in both machines. Snapshot replay starts at a firmware
observation, outside any native invocation. Rebuild the hardware context
and [bank constants](TRANSLATOR.md) on first entry. Repopulate the jump
table only from qualified lookups.
