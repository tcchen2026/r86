#!/usr/bin/env python3
"""Build and check a volatile Tang Console GW5AST-138C image without USB access."""
import argparse
import hashlib
import os
from pathlib import Path
import re
import shutil
import subprocess
import xml.etree.ElementTree as ET

HERE = Path(__file__).resolve().parent
RTL = HERE.parents[1] / "rtl"
DEFAULT_MHZ = 60


def generate(out, mhz):
    with (out / "generate.log").open("w") as log:
        subprocess.run(["sbt", "-batch", "-Dsbt.offline=true", "set offline := true",
                        f'set target := file("{out / "sbt"}")',
                        f'runMain r86chip.GenerateSystem 2 11 11 "{out}"'],
                       env=dict(os.environ, COURSIER_MODE="offline"), cwd=RTL,
                       check=True, stdout=log, stderr=subprocess.STDOUT)
    for name in ("memory.v", "monitor.vh", "disk.v", "sdram.v", "link.v", "uart.v", "console.cst"):
        shutil.copyfile(HERE / name, out / name)
    shutil.copyfile(RTL / "r86_ram.v", out / "r86_ram.v")
    # Keep the oscillator at 50 MHz. Change the PLL output, timing
    # constraints, SDRAM refresh interval and UART divisor together.
    for name, fields in (("top.v", ("localparam MHZ = ",)),
                         ("console.sdc", ("-multiply_by ",)),
                         ("build.tcl", ("CONFIG.CLKOUT0_FREQ ", "-global_freq "))):
        text = (HERE / name).read_text()
        for field in fields:
            if text.count(field + str(DEFAULT_MHZ)) != 1:
                raise ValueError(f"unexpected clock setting in {name}: {field}")
            text = text.replace(field + str(DEFAULT_MHZ), field + str(mhz))
        (out / name).write_text(text)


def require(report, field):
    match = re.search(field, report, re.M)
    if not match:
        raise ValueError(f"build check failed for {field}")
    return match


def verify(out):
    impl = out / "project/impl"
    pnr = impl / "pnr"
    timing = (pnr / "console.tr").read_text()
    report = (pnr / "console.rpt.txt").read_text()
    mhz = int(require((out / "top.v").read_text(), r"localparam MHZ = (\d+);")[1])
    # Check the IP separately. Declaring a generated clock in SDC does
    # not prove that the PLL has been configured to produce that clock.
    pll = (out / "project/TangClock/TangClock_mod.v").read_text()
    require(pll, r'PLL_inst\.FCLKIN = "50";')
    for name in ("IDIV", "FBDIV"):
        require(pll, rf"PLL_inst\.{name}_SEL = 1;")
    for name in ("MDIV", "ODIV0"):
        require(pll, rf"PLL_inst\.{name}_FRAC_SEL = 0;")
    mult, div = (int(require(pll, rf"PLL_inst\.{n}_SEL = (\d+);")[1])
                 for n in ("MDIV", "ODIV0"))
    if 50 * mult != mhz * div or not div:
        raise ValueError("PLL output differs from the board clock")
    require(timing, r"^<Part Number>: GW5AST-LV138PG484AC1/I0$")
    require(timing, r"^<Device Version>: C$")
    require(timing, r"\sclk_in\s+Base\s+20\.000\s+50\.000MHz")
    require(timing, rf"\score_clk\s+Generated\s+[0-9.]+\s+{mhz}\.000MHz.*PLL_inst/CLKOUT0")
    require(timing, r"\s-0\.950\s+tUnc\s")
    require(report, r"^\s*clk\s+\| PRIMARY")
    require(report, r"^\s*--ODDR\s+\|\s+1\s*$")
    fmax = require(timing, rf"\score_clk\s+{mhz}\.000\(MHz\)\s+([0-9.]+)\(MHz\)")[1]
    for check in ("Setup", "Hold"):
        require(timing, rf"^<Numbers of {check} Violated Endpoints>:0$")
    require((pnr / "device.cfg").read_text(), "set JTAG regular_io = false")
    pins = re.findall(r'IO_LOC "([^"]+)" (\w+);', (out / "console.cst").read_text())
    if len(pins) != 41:
        raise ValueError("incomplete console pin assignments")
    for name, pin in pins:
        require(report, rf"^\s*{re.escape(name)}\s+\|\s+[\w-]+\s+\|\s*{pin}/")
    root = ET.parse(impl / "gwsynthesis/console_syn_rsc.xml")
    cache = root.find(".//SubModule[@name='cache']")
    if cache is None or "T_Ssram" in cache.attrib or not cache.get("T_Bsram"):
        raise ValueError("expected a block-RAM-only cache")
    logic, bsram = (require(report, rf"^\s*{r}\s+\|\s+(\d+/\d+)")[1] for r in ("Logic", "BSRAM"))
    print(f"{mhz} MHz, Fmax {fmax} MHz, logic {logic}, BSRAM {bsram}, 41 pins checked")
    image = pnr / "console.fs"
    digest = hashlib.sha256(image.read_bytes()).hexdigest()
    (out / "console.sha256").write_text(f"{digest}  {image.relative_to(out)}\n")
    print(f"{image} {digest}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("out", type=Path, help="new build directory")
    parser.add_argument("--mhz", type=int, choices=(30, 50, 60), default=DEFAULT_MHZ,
                        help="core and SDRAM clock in MHz (30 for software debugging)")
    parser.add_argument("--project-only", action="store_true",
                        help="emit a standalone Verilog project for gw_sh and stop")
    args = parser.parse_args()
    out = args.out.resolve()
    out.mkdir(parents=True)
    generate(out, args.mhz)
    if args.project_only:
        print(out / "build.tcl")
        return
    with (out / "eda.log").open("w") as log:
        subprocess.run(["gw_sh", "build.tcl"], cwd=out, check=True,
                       stdout=log, stderr=subprocess.STDOUT)
    verify(out)


if __name__ == "__main__":
    main()
