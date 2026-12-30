#!/usr/bin/env python3
"""Build and check the cached r86_system. Optional GW5A map and timing probe.

Each image is an ISS run directory produced by tinycore.py, jit_checks.py or
r86-run r86chip --rtl-at. Compare after dirty lines reach the RAM model.
The routing probe exposes all ports through registers on three package pins.
It cannot boot a board or measure external memory timing.
"""
import argparse
from collections import Counter
import json
import os
from pathlib import Path
import re
import shutil
import subprocess

from rf_probe import prepare_library

RTL = Path(__file__).resolve().parents[1] / "rtl"


I_BITS, D_BITS = 11, 11


def generate(out, bits=I_BITS, banks=2, data_bits=D_BITS):
    env = os.environ.copy()
    env.pop("CHISEL_FIRTOOL_PATH", None)
    subprocess.run(["sbt", "-batch", f'runMain r86chip.GenerateSystem {banks} {bits} {data_bits} "{out}"'],
                   env=env, cwd=RTL, check=True)
    return [out / "r86_system.v", RTL / "r86_ram.v"]


def testbench(directory, sources, four_state=False):
    files = [*sources, RTL / "tests/system_tb.sv"]
    with (directory / "fixture-build.log").open("w") as log:
        subprocess.run(["verilator", "--binary", "--timing", "--top-module", "system_tb",
                        "-Wno-TIMESCALEMOD", "-Wno-WIDTH", "--Mdir", directory / "obj", *files],
                       check=True, stdout=log, stderr=subprocess.STDOUT)
        if four_state:
            subprocess.run(["iverilog", "-g2012", "-DR86_POISON_COLLISIONS", "-s", "system_tb", "-o", directory / "system.vvp", *files],
                           check=True, stdout=log, stderr=subprocess.STDOUT)
    return directory / "obj/Vsystem_tb"


def build(out, sources, video=False):
    flags = "-O3 -std=c++17"
    if video:
        flags += " -DR86_VIDEO_BOX"
        sources = [*sources, RTL / "tests/video_box.sv"]
    subprocess.run(["verilator", "--cc", "--exe", "--build", "--top-module", "r86_system",
                    "-O3", "-CFLAGS", flags, "--Mdir", out / "obj", *sources,
                    RTL / "tests/system_machine_tb.cpp"], check=True)
    return out / "obj/Vr86_system"


def build_tang(project):
    """Replay PC windows on the generated board core, memory bridge and SDRAM pins."""
    top = (project / "top.v").read_text()
    clock = re.search(r"localparam MHZ = (\d+);", top)
    if not clock:
        raise ValueError(f"{project}: missing board clock")
    obj = project / "window_obj"
    defines = ["-DR86_NANO20K"] if (project / "nano.cst").exists() else []
    subprocess.run([
        "verilator", *defines, "--cc", "--exe", "--build", "-j", "2", "--top-module", "tang_window",
        "--prefix", "Vr86_system", f"-GMHZ={clock[1]}", "--Mdir", obj, "-Wno-WIDTH",
        "-O3", "-CFLAGS", "-O3 -std=c++17 -DR86_TANG_SDRAM",
        RTL.parent / "board/tang138/window_tb.sv", project / "memory.v", project / "sdram.v",
        project / "r86_system.v", project / "r86_ram.v", RTL / "tests/system_machine_tb.cpp",
    ], check=True)
    return obj / "Vr86_system"


def pc_layout(image, iss):
    layout = [iss[key] for key in ("config", "heap", "video", "guest_base", "native_bytes")]
    if (not all(isinstance(n, int) and n % 4096 == 0 and 0 < n <= 136 << 20 for n in layout)
            or any(x >= y for x, y in zip(layout, layout[1:]))
            or (image / "window.ram").stat().st_size != layout[-1]
            or (image / "window.io").stat().st_size != 8 * iss["io_words"]):
        raise ValueError(f"{image}: invalid PC replay layout")
    return layout


def check_result(image, iss, result):
    if not (result["synced"] and result["trap"] and result["trap_cause"] == 3):
        raise ValueError(f"{image}: RTL did not reach EBREAK and sync: {result}")
    fields = ["pc", "retired_native", "ram_fnv64", "guest_ram_fnv64", "x86_steps"]
    if "start" in iss:
        fields.append("io_words")
    for field in fields:
        if result[field] != iss[field]:
            raise ValueError(f"{image}: {field} differs, RTL {result[field]}, ISS {iss[field]}")


def frame_hash(image, result):
    value = result.get("frame_fnv64")
    if not isinstance(value, str) or not re.fullmatch(r"[0-9a-f]{16}", value):
        raise ValueError(f"{image}: missing or invalid RGB565 hash, rebuild and rerun with --video-box")
    return value


