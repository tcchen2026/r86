#!/usr/bin/env python3
"""Run the shared x86 Machine as RV32IM firmware with large simulated RAM.

Always run the Rust ISS first. --engine rtl also runs the same binary on
the cached system under Verilator and checks all RAM and retirements.
Host-side loading/decompression sets up a direct-kernel boot, not BIOS boot.
Only --prefix accepts the exact step limit without a guest boot marker.
"""
import argparse
import hashlib
import json
import math
import os
from pathlib import Path
import struct
import subprocess
import sys
import lua_assets
import compare_machine
from jit_diagnostics import HISTOGRAM_FLAGS
import system_rtl

ROOT = Path(__file__).resolve().parents[2]
TARGET = ROOT / os.environ.get("CARGO_TARGET_DIR", "target")
FIRMWARE = ROOT / "r86chip/firmware"


def command(args, *, cwd=ROOT, env=None):
    subprocess.run([str(a) for a in args], cwd=cwd, env=env, check=True)


def flatten_elf(path):
    blob = path.read_bytes()
    if blob[:7] != b"\x7fELF\x01\x01\x01" or struct.unpack_from("<H", blob, 18)[0] != 243:
        raise ValueError("firmware must be a little-endian RV32 ELF")
    entry, phoff = struct.unpack_from("<II", blob, 24)
    phsize, phnum = struct.unpack_from("<HH", blob, 42)
    if entry != 0x1000 or phsize != 32 or phoff + phnum * phsize > len(blob):
        raise ValueError("invalid firmware ELF entry/program headers")
    chunks = []
    for n in range(phnum):
        kind, offset, va, pa, filesz, memsz, _, _ = struct.unpack_from("<8I", blob, phoff+n*phsize)
        if kind == 1:
            if not (0x1000 <= pa == va and filesz <= memsz and pa+memsz <= 0x800000
                    and offset+filesz <= len(blob)):
                raise ValueError("firmware segment outside assigned native RAM")
            if any(pa < a+size and a < pa+memsz for a, size, _ in chunks):
                raise ValueError("overlapping firmware segments")
            chunks.append((pa, memsz, blob[offset:offset+filesz]))
    if not chunks:
        raise ValueError("firmware has no loadable segment")
    image = bytearray(max(a+size for a, size, _ in chunks)-0x1000)
    for address, _, contents in chunks:
        image[address-0x1000:address-0x1000+len(contents)] = contents
    return image


