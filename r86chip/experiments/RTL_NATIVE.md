# Cached system checks

The two testbenches instantiate [r86_system](../rtl/src/main/scala/r86chip/System.scala).
See [the pipeline](../design/RTL.md), [commands](../README.md#checks)
and [measured area and clocks](JIT_COST.md).

## Native programs

[system_tb.sv](../rtl/tests/system_tb.sv) varies burst latency and
inter-beat stalls. All backing sizes must be a multiple of 32 bytes.
Read faults can occur at the start of the next line, including the
second word of a guest access. Device accesses in these fixtures fail.

[rtl.py](rtl.py) checks a sequential oracle against the Rust ISS on
two banks, then compares all retirements, register writes, traps and
synchronized RAM for the requested bank counts. One-bank RTL rejects
bank instructions. Verilator runs with zero and seven clocks of request
delay. The optional four-state run uses Icarus with unknown same-edge RAM
read/write data. [xlate_rtl.py](xlate_rtl.py) tests the translator words
with the Rust ISS as the oracle. Use `--bench` for hand-written loops.

[cache_rtl.py](cache_rtl.py) checks native, translator and code-publication
fixtures in a small eviction-heavy configuration and in the normal system.
The marker at sync covers the entire active RAM, including dirty evictions.

## Firmware

[system_machine_tb.cpp](../rtl/tests/system_machine_tb.cpp) loads a
preloaded [TinyCore](TINYCORE.md) or assembly fixture, or a
[PC window](B1_JIT.md). It stops at a terminal trap and drains dirty
cache lines. [system_rtl.py](system_rtl.py) requires EBREAK at the ISS PC,
equal native retirement and guest step counts, and identical FNV-1a
digests of native and guest RAM. PC windows also check all native I/O words.
A timeout, missing observation or unconsumed transaction fails the run.
All CPU timings exclude the final diagnostic cache drain.
