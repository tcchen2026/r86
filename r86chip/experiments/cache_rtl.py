#!/usr/bin/env python3
"""Compare the cached system and a slow burst RAM with the ISS.

Builds `r86_system` (Cache.scala) with rtl/tests/system_tb.sv and runs the
xlate_rtl.py fixtures and benchmarks plus rtl.py's programs. Each
run must match the ISS trap, retired count, written registers and RAM after
dirty write-back. Eight sets (32 lines per cache) force
evictions in the small system. system_rtl.py defines the full geometry.

Usage: cache_rtl.py --out DIR --simulator r86chip-sim
"""
import argparse
import json
from pathlib import Path
import subprocess

import rtl
import system_rtl
import xlate_rtl

HERE = Path(__file__).resolve().parent
RTL = HERE.parent / "rtl"


def build(out, small):
    directory = out / ("small" if small else "full")
    sources = system_rtl.generate(directory, bits=3, data_bits=3) if small else system_rtl.generate(directory)
    return system_rtl.testbench(directory, sources)


def run(executable, path, gold, ram, latency, gaps, seed):
    command = ["vvp", executable] if executable.suffix == ".vvp" else [executable]
    log = subprocess.run([*command, f"+IMAGE={path.with_suffix('.hex')}", f"+SEED={seed}",
                          f"+LATENCY={latency}", f"+GAPS={gaps}", f"+RAM_BYTES={len(ram)}"],
                         text=True, capture_output=True)
    label = f"{path.name} latency={latency} gaps={gaps}"
    assert log.returncode == 0, (label, log.stdout[-1500:], log.stderr[-500:])
    registers = [[None] * 32 for _ in range(2)]
    retired, trap, memory, count = 0, None, None, None
    for line in log.stdout.splitlines():
        parts = line.split()
        if not parts:
            continue
        if parts[0] == "R":
            retired += 1
            if int(parts[4], 16):
                rd = int(parts[5], 16)
                registers[rd // 32][rd % 32] = int(parts[6], 16)
        elif parts[0] == "T":
            trap = tuple(int(x, 16) for x in parts[1:4])
        elif parts[0] == "M":
            memory = parts[1]
        elif parts[0] == "C":
            count = tuple(int(x) for x in parts[1:4])
    assert trap == (gold["pc"], gold["cause"], gold["value"]), (label, trap, gold["pc"], gold["cause"], gold["value"])
    assert retired == gold["retired_native"], (label, retired, gold["retired_native"])
    for bank in range(2):
        for reg, value in enumerate(registers[bank]):
            if value is not None:
                assert value == gold["registers"][bank][reg], (label, bank, reg, hex(value))
    assert memory == gold["ram_fnv64"], (label, "RAM after sync")
    assert count and count[1] == retired, (label, "missing simulation counters")
    if path.name in ("wrong_path_fetch_fault", "cold_return_at_limit"):
        # Just the caller's line and the last line of RAM. A discarded
        # fallthrough must not start an external read beyond that line.
        assert count[2] == 2, (label, "unexpected RAM requests", count)
    return count


def publication_cases():
    """Published code must see dirty D lines and preserve later write-back."""
    from xlate_rtl import EBREAK, Program, b as branch, i, jal, s

    # These addresses alias in the small I and D caches. Warm
    # both lines, edit them back-to-back and immediately execute them.
    p = Program()
    a, b = 0x1200, 0x9200
    p.li(21, 0)
    for target in (a, b):
        p.at(target, i(0x13, 0, 21, 21, 1), i(0x67, 0, 0, 1, 0))
        p.emit(jal(1, target - p.pc))
    p.li(3, a)
    p.li(4, b)
    p.li(5, i(0x13, 0, 21, 21, 5))
    p.li(6, i(0x13, 0, 21, 21, 9))
    # Get both data lines first so the stores hit.
    p.emit(i(3, 2, 0, 3, 0), i(3, 2, 0, 4, 0),
           s(0x23, 2, 3, 5, 0), s(0x23, 2, 4, 6, 0), 0x100f)
    for target in (b, a):
        p.emit(jal(1, target - p.pc))
    p.li(5, 0x51)
    p.emit(s(0x23, 0, 4, 5, 2), 0x100f)
    p.emit(jal(1, b - p.pc))
    yield "publish-colliding-lines", p.finish()

    # A spanning guest store uses the independent WordAccess write port.
    # It changes the high byte of an ADDI at the end of one native line and
    # the low byte of the next. RAM must still receive the full dirty data.
    p = Program()
    target = 0x1301c
    p.li(19, 0)
    p.li(20, 0)
    p.at(target, i(0x13, 0, 20, 20, 1), i(0x13, 0, 19, 19, 2), i(0x67, 0, 0, 1, 0))
    p.fill(0x3000)
    p.emit(jal(1, target - p.pc))
    p.li(3, 0x301f)
    p.li(4, 0x9301)
    p.emit(s(0x27, 1, 3, 4, 0), 0x100f)
    p.emit(jal(1, target - p.pc))
    yield "publish-spanning-guest-store", p.finish()

    # Run past the prediction table reset sweep even on the small caches.
    # Three jumps compete for two ways. Replace a learned jump with a
    # fall-through instruction, then an indirect jump with changing targets.
    p = Program()
    p.li(11, 2100)
    p.emit(i(0x13, 0, 11, 11, -1), branch(1, 11, 0, -4))
    p.li(17, 0)
    a, b, c = 0x3ffc, 0x7ffc, 0xbffc
    ret = i(0x67, 0, 0, 1, 0)
    p.at(a, jal(0, 0x2200 - a), i(0x13, 0, 17, 17, 8), ret)
    p.at(b, jal(0, 0x2300 - b))
    p.at(c, jal(0, 0x2250 - c))
    p.at(0x2200, i(0x13, 0, 17, 17, 1), ret)
    p.at(0x2250, i(0x13, 0, 17, 17, 3), ret)
    p.at(0x2300, i(0x13, 0, 17, 17, 2), ret)
    for target in (a, a, b, c, b, a):
        p.emit(jal(1, target - p.pc))
    p.li(3, a)
    p.li(4, i(0x13, 0, 17, 17, 4))
    p.emit(s(0x23, 2, 3, 4, 0), 0x100f)
    p.emit(jal(1, a - p.pc))
    p.li(4, i(0x67, 0, 0, 5, 0))
    p.emit(s(0x23, 2, 3, 4, 0), 0x100f)
    for target in (0x2300, 0x2200):
        p.li(5, target)
        p.emit(jal(1, a - p.pc))
    # Train the same RET from several callers. A write immediately before
    # RET skips the trap at each original return address. A stale prediction
    # must lose to the actual JALR operand even with backpressure.
    p.at(0x2400, i(0x13, 0, 1, 1, 4), ret)
    for _ in range(4):
        p.emit(jal(1, 0x2400 - p.pc), EBREAK)
    # LW followed by JR dispatches a jump table. The second target has
    # bit zero set. Also check a displaced JALR writing its link to x1.
    p.li(18, 0)
    p.at(0x2500, i(0x03, 2, 6, 5, 0), i(0x67, 0, 0, 6, 0), EBREAK)
    p.at(0x2600, 0x2700, 0x2801)
    p.at(0x2700, i(0x13, 0, 18, 18, 1), ret)
    p.at(0x2800, i(0x13, 0, 18, 18, 2), ret)
    p.at(0x2900, i(0x13, 0, 18, 18, 4), ret)
    for entry in (0x2600, 0x2604):
        p.li(5, entry)
        p.emit(jal(1, 0x2500 - p.pc))
    p.li(5, 0x2905)
    p.emit(i(0x67, 0, 1, 5, -4))
    yield "publish-changing-branches", p.finish()

    # Fill all four I ways of a small set. Rewrite the fourth target while
    # its old bytes are resident, then exceed the set's capacity.
    p = Program()
    p.li(20, 0)
    targets = [0x20e0 + k * 4096 for k in range(5)]
    for k, target in enumerate(targets):
        p.at(target, i(0x13, 0, 20, 20, k + 1), i(0x67, 0, 0, 1, 0))
    for target in targets[:4]:
        p.emit(jal(1, target - p.pc))
    p.li(3, targets[3])
    p.li(4, i(0x13, 0, 20, 20, 32))
    p.emit(s(0x23, 2, 3, 4, 0), 0x100f)
    for k in (3, 1, 2, 0, 3, 2, 4, 1, 0, 3):
        p.emit(jal(1, targets[k] - p.pc))
    yield "publish-four-ways", p.finish()

    # Dirty every way in the last small D set. Publish all four lines,
    # force an eviction, then leave four dirty rows for the final sync.
    p = Program()
    p.li(20, 0)
    for k, target in enumerate(targets):
        p.at(target, EBREAK, i(0x67, 0, 0, 1, 0))
        p.li(3 + k, target)
        p.li(8 + k, i(0x13, 0, 20, 20, 1 << k))
    for k in range(4):
        p.emit(s(0x23, 2, 3 + k, 8 + k, 0))
    p.emit(0x100f)
    for target in targets[:4]:
        p.emit(jal(1, target - p.pc))
    p.emit(i(3, 2, 13, 3, 0), s(0x23, 2, 7, 12, 0),
           s(0x23, 0, 3, 12, 29), 0x100f)
    p.emit(jal(1, targets[4] - p.pc))
    yield "publish-dirty-eviction", p.finish()

    # Different D sets can share a physical row of the byte RAM. Sweep
    # store-to-load spacing across the write edge. Save each loaded word
    # separately so a later correct read cannot hide a lost one.
    p = Program()
    p.at(0x6000, 0x789abcde)
    p.at(0x7000, 0x12345678)
    p.li(3, 0x6000)
    p.li(4, 0x7000)
    p.li(5, 0x65)
    p.emit(i(3, 2, 6, 3, 0), i(3, 2, 7, 4, 0))
    for gap in range(4):
        p.emit(s(0x23, 0, 3, 5, gap))
        for _ in range(gap):
            p.emit(i(0x13, 0, 5, 5, 1))
        p.emit(i(3, 2, 8 + gap, 4, 0))
    p.emit(i(3, 2, 12, 3, 0))
    yield "store-shared-row", p.finish()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--simulator", type=Path, required=True)
    parser.add_argument("--only")
    args = parser.parse_args()
    out = args.out.resolve()
    images = out / "images"
    images.mkdir(parents=True, exist_ok=True)
    fixtures = list(xlate_rtl.cases()) + list(publication_cases())
    for name, image, fault_pc, _ in rtl.cases():
        assert fault_pc < 0 and len(image) % 32 == 0, name
        fixtures.append((name, image))
    benches = [(f"bench-{name}-{n}", build_image(n)) for name, _, build_image in xlate_rtl.benchmarks()
               for n in (100, 300)]
    golds = {}
    for name, ram in fixtures + benches:
        path = images / name
        path.with_suffix(".bin").write_bytes(ram)
        path.with_suffix(".hex").write_text("\n".join(f"{x:02x}" for x in ram) + "\n")
        golds[name] = json.loads(subprocess.run(
            [str(args.simulator), "native", str(path.with_suffix(".bin"))],
            text=True, capture_output=True, check=True).stdout)
    runs = 0
    small, full = build(out, True), build(out, False)
    for name, ram in fixtures + benches:
        if args.only and args.only not in name:
            continue
        for executable, latency, gaps, seed in ((small, 0, 0, 1), (small, 5, 1, 2), (full, 9, 1, 3)):
            run(executable, images / name, golds[name], ram, latency, gaps, seed)
            runs += 1
    print(f"PASS: {len(fixtures) + len(benches)} images, {runs} runs equal the ISS, including RAM after write-back")
    # Cost of generated code with the intended cache size and a 24-clock RAM.
    for name, source, _ in xlate_rtl.benchmarks():
        points = []
        for n in (100, 300):
            cycles, retired, requests = run(full, images / f"bench-{name}-{n}", golds[f"bench-{name}-{n}"],
                                            b"\0" * xlate_rtl.SIZE, 24, 0, 1)
            points.append((xlate_rtl.BUDGET - golds[f"bench-{name}-{n}"]["registers"][0][20], cycles, requests))
        x86, clocks, requests = (points[1][k] - points[0][k] for k in range(3))
        print(f"bench {name}: {clocks / x86:.2f} clocks per x86 instruction with caches "
              f"({requests} RAM requests in the measured part)")


if __name__ == "__main__":
    main()
