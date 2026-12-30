# Generating the cached system

Use [the ISS](../sim/rv32.rs) first for ISA changes. The
[microarchitecture](../design/RTL.md) implements it in Chisel.
Generate the two-bank system from this directory with

```sh
env -u CHISEL_FIRTOOL_PATH sbt -batch 'runMain r86chip.GenerateSystem 2 11 11 ../experiments/out/system'
```

Arguments are register banks, log2 instruction sets, log2 data sets and
output directory. Three optional trailing arguments select instruction
ways, data ways and log2 branch target sets. The defaults are 4, 4 and 12.
Use the emitted `r86_system.v` with [r86_ram.v](r86_ram.v).
The generator constrains CIRCT to plain Verilog. The testbenches use SystemVerilog.
The project pins Scala 2.13.18, Chisel 7.12.0 and sbt 1.12.11. Unset
`CHISEL_FIRTOOL_PATH` so Chisel resolves its matching compiler.

[system_rtl.py](../experiments/system_rtl.py) builds the firmware testbench
with Verilator. The default configuration has 256 KiB per cache.
`--sets 9 9` selects 64 KiB per cache. Both caches have four ways.
The fixture testbench uses the same system. Its Icarus build poisons
disabled outputs and rejects concurrent reads and writes to one physical
block RAM row. [The RAM wrapper](r86_ram.v) maps high logical address
bits to columns. Tables that overlap accesses compare the remaining
row bits. A writing cache data block suppresses all reads. Consumers
must honor read validity without relying on a read-during-write mode.

Use the [Console build](../board/tang138/README.md) for GW5AST-138C.
The [Nano build](../board/nano20/README.md) generates the one-bank
system for GW2AR-18C and forces the small cache arrays into block RAM.

The separate `--gowin` core probe uses Yosys and local copies of its library
files. Repairs and mapped primitive counts are reported in `area.json`.
`--pnr` adds a three-pin timing probe for GW5AST-138C with registers on
all inputs and outputs. It reports LUT4 and block RAM utilization against
device capacity and checks the clock constraint in `route.json`.
The probe is a timing experiment. It has no boot loader,
DDR PHY or video output. See [measurements](../experiments/RTL_NATIVE.md)
and [validation commands](../experiments/README.md).