def verify(executable, image, cycles=100_000_000_000, latency=24, seconds=None, beat=1, video_box=None):
    iss = json.loads((image / "iss-run.json").read_text())
    command = [executable, image, str(cycles), str(latency), str(beat)]
    if "start" in iss:
        command.extend(map(str, pc_layout(image, iss)))
    elif "cause: Breakpoint" not in iss["trap"] or iss["status"] not in (3, 4):
        raise ValueError(f"{image}: require a completed boot or bounded ISS run")
    if video_box is not None:
        if "start" not in iss or iss.get("panel") is not True:
            raise ValueError(f"{image}: require a checked 640x340 RGB565 PC window")
        command.extend(map(str, video_box))
    result = json.loads(subprocess.check_output(command, timeout=seconds))
    check_result(image, iss, result)
    if video_box is not None:
        box = result.get("video_box", {})
        if [box.get(k) for k in ("x", "y", "width", "height")] != list(video_box):
            raise ValueError(f"{image}: missing or incorrect video rectangle")
        frame_hash(image, result)
    (image / "rtl-run.json").write_text(json.dumps(result, indent=2) + "\n")
    completed = iss["x86_completed"]
    cost = f"{result['cycles'] / completed:.2f} clocks/x86" if completed else "no completed x86 instructions"
    print(f"PASS {image} {result['cycles']} clocks, {cost}", flush=True)
    if video_box is not None:
        print("Video stores", result["video_box"], flush=True)
    return result


def probe(ports):
    """Exercise all input and output paths without needing hundreds of pins."""
    counts = {"input": 0, "output": 0}
    pins = [".clock(clock)"]
    for name, port in ports.items():
        if name == "clock":
            continue
        direction = port["direction"]
        bus = {"input": "stim", "output": "resp"}[direction]
        start = counts[direction]
        counts[direction] += len(port["bits"])
        pins.append(f".{name}({bus}[{counts[direction]-1}:{start}])")
    connections = ",\n    ".join(pins)
    return f"""module r86_probe(input clock,input stimulus,output reg response);
  reg [{counts['input']-1}:0] stim;
  wire [{counts['output']-1}:0] resp;
  reg [{counts['output']-1}:0] observed;
  always @(posedge clock) begin
    stim <= {{stim[{counts['input']-2}:0], stimulus}};
    observed <= resp;
    response <= ^observed;
  end
  r86_system dut(
    {connections}
  );
endmodule
"""


def gowin(out, sources, datadir, nextpnr, seed=None):
    library, mapper, repairs = prepare_library(datadir, out)

    def synth(top, name, files, options):
        flow = f"synth_gowin -nowidelut -family gw5a -top {top}{options}"
        inputs = " ".join(json.dumps(str(path)) for path in files)
        script = f"""read_verilog {inputs}
read_verilog -specify -lib "{datadir}/gowin/cells_sim.v"
read_verilog -specify -lib "{library}"
hierarchy -check -top {top}
{flow} -run flatten:map_ram
memory_libmap -lib +/gowin/lutrams.txt -lib +/gowin/brams.txt
techmap -map +/gowin/lutrams_map.v -map "{mapper}"
{flow} -run map_ffram: -json {name}.json
check -assert
stat
"""
        (out / f"{name}.ys").write_text(script)
        with (out / f"{name}.log").open("w") as log:
            subprocess.run(["yosys", "-Q", "-T", f"{name}.ys"], cwd=out, check=True,
                           stdout=log, stderr=subprocess.STDOUT)

    synth("r86_system", "mapped", sources, " -noiopads")
    module = json.loads((out / "mapped.json").read_text())["modules"]["r86_system"]
    cells = Counter(c["type"] for c in module["cells"].values())
    area = dict(logic_luts=sum(cells[f"LUT{k}"] for k in range(1, 5)), alu=cells["ALU"],
                ff=sum(n for cell, n in cells.items() if cell.startswith("DFF")),
                bsram=sum(cells[k] for k in ("DPB", "DPX9B", "SDPB", "SDPX9B", "SPB", "SPX9B")),
                lutram=cells["RAM16SDP4"])
    print("GW5A mapping", area, flush=True)
    (out / "area.json").write_text(json.dumps(dict(**area, cells=cells, library=repairs), indent=2) + "\n")
    if not nextpnr:
        return
    if seed is None:
        seed = 86
    (out / "probe.v").write_text(probe(module["ports"]))
    synth("r86_probe", "probe", ["probe.v", *sources], "")
    (out / "board.cst").write_text('IO_LOC "clock" V22;\nIO_LOC "stimulus" E21;\nIO_LOC "response" W19;\n')
    with (out / "route.log").open("w") as log:
        subprocess.run([nextpnr, "--device", "GW5AST-LV138PG484AC1/I0", "--vopt", "family=GW5AST-138C",
                        "--vopt", "cst=board.cst", "--json", "probe.json", "--router", "router2", "--freq", "60",
                        "--timing-allow-fail", "--seed", str(seed), "--report", "route.json"], cwd=out,
                       stdout=log, stderr=subprocess.STDOUT, check=True)
    check_route(json.loads((out / "route.json").read_text()), seed)


