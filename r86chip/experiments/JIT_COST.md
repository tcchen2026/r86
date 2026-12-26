# Cached system measurements

Run the [native checks](../README.md#checks) and
[Windows workloads](B1_JIT.md) on identical binaries before interpreting
clocks. Report both logic and memory. The current data is simulation
and a timing probe. Board throughput and ASIC timing remain unknown.

## Fit on GW5AST-138C

Two register banks, 256 KiB instruction cache and 64 KiB data cache.
Both caches have two ways and 32-byte lines. Synthesis includes the
core, caches, prediction, all guest tables and the native ports.

| Stage | Result |
| --- | --- |
| Yosys 0.52, GW5A, no wide LUTs | 7,988 LUT1–4, 1,235 ALU, 2,827 FF, 194 BSRAM, 63 RAM16SDP4, zero DSP |
| Target | GW5AST-LV138PG484AC1/I0, 60 MHz constraint, router2, registered three-pin probe |

| Core | Seed | Routed LUT4 sites | FF | BSRAM | Estimated MHz |
| --- | ---: | ---: | ---: | ---: | ---: |
| `de98ef5` | 86 | 9,741 | 3,173 | 194 | 86.00 |
| `de98ef5` | 87 | 9,754 | 3,173 | 194 | 66.99 |
| GLD and GLINK | 86 | 9,797 | 3,183 | 194 | 75.86 |
| GLD and GLINK | 87 | 9,776 | 3,183 | 194 | 80.41 |

Use the routed LUT4 occupancy for the 10K and 15K comparisons. Mapped
logic primitives alone omit packing and the timing fixture. The probe
registers the inputs and observes the outputs. It excludes external RAM
calibration, storage, display, I/O bridges and board startup. Both builds
fit the same 60 MHz constraint. The frequency ordering reverses across
seeds. Compare cycles at a common clock. These estimates do not establish
a board clock or timing signoff.

```sh
for seed in 86 87; do
  python3 -B r86chip/experiments/system_rtl.py --out "tmp/r86chip/route-$seed" \
    --pnr yowasp-nextpnr-himbaechel-gowin --seed "$seed"
done
```

The measured build used Chisel 7.12.0, Scala 2.13.18, sbt 1.12.11,
firtool 1.146.0, Verilator 5.032, Icarus 12 and
`yowasp-nextpnr-himbaechel-gowin==0.11.1.0.post826`.
[Library preparation](rf_probe.py) adjusts local copies of the Yosys
data files. Check `area.json` for actual patches and hashes. Check
`route.json` for timing and occupancy. Hardware contracts are in
[RTL.md](../design/RTL.md).

## Matched TinyCore prefixes

The host prepares 128 MiB of RAM from `refs/TinyCore-current.iso`
(SHA-256 `0539cbcadc241e529c368ffefb2dd63676ea09f2b7a49706f61b81f83889223d`).
The prepared guest RAM has SHA-256
`bcf924b6efa0f4c9d4da0da385a8d64e07c02b62244ab593ac4cdd69e8924df1`.
No Lua overlay. Both revisions use release builds with debug info,
workload flags 14 (translation and cumulative counters), two banks
and the same 24-clock RAM model. Clocks start after deasserting reset
and stop at the firmware EBREAK before diagnostic write-back.

| Endpoint in guest steps | a294095, 64+64 KiB | b93ccff, 64+64 KiB | b93ccff, 256+64 KiB |
| ---: | ---: | ---: | ---: |
| 1,000,000 | 79,517,067 | 83,001,177 | 81,700,764 |
| 4,000,000 | 113,685,846 | — | 100,410,963 |
| 10,000,000 | 415,953,920 | 202,588,060 | 184,481,954 |
| Clocks/completed x86, 1M–10M | 37.38 | 13.29 | 11.42 |

The first million is 2.75% slower in the 256+64 KiB build. The subsequent
nine million completed instructions run 2.81× faster at equal capacity,
3.27× faster with the larger instruction cache. The full ten-million-step
comparison includes cold setup. Neither ratio is a Windows speedup.

Over 4M–10M the same firmware with translation disabled retires
166.78 native words per completed instruction. With translation enabled
it retires 10.90 and translates 98.85% of completed instructions. All
compilation, service, device and interpreter work counts. Both modes
agree on the guest CPU, TSC, completion counters, RAM digest and serial.
JIT results cannot satisfy the [interpreter objective](../design/INTERPRETER.md).

```sh
export CARGO_TARGET_DIR=tmp/target-intern
D=$PWD/tmp/r86chip/tiny-jit
CARGO_PROFILE_RELEASE_DEBUG=2 python3 -B r86chip/experiments/tinycore.py \
  --out "$D" --engine iss --reference --prefix --x86-steps 1000000 --jit --histogram
python3 -B r86chip/experiments/jit_cost.py --template "$D" \
  --case tinycore --start 4000000 --end 10000000 --out "$D/cost"
```

[tinycore.py](tinycore.py) loads a direct kernel and runs a bounded
prefix with `--prefix`. Use `--engine rtl` to check the generated
image on hardware simulation. Use a separate output directory per endpoint.
[jit_cost.py](jit_cost.py) enables the histogram for both endpoints.
Its `cache_estimate` is a host-only traffic heuristic. Use
[system_rtl.py](system_rtl.py) for actual RTL clocks, with `--sets 10 10`
for the smaller pair. Subtract cumulative endpoints before division.

## Windows

### 32 MiB system

The [small workloads](B1_JIT.md) leave 24 MiB to Windows. The Windows 98
run from reset through the drag completed 1,022,016,391 x86 instructions
in 1,210,196,608 steps. With GLD and GLINK, total RV32 words fell from
63,681,924,583 at `de98ef5` to 62,011,793,501. Both firmware runs matched
300,133 interpreter observations, guest RAM and the final frame.

These two loop windows each completed 524,288 guest instructions with no
disk transfers. The RAM model waits 48 clocks per request and takes eight
clocks per 32-bit beat. Both windows together went from 7.79 to 7.12
clocks per completed instruction. They exclude input processing.

| Windows 98 start (M steps) | de98ef5 words | GLD and GLINK words | de98ef5 clocks | GLD and GLINK clocks |
| ---: | ---: | ---: | ---: | ---: |
| 620 | 1,971,232 | 1,530,376 | 3,592,250 | 3,082,522 |
| 710 | 2,014,398 | 1,709,628 | 4,572,765 | 4,385,922 |

### 128 MiB guest reference

The following reference uses `b93ccff` with 128 MiB guest RAM.
See [the PC procedure](B1_JIT.md) for the frozen disks, boot parameters,
inputs and observation rules. The first 527,310 Win2000 steps include the
SeaBIOS ROM-to-shadow copy. Qualifying the actual PAM write direction
reduced this reset interval from 754,575,149 to 96,838,704 RTL clocks.
Both executions completed 527,246 guest instructions and produced guest
RAM FNV-1a `2f1240b95f5542b9`.

Use `x86_completed` in each `iss-run.json` as the denominator for
the matching `rtl-run.json`. The start number is a step count. Each
sample starts with empty hardware caches and retains any firmware RAM,
including translations. Disk transfers have a one-clock device wait
per word and no simulated media delay. A rendering or HLT-heavy sample
can have few completed instructions. Do not project a hot interval onto
a complete boot, a user interaction or a different clock rate.

The full PC runs reached Notepad with the expected text. Windows 98
matched 231,734 CPU observations through step 930,196,608. Windows 2000
matched 647,768 through step 2,630,196,608. Guest RAM and the complete
final frame matched each reference. The rows below are separate RTL
replays. The last row per OS starts at the final key press and runs
196,608 guest steps. It includes work after the key and excludes scanout.

| PC | Start (M steps) | Completed | Native words | Clocks | Clocks/completed | Disk words |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Windows 98 | 110 | 524,288 | 34,999,189 | 39,957,517 | 76.21 | 0 |
| Windows 98 | 550 | 524,288 | 2,706,984 | 4,567,814 | 8.71 | 0 |
| Windows 98 | 620 | 524,288 | 2,086,018 | 3,477,112 | 6.63 | 0 |
| Windows 98 | 710 | 524,283 | 3,292,054 | 5,085,438 | 9.70 | 0 |
| Windows 98 | 780 | 524,283 | 15,490,989 | 21,300,305 | 40.63 | 0 |
| Windows 98 | 830 | 524,197 | 61,405,545 | 93,812,529 | 178.96 | 10,320 |
| Windows 98 | 850 | 524,251 | 41,936,362 | 58,944,496 | 112.44 | 0 |
| Windows 98 | 910 | 524,103 | 94,925,892 | 122,427,888 | 233.60 | 0 |
| Windows 98 | 930 | 176,181 | 36,998,516 | 47,155,002 | 267.65 | 0 |
| Windows 2000 | 160 | 524,288 | 8,244,867 | 11,337,605 | 21.62 | 0 |
| Windows 2000 | 950 | 524,278 | 24,948,291 | 48,013,840 | 91.58 | 38,055 |
| Windows 2000 | 1,260 | 524,265 | 30,897,749 | 53,504,978 | 102.06 | 37,152 |
| Windows 2000 | 1,360 | 524,288 | 3,280,325 | 5,236,487 | 9.99 | 0 |
| Windows 2000 | 1,850 | 527,674 | 21,549,607 | 35,496,338 | 67.27 | 0 |
| Windows 2000 | 2,260 | 524,288 | 22,895,938 | 36,480,488 | 69.58 | 16,512 |
| Windows 2000 | 2,340 | 524,287 | 9,646,361 | 16,329,031 | 31.15 | 0 |
| Windows 2000 | 2,600 | 524,283 | 46,650,220 | 79,739,080 | 152.09 | 8,256 |
| Windows 2000 | 2,630 | 196,607 | 9,796,582 | 17,567,804 | 89.35 | 0 |
