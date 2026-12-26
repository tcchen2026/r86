# Cached system measurements

Run the [native checks](../README.md#checks) and
[Windows workloads](B1_JIT.md) on identical binaries before interpreting
clocks. Report both logic and memory. The current data is simulation
and a timing probe. See the [paired Windows results](#paired-32-mib-results)
and [framebuffer measurements](#framebuffer-visibility). Board throughput
and ASIC timing remain unknown.

## Fit on GW5AST-138C

Two register banks and 256 KiB each of instruction and data cache.
Both caches have four ways and 32-byte lines. Synthesis includes the
core, caches, prediction, all guest tables and the native ports.

| Stage | Result |
| --- | --- |
| Yosys 0.52, GW5A, no wide LUTs | 9,568 LUT1–4, 1,253 ALU, 2,965 FF, 325 BSRAM, 147 RAM16SDP4, zero DSP |
| Target | GW5AST-LV138PG484AC1/I0, 60 MHz constraint, router2, registered three-pin probe |

| Core | Seed | Routed LUT4 sites | FF | BSRAM | Estimated MHz |
| --- | ---: | ---: | ---: | ---: | ---: |
| `de98ef5` | 86 | 9,741 | 3,173 | 194 | 86.00 |
| `de98ef5` | 87 | 9,754 | 3,173 | 194 | 66.99 |
| GLD and GLINK | 86 | 9,797 | 3,183 | 194 | 75.86 |
| GLD and GLINK | 87 | 9,776 | 3,183 | 194 | 80.41 |
| GLD, GLINK and per-set LRU | 86 | 9,865 | 3,182 | 196 | 80.73 |
| GLD, GLINK and per-set LRU | 87 | 9,877 | 3,182 | 196 | 75.69 |
| LRU and 4,096 prediction rows | 86 | 9,978 | 3,183 | 204 | 77.53 |
| LRU and 4,096 prediction rows | 87 | 9,987 | 3,183 | 204 | 75.26 |
| Four instruction ways, 64 KiB D | 86 | 9,862 | 3,153 | 202 | 75.37 |
| Four instruction ways, 64 KiB D | 87 | 9,856 | 3,153 | 202 | 75.06 |
| Four instruction ways, 256 KiB D | 86 | 9,974 | 3,151 | 304 | 79.42 |
| Four instruction ways, 256 KiB D | 87 | 9,951 | 3,151 | 304 | 83.23 |
| 256 KiB D and firmware return prediction | 86 | 9,928 | 3,182 | 304 | 76.65 |
| 256 KiB D and firmware return prediction | 87 | 9,934 | 3,182 | 304 | 86.94 |
| Four-round multiply | 86 | 10,564 | 3,182 | 304 | 79.94 |
| Four-round multiply | 87 | 10,575 | 3,182 | 304 | 74.52 |
| Two prediction ways | 86 | 10,701 | 3,199 | 317 | 71.21 |
| Two prediction ways | 87 | 10,697 | 3,199 | 317 | 78.80 |
| Limited write permission | 86 | 10,859 | 3,226 | 317 | 77.98 |
| Limited write permission | 87 | 10,811 | 3,226 | 317 | 76.13 |
| Native unaligned RAM | 86 | 10,852 | 3,226 | 317 | 78.76 |
| Native unaligned RAM | 87 | 10,851 | 3,226 | 317 | 77.80 |
| Four data ways | 86 | 10,984 | 3,262 | 322 | 68.81 |
| Four data ways | 87 | 10,959 | 3,262 | 322 | 81.41 |
| Data CPL tags | 86 | 11,010 | 3,264 | 322 | 71.62 |
| Data CPL tags | 87 | 11,003 | 3,264 | 322 | 66.50 |
| Carry rotates and double shifts | 86 | 11,201 | 3,269 | 322 | 79.97 |
| Carry rotates and double shifts | 87 | 11,146 | 3,269 | 322 | 82.82 |
| CPL-tagged jump table and local I refill rows | 86 | 11,175 | 3,314 | 325 | 77.66 |
| CPL-tagged jump table and local I refill rows | 87 | 11,151 | 3,314 | 325 | 71.01 |
| GCMP and registered predictor collision check | 86 | 11,274 | 3,327 | 325 | 68.57 |
| GCMP and registered predictor collision check | 87 | 11,246 | 3,327 | 325 | 65.82 |
| Demand instruction fills and 128 data translation rows in A | 86 | 11,857 | 3,324 | 325 | 62.75 |
| Demand instruction fills and 128 data translation rows in A | 87 | 11,870 | 3,324 | 325 | 64.99 |
| Select PLRU set and way from the fill pulse | 86 | 11,871 | 3,324 | 325 | 65.51 |
| Select PLRU set and way from the fill pulse | 87 | 11,879 | 3,324 | 325 | 65.12 |
| Discard D tag reads during tag writes | 86 | 11,769 | 3,321 | 325 | 77.00 |
| Discard D tag reads during tag writes | 87 | 11,788 | 3,321 | 325 | 81.96 |
| Check JR targets in A | 86 | 11,877 | 3,321 | 325 | 69.80 |
| Check JR targets in A | 87 | 11,871 | 3,321 | 325 | 65.98 |
| Defer promotion of a new I line | 86 | 11,903 | 3,321 | 325 | 80.65 |
| Defer promotion of a new I line | 87 | 11,908 | 3,321 | 325 | 71.83 |
| Train JAL through the commit port | 86 | 11,819 | 3,309 | 325 | 80.24 |
| Train JAL through the commit port | 87 | 11,839 | 3,309 | 325 | 79.73 |

The larger of the last two results uses 78.93% of the [core budget](../README.md),
leaving 3,161 routed sites. The 325 BSRAMs leave 15 on this device.
Mapped primitives alone omit packing and the timing fixture. The probe
registers the inputs and observes the outputs. It excludes external RAM
calibration, storage, display, I/O bridges and board startup. All builds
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
Its `cache_estimate` is a fixed two-way host traffic heuristic. Use
[system_rtl.py](system_rtl.py) for actual RTL clocks. The current
four-way caches take `--sets 9 9` for the 64 KiB pair. Subtract
cumulative endpoints before division.

## Windows

### 32 MiB system

The [small workloads](B1_JIT.md) leave 24 MiB to Windows. The Windows 98
run from reset through the drag completed 1,022,016,391 x86 instructions
in 1,210,196,608 steps. The three firmware runs matched 300,133 interpreter
observations, guest RAM and the final frame. The RAM model waits 48 clocks
per request and takes eight clocks per 32-bit beat.

| Firmware | RV32 words over the whole run | Clocks/completed x86 in the two loops |
| --- | ---: | ---: |
| `de98ef5` | 63,681,924,583 | 7.79 |
| `b96ce1c` with GLD and GLINK | 62,011,793,501 | 7.12 |
| `49483c9` with resident literals, selectors and register frames | 56,959,738,117 | 6.26 |
| Same binary with per-set LRU | 56,959,738,117 | 6.05 |

The two loops start at 620M and 710M. Each completes 524,288 instructions
with no disk transfers. The following RTL windows also cover Win+R, the
last key and a mouse drag. The last two columns use identical firmware
and window images. Only the replacement policy changes. Across these five
samples, external fills plus dirty evictions fell from 815,420 to 712,819.
Each window starts with cold hardware caches. Final RAM sync is excluded
from clocks.

| Windows 98 start (M steps) | Completed | Disk words | `de98ef5` clocks | `49483c9` clocks | LRU clocks |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 620 | 524,288 | 0 | 3,592,250 | 2,632,515 | 2,591,703 |
| 710 | 524,288 | 0 | 4,572,765 | 3,927,732 | 3,756,332 |
| 960 | 524,220 | 14,448 | 203,361,913 | 189,747,472 | 180,962,477 |
| 1,140 | 239,551 | 0 | 59,439,065 | 50,072,679 | 47,760,646 |
| 1,180 | 524,275 | 0 | 35,340,409 | 31,281,704 | 29,884,953 |

The Windows 2000 runs completed 6,150,667,127 x86 instructions in
6,270,196,608 steps through the final key. Both matched 1,536,654 CPU
observations, guest RAM and the final frame. Total RV32 instructions
fell from 228,763,487,837 at `de98ef5` to 214,106,043,085 at `49483c9`.
The boot and input samples use the same memory layout, burst costs and
cache sizes as Windows 98. Each matches its baseline guest RAM digest,
instruction count and disk transcript.

| Windows 2000 start (M steps) | Completed | Disk words | `de98ef5` clocks | `49483c9` clocks | LRU clocks |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 950 | 524,287 | 0 | 46,518,827 | 42,791,893 | 39,668,913 |
| 1,360 | 524,267 | 28,896 | 162,111,070 | 110,161,723 | 104,201,176 |
| 3,800 | 527,655 | 111,843 | 80,731,978 | 69,867,202 | 67,597,215 |
| 4,520 | 524,285 | 8,901 | 23,896,578 | 20,782,548 | 19,874,142 |
| 6,260 | 524,283 | 4,128 | 80,759,775 | 70,986,163 | 67,029,770 |

### Branch target table

Both systems use per-set LRU. Replay the same RAM image and I/O stream
for each table size. Windows 98 uses firmware `cba8991`.
Windows 2000 uses `49483c9`. Sum the five Windows 98 windows and the
first four Windows 2000 windows. All nine windows take fewer clocks
with the larger table at the cost of eight more BSRAMs.

| Workload | Completed x86 | 1,024 rows, clocks | 4,096 rows, clocks | Change |
| --- | ---: | ---: | ---: | ---: |
| Windows 98 | 2,336,622 | 253,416,445 | 248,043,950 | −2.12% |
| Windows 2000 | 2,100,494 | 231,341,446 | 226,575,633 | −2.06% |

### Instruction cache associativity

Keep those nine images and 4,096 prediction rows. At 256 KiB I and
64 KiB D, each replay takes fewer clocks with four instruction ways,
tree PLRU and per-way invalidation. Bursts include fills and dirty
evictions during execution. The RAM model charges 48 clocks per request
and eight per 32-bit word.

| Workload | Two ways, clocks | Four ways, clocks | Change | Two ways, bursts | Four ways, bursts |
| --- | ---: | ---: | ---: | ---: | ---: |
| Windows 98 | 248,043,950 | 230,253,374 | −7.17% | 688,200 | 545,773 |
| Windows 2000 | 226,575,633 | 210,787,305 | −6.97% | 832,954 | 706,377 |

### Data cache capacity

Keep the same images, model and instruction cache. Increasing D from
1,024 to 4,096 sets costs 102 additional BSRAMs. The registered probe
uses 304 of the device's 340 blocks. Use `--sets 11 10` to measure the
smaller D cache when budgeting board peripherals.

| Workload | 64 KiB D, clocks | 256 KiB D, clocks | Change | 64 KiB D, bursts | 256 KiB D, bursts |
| --- | ---: | ---: | ---: | ---: | ---: |
| Windows 98 | 230,253,374 | 211,219,035 | −8.27% | 545,773 | 391,134 |
| Windows 2000 | 210,787,305 | 188,545,779 | −10.55% | 706,377 | 525,536 |

### Firmware return prediction

With 256 KiB per cache, predict a firmware RET from the last write
to x1. A stale guess follows normal JALR recovery. Use the same five
Windows 98 images and the 3,800M, 4,520M and 6,260M Windows 2000
images with the same memory model. The JALR columns count redirects
at X, including non-return indirect jumps.

| Workload | Last target, JALR | x1, JALR | Last target, clocks | x1, clocks | Change |
| --- | ---: | ---: | ---: | ---: | ---: |
| Windows 98 | 998,794 | 652,661 | 211,219,035 | 209,846,922 | −0.65% |
| Windows 2000 | 276,218 | 181,004 | 126,472,637 | 126,019,666 | −0.36% |

### RV32M latency

Keep firmware return prediction and the same images. Multiply in four
rounds instead of 32. Cache traffic is unchanged. The 3,800M Windows 2000
sample executes 94,345 multiplies and saves 2,641,660 clocks. Many of
these operations scale the device clock on I/O.

| Workload | Start (M steps) | 32 rounds, clocks | Four rounds, clocks | Change |
| --- | ---: | ---: | ---: | ---: |
| Windows 98 | 1,140 | 36,412,902 | 36,278,194 | −0.37% |
| Windows 2000 | 3,800 | 55,533,390 | 52,891,730 | −4.76% |
| Windows 2000 | 6,260 | 53,797,461 | 53,322,637 | −0.88% |

### Branch target associativity

Use 4,096 sets, four-round multiply and the same 48+8 RAM model. The
Windows 98 images at 550M, 960M, 1,140M and 1,180M use `c831b02` firmware.
Reuse the two Windows 2000 images above. Each image executes fewer clocks
with a second prediction way. The registered system uses 13 more BSRAMs.

| Workload | Direct, clocks | Two ways, clocks | Change | Direct, bursts | Two ways, bursts |
| --- | ---: | ---: | ---: | ---: | ---: |
| Windows 98 | 187,817,175 | 185,393,360 | −1.29% | 314,143 | 306,500 |
| Windows 2000 | 106,214,367 | 103,540,836 | −2.52% | 345,361 | 330,836 |

### Writes near translated code

Use the two prediction ways and the 48+8 RAM model. Compare `c07e87f`
with [limited writes](../design/GUEST_MEMORY.md). The Windows 98 run from
reset through the drag retired 48,313,764,254 versus 45,575,697,499 RV32
words. Both matched 300,133 CPU observations, RAM and the final frame.
The 130M sample repeatedly stores within one 64-byte range on a watched
page. The four separate RTL samples save 4.15% of aggregate clocks.

| Start (M steps) | Page grants only, clocks | Limited writes, clocks | Change |
| ---: | ---: | ---: | ---: |
| 130 | 23,527,362 | 16,714,454 | −28.96% |
| 960 | 129,060,295 | 128,856,056 | −0.16% |
| 1,140 | 30,977,986 | 29,857,016 | −3.62% |
| 1,180 | 20,675,700 | 20,347,420 | −1.59% |

### Interpreter startup and native RAM

Use the 32 MiB PC and the 48+8 burst model. At 40M steps the Windows 2000
firmware stack shares a page with translated BIOS code. A page-bounded
interpreter store can use the current write direction once after code
notification. The 522,462-instruction sample takes 232,371,590 clocks on
`326f2e4`, 178,946,831 on `952fd92` and 167,697,708 after prefix dispatch
in `1a5949f`.

Rebuild `1a5949f` with the [unaligned RAM flag](B1_JIT.md) and compare
with that revision's original build. The linked interpreter shrinks from
363,688 to 344,588 bytes. Word counts overstate the gain because a split
access holds X while the cache processes both words.

| Startup sample | Original RV32 words | Unaligned RV32 words | Original clocks | Unaligned clocks |
| --- | ---: | ---: | ---: | ---: |
| Windows 98 at 10M | 104,765,492 | 103,031,251 | 116,670,007 | 115,428,050 |
| Windows 2000 at 40M | 152,087,086 | 147,747,951 | 167,697,708 | 166,769,875 |

With the same native RAM setting, `874cac6` reduces the Windows 98 PIT
sample at 130M from 16,494,531 to 15,554,255 clocks. The smaller walk
result in `b23a43d` brings Windows 2000 at 40M to 161,825,287 clocks
despite increasing memory bursts from 4,349 to 29,881.

### Data cache associativity

Replay identical `326f2e4` firmware windows on the `1daec6a` system and
with four data ways. Capacity stays at 256 KiB per cache. Four-way D
uses tree PLRU and reads the dirty bits with the tags, saving one cycle
per lookup in the refill sequencer. All five cold windows improve with
the 48+8 RAM model. Bursts count external fills and dirty evictions.

| Workload and starts (M steps) | Two ways, clocks | Four ways, clocks | Change | Two ways, bursts | Four ways, bursts |
| --- | ---: | ---: | ---: | ---: | ---: |
| Windows 98 at 710, 1,120, 1,140 | 86,519,063 | 85,368,844 | −1.33% | 143,838 | 135,510 |
| Windows 2000 at 3,800, 6,260 | 92,588,256 | 90,998,211 | −1.72% | 277,454 | 266,330 |

### Windows 2000 disk writes

From reset through the drag, `326f2e4` and `3a6758b` complete
6,150,667,127 x86 instructions in 6,270,196,608 steps. Both match
1,536,654 CPU observations, guest RAM and the final frame. Total RV32
words fall from 201,285,407,743 to 166,218,401,081. This includes the
startup changes, the new compiler flags and batched IDE writes.

The later system also uses four data ways. The 6,110M window spends
much of the earlier run issuing individual HDD data writes. Both runs
transfer identical disk words, including their order and values. Use
the 48+8 RAM model for both. The host supplies no disk latency.

| Start (M steps) | Disk words | `326f2e4` clocks | `3a6758b` clocks | Change |
| ---: | ---: | ---: | ---: | ---: |
| 3,800 | 111,843 | 43,290,142 | 40,472,759 | −6.51% |
| 6,110 | 74,949 | 82,459,615 | 29,350,497 | −64.41% |
| 6,260 | 4,128 | 49,300,142 | 46,478,288 | −5.72% |

### Data page reuse across privilege changes

Compare `3a6758b` with [CPL-tagged data pages](../design/GUEST_MEMORY.md).
The first 960M Windows 2000 steps complete 840,822,626 x86 instructions.
Total native words fall from 29,918,751,810 to 29,819,873,685 (−0.33%).
At 950M, frequent transitions between CPL 0 and 3 make reuse valuable.
The 524,287-instruction window takes 24,814,827 versus 24,050,923 clocks
(−3.08%) with the 48+8 RAM model. External bursts rise from 83,252 to
84,172. This comparison changes firmware and hardware together.

### Carry rotates and double shifts

With `9c83d2c` and the [extended shifter](../design/RTL.md), the
Windows 98 workload from reset through the drag retires 40,550,306,028
and 40,133,471,531 native instructions respectively (−1.03%). At 110,
830, 1,140 and 1,180M steps, aggregate RTL clocks fall from 142,419,097
to 140,643,563 (−1.25%). All four windows improve. The replay includes
1,812,084 completed x86 instructions and uses the 48+8 burst model.

### Repeated string comparisons

Relative to `a05bce7`, [bounded native scans](../design/RUNTIME.md)
reduce Windows 98 native words from 40,133,471,531 to 39,526,881,717
(−1.51%) through the drag. The RTL effect varies with the code in the
window. With 48+8 RAM the three early samples at 230, 240 and 330M
steps take 108,834,222 versus 95,396,835 clocks (−12.35%). The individual
changes are +0.04%, −14.80% and −38.54%. The five later samples at
550, 710, 830, 1,140 and 1,180M take 72,288,851 versus 72,936,148
clocks (+0.90%) with 1.43% more external bursts. In Windows 2000 the
950M window falls from 23,741,473 to 23,346,685 clocks (−1.66%).

### Reusing jumps across privilege changes

Compare `8ecfdb2` with the [2,048-row jump table](../design/RTL.md)
and per-way instruction refill rows. The first 960M Windows 2000 steps
retire 29,637,909,225 versus 29,333,498,963 native words (−1.03%).
At 950M the matched RTL window falls from 23,346,685 to 22,181,428 clocks
(−4.99%) with 81,420 versus 81,896 external bursts. Both runs complete
524,287 x86 instructions under the 48+8 RAM model.

### Interpreter arithmetic alongside translation

Use the [32 MiB Windows 98 workload](B1_JIT.md) through the drag.
Each build matched 300,133 CPU observations, guest RAM and the final
frame. Compare each row with its predecessor. The sample column lists
the starts in millions of steps. Sum the clocks for those windows
under 48+8 RAM. The sample sets differ between rows.

| Build | Whole-run RV32 words | Sample starts | Prior clocks | New clocks | Change |
| --- | ---: | --- | ---: | ---: | ---: |
| `c6bcd34` | 39,470,897,800 | — | — | — | — |
| `d493972` skip unused SB16 output | 38,812,013,233 | 830 | 21,356,309 | 17,607,318 | −17.55% |
| `a475967` GCMP and predictor timing | 38,797,658,959 | 550, 620 | 6,740,854 | 6,516,695 | −3.33% |
| `bd7cf79` memory POP and bit strings | 38,259,579,668 | 130, 1040 | 92,621,473 | 91,645,741 | −1.05% |
| `r86chip-flags` | 37,227,353,538 | 110, 130 | 90,013,621 | 87,291,857 | −3.02% |

GCMP saves 5.93% of retired words in the two comparison loops and
0.04% over the full run. The last row keeps the same 919,578,809
translated guest instructions. It uses chip status operations for the
remaining interpreted instructions. Bursts rise from 26,253 to 27,048
in its two windows. Linked interpreter text falls from 344,468 to
334,016 bytes. Including CPU and leaf helpers, the body occupies
341,016 bytes, above the [256 KiB objective](../design/INTERPRETER.md).
The firmware has 838,816 bytes of text and 352,444 of read-only data.

### Instruction fills and translation retries

Replay identical window images on both systems with 48+8 RAM. The two
OS builds use the same `7b2b404` firmware text. Their flat images differ
only in three source line numbers for CPU diagnostics.
Defer instruction misses until older words have drained. Keep 128 data translations in
the A stage, still backed by the same 1,024 entries. A replica refill
retries the native word and issues no external transaction by itself.
Count fills plus dirty evictions separately from these retries.

| PC and start (M steps) | Refills before → after | Bursts before → after | Prior clocks | New clocks | Change |
| --- | ---: | ---: | ---: | ---: | ---: |
| Windows 98, 620 and 710 | 13,552 → 605 | 13,810 → 13,421 | 4,342,486 | 4,227,399 | −2.65% |
| Windows 2000, 950 | 42,731 → 19,935 | 78,831 → 69,320 | 21,919,888 | 20,735,045 | −5.41% |

### PC block index

Keep the 1.5 MiB arena and 8,192 heat slots fixed. Grouping each set's
four EIPs at `2c60dbc` saves 32 KiB on RV32 and leaves translation
counts unchanged. Double the [index](../design/CODE_CACHE.md) and link
undo storage for the second comparison. This costs 480 KiB of external
RAM and no FPGA resources. All ten windows use the same `6fd504f` RTL,
48+8 RAM and the five starts per OS listed above. Count compiled blocks
and retired RV32 words over the complete runs, clocks over the samples.

| Workload | Records | Compiled blocks | Arena clears | Whole-run RV32 words | Sample clocks |
| --- | ---: | ---: | ---: | ---: | ---: |
| Windows 98 | 8,192 | 127,280 | 5 | 37,158,756,791 | 153,648,472 |
| Windows 98 | 16,384 | 96,515 | 4 | 36,061,088,469 | 148,747,136 |
| Windows 2000 | 8,192 | 1,026,306 | 46 | 151,727,284,843 | 169,483,674 |
| Windows 2000 | 16,384 | 739,116 | 33 | 134,534,750,068 | 158,090,934 |

All ten samples take fewer clocks. The aggregate reductions are 3.19%
and 6.72%. At 1,360M Windows 2000 uses 104,233 bursts, up from 103,546
despite a 9.34% clock reduction. Both OS runs reach the same peak heap
of 4,298,216 out of 4,653,056 bytes. The two configurations match on
guest observations, RAM and final frames.

### Paired 32 MiB results

Use [the frozen PC commands](B1_JIT.md#reproduce) with 24 MiB for
Windows. Compare `de98ef5` with firmware `bc9b615` and RTL `fbc6f0a`.
The measured firmware ELF has SHA-256
`f2112eabb3c866e22044d7d67f6d565aa3b0056768f4eae278d6c8968247797d`.
The full ISS runs match the interpreter at the step and observation
counts [above](#32-mib-system), including guest RAM and final frames.
Translated counts are completed x86 instructions. RV32 totals include
the interpreter, compiler, services and device work.

| Run | Completed x86 | Translated x86 | Baseline RV32 words | New RV32 words | Change |
| --- | ---: | ---: | ---: | ---: | ---: |
| Windows 98 | 1,022,016,391 | 922,975,619 | 63,681,924,583 | 34,672,469,591 | −45.55% |
| Windows 2000 | 6,150,667,127 | 5,830,356,678 | 228,763,487,837 | 129,348,006,902 | −43.46% |

Both runs use 4,298,216 of 4,653,056 heap bytes at peak and touch
559,636 bytes of stack. The [linked size](native_size.py) is 334,632
bytes for the interpreter, including its 74,432-byte main loop. CPU
helpers add 7,000 bytes. At 341,632 bytes this exceeds the independent
[256 KiB target](../design/INTERPRETER.md#performance-objective-and-acceptance).
Separate MMU text is 22,584 bytes. Total firmware text and read-only
data are 835,760 and 352,396 bytes.

The [paired replays](B1_JIT.md#from-a-pc-observation-to-rtl) below
start with cold hardware caches. Each burst costs 48 clocks per request
plus eight per 32-bit beat. Count line fills and dirty write-backs
before the diagnostic sync. Clocks cover only the sampled intervals.

| Windows | Start (M steps) | Completed x86 | Baseline clocks | New clocks | Change | Baseline bursts | New bursts |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 98 | 620 | 524,288 | 3,592,250 | 1,867,503 | −48.01% | 10,906 | 6,323 |
| 98 | 710 | 524,288 | 4,572,765 | 2,221,438 | −51.42% | 18,313 | 6,758 |
| 98 | 960 | 524,220 | 203,361,913 | 98,631,099 | −51.50% | 581,243 | 127,279 |
| 98 | 1,140 | 239,551 | 59,439,065 | 22,331,471 | −62.43% | 184,713 | 32,581 |
| 98 | 1,180 | 524,275 | 35,340,409 | 15,764,730 | −55.39% | 115,502 | 35,421 |
| **98** | **All five** | **2,336,622** | **306,306,402** | **140,816,241** | **−54.03%** | **910,677** | **208,362** |
| 2000 | 950 | 524,287 | 46,518,827 | 17,773,900 | −61.79% | 222,930 | 58,032 |
| 2000 | 1,360 | 524,267 | 162,111,070 | 53,713,314 | −66.87% | 555,399 | 103,113 |
| 2000 | 3,800 | 527,655 | 80,731,978 | 33,963,532 | −57.93% | 311,212 | 80,115 |
| 2000 | 4,520 | 524,285 | 23,896,578 | 11,986,676 | −49.84% | 83,542 | 28,091 |
| 2000 | 6,260 | 524,283 | 80,759,775 | 34,383,735 | −57.42% | 370,384 | 99,923 |
| **2000** | **All five** | **2,624,777** | **394,018,228** | **151,821,157** | **−61.47%** | **1,543,467** | **369,274** |

The five-window totals give 60.265 clocks per completed x86 on
Windows 98 and 57.842 on Windows 2000. The two Windows 98 loops
alone take 3.900 clocks per instruction. With unchanged firmware,
checking JR targets in A (`1d1e832`) saves 0.71% and 0.42% against
`6fd504f`. Delaying promotion of a newly filled I line (`cdcfe8e`)
then saves 2,923 and 9,947 bursts, reducing clocks by 0.26% and 0.82%.
Moving JAL training to commit saves 11,175 clocks over all ten windows.
It adds 43 bursts and costs 14, 4 and 324 clocks in the two Windows 98
loops and the 1,360M Windows 2000 sample, respectively.

The totals exclude a separate Windows 2000 reset window. The first
527,241 completed instructions cost 4.08% more RV32 words with the RAM
range shortcut in `bc9b615` than with `cd555cd`. On `cdcfe8e` RTL
the cost rises from 93,428,607 to 95,791,097 clocks (+2.53%). This is
12.38% below the original `de98ef5` system's 109,323,719 clocks.

### Framebuffer visibility

Use [the RGB565 monitor](B1_JIT.md#timing-framebuffer-stores) on the
same windows. The final digit or the first mouse movement of the drag
is queued at the start. Ranges give first and last changed stores in
clocks from reset release, including cold resume. The 24+1 column
uses the new image with a 24-clock request and one clock per beat.
All three 48+8 pairs match on the entire 640×340 RGB565 frame after sync.

| Event | Start (M steps) | X Y W H | Baseline 48+8 | New 48+8 | Last at 24+1 | Net changed pixels | Stale pixels before sync |
| --- | ---: | --- | ---: | ---: | ---: | ---: | ---: |
| 98 key | 1,140 | `116 70 6 9` | 20,277,590–20,383,786 | 9,715,767–9,794,804 | 8,291,766 | 31 | 0 → 15 |
| 98 drag | 1,180 | `82 22 208 200` | 18,644,550–35,332,044 | 8,599,997–15,758,594 | 12,926,356 | 40,574 | 3,988 → 21,387 |
| 2000 key | 6,260 | `220 178 5 9` | 28,220,391–28,586,863 | 15,984,908–16,029,254 | 14,307,415 | 17 | 0 → 1 |

At 60 MHz the final digit's last change falls from 340 to 163 ms
on Windows 98 and from 476 to 267 ms on Windows 2000. The drag
rectangle covers part of the moving window. The replay ends before
the next movement or button release. External RAM still differs from
the CPU view at the stale pixels. Scanout needs a coherent source.
These timings exclude display transfer, physical storage latency and
input delivery to a board.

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
