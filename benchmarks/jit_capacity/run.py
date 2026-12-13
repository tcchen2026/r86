#!/usr/bin/env python3
"""Capture a private PM32 block corpus or remeasure one without booting a VM."""

import argparse
import csv
import hashlib
import json
import os
from pathlib import Path
import subprocess

ROOT = Path(__file__).resolve().parents[2]
CARGO = ["--locked", "--release", "--no-default-features"]


def digest(path):
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def compare(base, current):
    if (base / "matched.bin").read_bytes() != (current / "matched.bin").read_bytes():
        raise SystemExit("Matched inputs changed. Inspect coverage before comparing sizes.")

    def sizes(path):
        with (path / "capacity.csv").open() as f:
            return {r["backend"]: int(r["arena_bytes"]) for r in csv.DictReader(f)}

    before = sizes(base)
    for name, used in sizes(current).items():
        if name != "a32_capture":
            print(f"{name} bytes per block {100 * (used / before[name] - 1):+.2f}%")


def occupancy(lines):
    """Count actual record or table pressure separately from emitted bytes."""
    events = []
    for line in lines:
        if line.startswith("jit-capacity "):
            _, backend, cause, *fields = line.split()
            values = dict(field.split("=") for field in fields)
            unit = "tables" if backend == "a64" else "records"
            used, count = int(values["bytes"]), int(values[unit])
        elif line.startswith("jit cache: "):
            values = dict(field.split("=") for field in line.split()[2:])
            cause, unit = "endpoint", "tables"
            used, count = int(values["code_used"]), int(values["tables_used"])
        else:
            continue
        if used:
            events.append(dict(cause=cause, used_bytes=used, unit=unit, count=count,
                               per_mib=round(count * 1048576 / used, 2)))
    return events


def capture(args, env, manifest):
    # Use the same guest and deterministic clock for the capacity probes.
    bios = ROOT / "firmware/seabios/bios.bin"
    vga = ROOT / "firmware/seabios/vgabios-stdvga.bin"
    manifest["inputs"] = {p.name: digest(p) for p in (args.hdd, bios, vga)}
    targets = [("a32", "arm11mpcore", ",jit-arm32-pm16")]
    if args.live:
        targets += [("thumb", "cortex-a7", ",jit-t32"), ("a64", "cortex-a53", "")]
    corpus = args.out / "blocks.txt"
    for backend, cpu, extra in targets:
        arch = "aarch64" if backend == "a64" else "arm"
        target = arch + "-unknown-linux-musl" + ("eabihf" if arch == "arm" else "")
        build = ["cargo", "build", *CARGO, "--bin", "r86-run", "--target", target,
                 "--features", "jit-capacity,mcu,clock-rate" + extra]
        subprocess.run(build, cwd=ROOT, env=dict(env, RUSTFLAGS="-C linker=rust-lld"), check=True)
        binary = Path(env["CARGO_TARGET_DIR"]) / target / "release/r86-run"
        boot = [f"qemu-{arch}", "-cpu", cpu, str(binary), "--cpu-engine", "jit",
                "--clock", "deterministic", "--clock-ticks-per-step", "6",
                "--clock-rate-from-step", "800000000", "--net", "none",
                "--firmware-display", "vga", "--bios", str(bios), "--vga-bios", str(vga),
                "--hdd", str(args.hdd), "--hdd-frozen", "--mem-mib", str(args.mem_mib),
                "--steps", str(args.steps), "--print-frame-hash"]
        log = args.out / f"{backend}.log"
        print(f"Running {backend} with frozen disk, log in {log}", flush=True)
        with log.open("x") as f:
            run_env = dict(env, R86_JIT_CORPUS=str(corpus)) if backend == "a32" else env
            subprocess.run(boot, cwd=ROOT, env=run_env, stdout=f, stderr=subprocess.STDOUT, check=True)
        lines = log.read_text(errors="replace").splitlines()
        if not any(s.startswith(f"completed {args.steps} steps:") for s in lines):
            raise SystemExit(f"Missing endpoint in {log}")
        manifest[backend] = dict(build=build, boot=boot, binary_sha256=digest(binary),
                                 occupancy=occupancy(lines))
        for line in lines:
            if line.startswith(("jit-capacity ", "jit cache: ", "frame hash")):
                print(line)
    return corpus


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    source = parser.add_mutually_exclusive_group(required=True)
    source.add_argument("--corpus", type=Path, help="Reuse a previous blocks.txt")
    source.add_argument("--baseline", type=Path, help="Replay and compare with a result directory")
    source.add_argument("--hdd", type=Path, help="Boot a frozen seed under ARM user-mode QEMU")
    parser.add_argument("--out", required=True, type=Path, help="New results directory")
    parser.add_argument("--steps", type=int, default=1_260_000_000)
    parser.add_argument("--mem-mib", type=int, default=128)
    parser.add_argument("--live", action="store_true", help="Also boot Thumb and A64 on capture")
    args = parser.parse_args()
    if args.live and not args.hdd:
        parser.error("--live requires --hdd")
    if args.steps <= 0 or args.mem_mib <= 0:
        parser.error("steps and mem-mib must be positive")
    args.out = args.out.resolve()
    if args.out.exists():
        parser.error("choose a new output directory")
    env = os.environ.copy()
    env.pop("R86_JIT_CORPUS", None)
    env["CARGO_TARGET_DIR"] = str(Path(env.get("CARGO_TARGET_DIR", ROOT / "tmp/target-intern")).resolve())
    manifest = {}
    if args.baseline:
        previous = json.loads((args.baseline / "manifest.json").read_text())
        args.corpus = Path(previous["corpus"])
        if digest(args.corpus) != previous["corpus_sha256"]:
            parser.error("baseline corpus SHA-256 mismatch")
    args.out.mkdir(mode=0o700, parents=True)
    if args.hdd:
        args.hdd = args.hdd.resolve(strict=True)
        corpus = capture(args, env, manifest)
    else:
        corpus = args.corpus.resolve(strict=True)
    cmd = ["cargo", "run", *CARGO, "--example", "jit_capacity", "--features",
           "jit-t32,r86chip", "--", str(corpus), str(args.out / "matched.bin")]
    manifest.update(corpus=str(corpus), corpus_sha256=digest(corpus), replay=cmd)
    result = subprocess.run(cmd, cwd=ROOT, env=env, text=True, stdout=subprocess.PIPE, check=True)
    (args.out / "capacity.csv").write_text(result.stdout)
    (args.out / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")
    print(f"Corpus SHA-256 {manifest['corpus_sha256']}")
    print(result.stdout, end="")
    if args.baseline:
        compare(args.baseline, args.out)


if __name__ == "__main__":
    main()
