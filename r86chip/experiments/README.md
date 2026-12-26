# System experiments

Follow the [ISA change order](../README.md#guide). Choose tests by
the affected behavior. Use the [root commands](../README.md#checks)
to build the ISS and cached system.

- [Frozen Windows](B1_JIT.md) compares uninterrupted firmware on the
  instruction simulator with an independent host PC. The same program
  can replay selected windows on RTL, including native disk transfers.
- [Cost and fit](JIT_COST.md) defines the endpoints, ROM and synthetic
  fixtures, cache geometry and placement scope. [RTL_NATIVE.md](RTL_NATIVE.md)
  explains the two RTL testbenches.
- [TinyCore](TINYCORE.md) loads a prepared kernel. [jit_checks.py](jit_checks.py)
  also reuses this firmware with small protected-mode programs.
- [interpreter_checks.py](interpreter_checks.py) compares software and
  native leaves with translation disabled. [interpreter_cost.py](interpreter_cost.py)
  and [interpreter_prefix.py](interpreter_prefix.py) measure limited loops
  and prefixes. The [interpreter objective](../design/INTERPRETER.md)
  has separate acceptance workloads.
- ISS options `--profile` and `--tlb-stats` attribute native PCs and
  translation outcomes. [TlbStats](../sim/tlb_stats.rs) counts qualified
  attempts before native bus checks. [cache_estimate.rs](../sim/cache_estimate.rs)
  estimates traffic. Use RTL for clocks.
- [tlb_probe.py](tlb_probe.py) and [guest_memory_cost.py](guest_memory_cost.py)
  isolate translation, memory and address operations. [rf_probe.py](rf_probe.py)
  compares storage primitives and provides the local Yosys library preparation.
