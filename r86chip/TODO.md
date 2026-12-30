# r86chip open work

The [system overview](README.md) links the current architecture, ISA
change order and tests. The [Windows observations](experiments/B1_JIT.md)
and [cost comparison](experiments/JIT_COST.md) define the reference points.
Follow the repository [working rules](../AGENTS.md) for Lead review and
Intern handoff.

## What would establish a usable Windows machine

1. The [Console](board/tang138/README.md) uses SDRAM0, a volatile loader,
   a terminal trap, UART disk service and frame readback after cache drain.
   Check external memory timing under competing display traffic. Ensure
   scanout sees [pixels still dirty in D](experiments/JIT_COST.md#framebuffer-visibility).
2. Add live display and input to the [PC firmware](firmware/pc_runtime.rs).
   Keep guest state on one core and report storage failures explicitly.
3. Time cold boot, opening an application, scrolling and dragging a window
   on each OS. Include input-to-frame latency, long stalls, device time
   and generation cost. Keep the same read-only seeds and recorded inputs.
   An idle frame or a high translation fraction cannot establish fluency.

## Performance priorities

Use the slow Windows intervals to separate cold translation, interpreter
work, page services and native instruction fetch. Select changes by total
clocks per completed guest instruction and routed clock rate. Check logic,
block RAM and memory bandwidth together. Keep the independent
[interpreter objective](design/INTERPRETER.md#performance-objective-and-acceptance).

## Tang Nano 20K

Use the [Windows 3.1 runs](board/nano20/README.md#windows-31) to
measure interpreter and SDRAM changes beyond the desktop. Keep the
same clock and inputs for each comparison. Check shared changes on
the Console's 32-bit workloads as well.
