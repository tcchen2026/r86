# r86chip open work

The [system overview](README.md) links the current architecture, ISA
change order and tests. The [Windows observations](experiments/B1_JIT.md)
and [cost comparison](experiments/JIT_COST.md) define the reference points.
Follow the repository [working rules](../AGENTS.md) for Lead review and
Intern handoff.

## What would establish a usable Windows machine

1. Bring up [RamPort](rtl/src/main/scala/r86chip/Ram.scala) with an actual
   board backend. Check burst ordering, calibration, failed accesses,
   dirty eviction and cache coherence with native firmware. Ensure
   scanout sees [pixels still dirty in D](experiments/JIT_COST.md#framebuffer-visibility).
   Measure latency under competing display traffic.
2. Use the [PC firmware](firmware/pc_runtime.rs) with persistent board I/O.
   Provide a loader, an observable terminal trap, storage error reporting,
   timed scanout and input. Keep all guest state on one core. The disk
   model in [the harness](sim/pc.rs) has no media timing.
3. Time cold boot, opening an application, scrolling and dragging a window
   on each OS. Include input-to-frame latency, long stalls, device time
   and generation cost. Keep the same read-only seeds and recorded inputs.
   An idle frame or a high translation fraction cannot establish fluency.

## Where to spend the remaining budget

Use the slow Windows intervals to separate cold translation, interpreter
work, page services and native instruction fetch. Select changes by total
clocks per completed guest instruction and routed clock rate. Check logic,
block RAM and memory bandwidth together. Keep the independent
[interpreter objective](design/INTERPRETER.md#performance-objective-and-acceptance).