def finish(args, metadata):
    report = json.loads((args.out / "iss-run.json").read_text())
    passed = report["marker"] and report["status"] == 3
    prefix = args.prefix and report["status"] == 4 and report["x86_steps"] == args.x86_steps
    if prefix and "cause: Breakpoint" not in report["trap"]:
        raise ValueError("bounded run did not stop at EBREAK")
    passed |= prefix
    if metadata.get("jit"):
        passed = passed and report.get("jit_native_steps", 0) > 0 and report.get("jit_invocations", 0) > 0
        if metadata.get("lua") and not prefix:
            passed = passed and report.get("jit_user_steps", 0) > 0
    if metadata.get("extensions"):
        passed = passed and report.get("chip_extensions") == 1
    if metadata.get("arithmetic_only"):
        passed = passed and report.get("chip_extensions") == 2
    if passed and metadata.get("reference"):
        comparison = compare_machine.compare(args.out, prefix=prefix)
        if not comparison["passed"]:
            print("FAIL: reference comparison: " + json.dumps(comparison))
            return 1
    if passed and args.engine == "rtl":
        sources = system_rtl.generate(args.out / "sys", banks=args.rf_banks)
        executable = system_rtl.build(args.out / "sys", sources)
        system_rtl.verify(executable, args.out, args.cycles, args.latency, args.seconds)
    label = "PASS PREFIX" if prefix else "PASS"
    print((label if passed else "INCOMPLETE") + ": " + json.dumps(report))
    return 0 if passed else 2


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--iso", type=Path, default=ROOT / "refs/TinyCore-current.iso")
    parser.add_argument("--out", type=Path, default=ROOT / "r86chip/experiments/out/tinycore")
    parser.add_argument("--engine", choices=("iss", "rtl"), default="iss")
    parser.add_argument("--seconds", type=float, default=900)
    parser.add_argument("--rv-steps", type=int, default=300_000_000_000)
    parser.add_argument("--cycles", type=int, default=1_000_000_000_000)
    parser.add_argument("--x86-steps", type=int, default=1_300_000_000)
    parser.add_argument("--lua", action="store_true", help="require the guest Lua arithmetic, coroutine and file-I/O workload")
    parser.add_argument("--jit", action="store_true", help="enable the experimental same-core B1 translator")
    primitives = parser.add_mutually_exclusive_group()
    primitives.add_argument("--extensions", action="store_true", help="use chip EFLAGS and memory in the interpreter")
    primitives.add_argument("--arithmetic-only", action="store_true", help="use chip EFLAGS, leave the TLB to the translator")
    parser.add_argument("--rf-banks", type=int, choices=(1, 2), help="RTL RF banks (default: 1; the B1 JIT requires 2)")
    diagnostics = parser.add_mutually_exclusive_group()
    diagnostics.add_argument("--histogram", action="store_true", help="write cumulative translation counters at the endpoint")
    diagnostics.add_argument("--boundaries", action="store_true", help="record guest state at firmware observation boundaries for differential debugging")
    parser.add_argument("--reference", action="store_true", help="also execute a separately labelled host reference")
    parser.add_argument("--prefix", action="store_true", help="accept the exact bounded endpoint without a boot marker")
    parser.add_argument("--latency", type=int, default=24, help="clocks before each RAM burst")
    args = parser.parse_args()
    if args.extensions and args.jit:
        parser.error("--extensions and --jit select separate build experiments")
    if args.rf_banks is None:
        args.rf_banks = 2 if args.jit else 1
    if args.jit and args.rf_banks != 2:
        parser.error("the separate B1 JIT requires two RF banks")
    args.out = args.out.resolve()
    args.iso = args.iso.resolve()
    if not math.isfinite(args.seconds) or min(args.seconds, args.rv_steps, args.cycles, args.x86_steps) <= 0:
        parser.error("limits must be positive")
    if args.latency < 0:
        parser.error("negative RAM latency")
    args.out.mkdir(parents=True, exist_ok=True)
    if args.extensions:
        features = "machine,r86chip-native"
    elif args.arithmetic_only:
        features = "machine,r86chip-flags"
    else:
        features = "machine,r86chip"
    firmware_env = os.environ.copy()
    firmware_env.setdefault("CARGO_TARGET_RISCV32IM_UNKNOWN_NONE_ELF_RUSTFLAGS",
                            "-C target-feature=+zba,+relax,+unaligned-scalar-mem")
    command(["cargo", "rustc", "--locked", "--release", "--no-default-features", "--features", features,
             "--bin", "r86chip-machine", "--target", "riscv32im-unknown-none-elf", "--", "-C",
             f"link-arg=-T{FIRMWARE / 'machine.ld'}", "-C", "link-arg=--relax", "-C", "relocation-model=static"],
            env=firmware_env)
    elf = TARGET / "riscv32im-unknown-none-elf/release/r86chip-machine"
    # Keep an immutable copy of the executable associated with these boot inputs.
    (args.out / "firmware.elf").write_bytes(elf.read_bytes())
    (args.out / "firmware.bin").write_bytes(flatten_elf(elf))
    command(["cargo", "build", "--locked", "--release", "--bin", "r86chip-machine"])
    prepare = [TARGET / "release/r86chip-machine", args.iso, args.out, args.x86_steps]
    if args.lua:
        prepare.extend(["--lua-tree", lua_assets.prepare(ROOT / "r86chip/experiments/out/lua-assets")])
    if args.reference:
        prepare.append("--reference")
        if args.prefix:
            prepare.append("--prefix")
    if args.jit:
        prepare.append("--jit")
    if args.boundaries:
        prepare.append("--boundaries")
    command(prepare)
    if args.histogram:
        cfg = args.out / "config.bin"
        control = bytearray(cfg.read_bytes())
        struct.pack_into("<I", control, 28, struct.unpack_from("<I", control, 28)[0] | HISTOGRAM_FLAGS)
        cfg.write_bytes(control)
    inputs = [args.iso, args.out / "firmware.elf", args.out / "guest.ram", args.out / "config.bin"]
    metadata = dict(engine="iss", native_ram_mib=512, x86_ram_mib=128,
                    rf_banks=args.rf_banks, histogram=args.histogram,
                    lua=args.lua, jit=args.jit, extensions=args.extensions, arithmetic_only=args.arithmetic_only,
                    boundaries=args.boundaries, reference=args.reference,
                    lua_packages=lua_assets.PACKAGES if args.lua else {},
                    boot="host-decompressed direct kernel; RV32IM/B1 firmware",
                    limits=dict(seconds=args.seconds, rv_steps=args.rv_steps,
                                cycles=args.cycles, x86_steps=args.x86_steps),
                    hashes={str(p): hashlib.sha256(p.read_bytes()).hexdigest() for p in inputs})
    (args.out / "iss-inputs.json").write_text(json.dumps(metadata, indent=2) + "\n")
    command(["cargo", "build", "--locked", "--release", "--no-default-features", "--features", "r86chip",
             "--bin", "r86chip-sim"])
    command([TARGET / "release/r86chip-sim", "machine", args.out / "firmware.elf",
             args.out, args.rv_steps, args.seconds])
    return finish(args, metadata)


if __name__ == "__main__":
    sys.exit(main())