def check_route(routed, seed):
    usage = routed["utilization"]
    logic = usage["LUT4"]
    ram = usage["BSRAM"]
    print(f"Registered probe seed {seed}, {logic['used']:,}/{logic['available']:,} device LUT4 sites, "
          f"{ram['used']}/{ram['available']} device BSRAMs", routed["fmax"])
    if not routed["fmax"] or any(t["achieved"] < t["constraint"] for t in routed["fmax"].values()):
        raise ValueError("timing probe missed the clock constraint")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    output = parser.add_mutually_exclusive_group(required=True)
    output.add_argument("--out", type=Path, help="generate and build r86_system here")
    output.add_argument("--system", type=Path, help="use a previously built Vr86_system")
    output.add_argument("--tang", type=Path, help="simulate a Tang Console or Nano 20K build with SDRAM")
    parser.add_argument("--gowin", action="store_true")
    parser.add_argument("--sets", type=int, nargs=2, metavar=("I_BITS", "D_BITS"),
                        help="log2 sets per cache at generation time (default 11 11, 256 KiB each)")
    parser.add_argument("--pnr", metavar="NEXTPNR", help="map and route the Tang Console 138K timing probe")
    parser.add_argument("--seed", type=int, help="nextpnr seed (default 86)")
    parser.add_argument("--yosys-data", type=Path, default=Path(shutil.which("yosys") or "/usr/bin/yosys")
                        .resolve().parent.parent / "share/yosys")
    parser.add_argument("--latency", type=int, help="request wait per synthetic RAM burst (default 24)")
    parser.add_argument("--beat", type=int, help="clocks per synthetic RAM word (default 1)")
    parser.add_argument("--video-box", type=int, nargs=4, metavar=("X", "Y", "WIDTH", "HEIGHT"),
                        help="time changed RGB565 pixels in a PC window (build with this option)")
    parser.add_argument("--cycles", type=int, default=100_000_000_000)
    parser.add_argument("images", type=Path, nargs="*")
    args = parser.parse_args()
    if args.video_box is not None:
        x, y, width, height = args.video_box
        if not (0 <= x < x + width <= 640 and 0 <= y < y + height <= 340):
            parser.error("--video-box must lie inside the 640x340 image")
    if args.seed is not None and (not args.pnr or args.seed < 0):
        parser.error("--seed requires --pnr and a nonnegative seed")
    if args.tang and (args.gowin or args.pnr or args.sets or args.video_box
                      or args.latency is not None or args.beat is not None):
        parser.error("--tang uses the board's cache configuration and SDRAM controller")
    latency = 24 if args.latency is None else args.latency
    beat = 1 if args.beat is None else args.beat
    if not 0 <= latency <= 0xffffffff or not 1 <= beat <= 0xffffffff or args.cycles <= 0:
        parser.error("require nonnegative latency, positive beat period and positive cycle limit")
    if args.tang:
        executable = build_tang(args.tang.resolve())
    elif args.system:
        if args.gowin or args.pnr or args.sets or not args.images:
            parser.error("--system needs image directories and cannot synthesize")
        executable = args.system.resolve()
    else:
        nextpnr = shutil.which(args.pnr) if args.pnr else None
        if args.pnr and not nextpnr:
            parser.error(f"missing router: {args.pnr}")
        out = args.out.resolve()
        out.mkdir(exist_ok=True, parents=True)
        i_bits, d_bits = args.sets or (I_BITS, D_BITS)
        if not all(3 <= bits <= 15 for bits in (i_bits, d_bits)):
            parser.error("cache set widths must be in 3..15")
        sources = generate(out / "sys", bits=i_bits, data_bits=d_bits)
        executable = build(out / "sys", sources, video=args.video_box is not None)
        if args.gowin or args.pnr:
            gowin(out, sources, args.yosys_data.resolve(), Path(nextpnr).resolve() if nextpnr else None, args.seed)
    for image in args.images:
        verify(executable, image, args.cycles, latency, beat=beat, video_box=args.video_box)


if __name__ == "__main__":
    main()
