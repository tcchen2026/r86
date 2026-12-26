# Generating the cached system

Use [the ISS](../sim/rv32.rs) first for ISA changes. The
[microarchitecture](../design/RTL.md) implements it in Chisel.
Generate the two-bank system from this directory with

```sh
env -u CHISEL_FIRTOOL_PATH sbt -batch 'runMain r86chip.GenerateSystem 2 11 10 ../experiments/out/system'
```

Arguments are register banks, log2 instruction sets, log2 data sets and
output directory. Use the emitted SV files with [r86_ram.v](r86_ram.v).
The project pins Scala 2.13.18, Chisel 7.12.0 and sbt 1.12.11. Unset
`CHISEL_FIRTOOL_PATH` so Chisel resolves its matching compiler.

[system_rtl.py](../experiments/system_rtl.py) builds the firmware testbench
with Verilator. The default configuration has 256 KiB I and 64 KiB D.
`--sets 9 10` selects 64 KiB per cache with four I ways and two D ways.
The fixture testbench uses the same system. Its Icarus build assigns X to
same-edge block RAM read/write collisions. No initialized RAM or specific
read-during-write mode is required in hardware.

The Gowin flow uses Yosys with GW5A support and local copies of its library
files. Repairs and mapped primitive counts are reported in `area.json`.
`--pnr` adds a three-pin timing probe for GW5AST-138C with registers on
all inputs and outputs. Inspect `route.json` for occupied LUT4 sites and the
clock estimate. The probe is a timing experiment. It has no boot loader,
DDR PHY or video output. See [measurements](../experiments/RTL_NATIVE.md)
and [validation commands](../experiments/README.md).
