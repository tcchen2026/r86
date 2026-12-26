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

XTICK never runs a partial block on expiry. Completed steps advance the
guest TSC and the normal event scheduler. The CPU exports live state
before a guest fault, interpreter instruction or event boundary. Real
interrupt delivery and page-table A/D writes stay in shared software.

- RDTSC samples at the reserved instruction's guest time. INVLPG uses
  the shared privilege and invalidation paths. Do not resume a native
  continuation whose source mapping might have expired.
- Eligible ring-zero byte IN and selected PIC/PIT OUT operations use
  the machine's synchronous port functions at the actual guest step.
  Reject potentially mapping-changing ports before I/O. A newly due
  deadline or pending interrupt ends the invocation after the I/O.
- CLI, STI and POPFD require an appropriate control mask. STI needs room
  for its shadow. TF and AC changes take an interpreter boundary.

## Precise execution without region rollback

A guest-memory miss redirects to a bank-1 service stub. XLEAVE returns
to bank 0. XGRET ends service before firmware reads its saved record or
makes another guest access. Use the [shared proofs](GUEST_MEMORY.md)
to retry, complete a qualified scalar store once or return the whole
instruction to the interpreter. Unexpected native traps are errors.

REP MOVS and STOS skip memory entirely at zero count. Otherwise
`cached_string` accepts a complete forward operation only with flat
segments, eligible alignment, one page per range, and the shared
`try_cached_copy` or `try_cached_repeat` proof. A missing MOVS grant
on either side leaves both walks to the interpreter. One-sided refill
would miss a source A-bit update after Windows ages a page. Physical
overlap, backwards traversal, multiple pages and long operations also
use the interpreter's original chunk and restart rules.

[PC validation](../experiments/B1_JIT.md) runs the same setup and slice
boundaries in both machines. Snapshot replay starts at a firmware
observation, outside any native invocation. Hardware context and jump
proofs are republished before re-entry.
