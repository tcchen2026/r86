#!/usr/bin/env python3
"""Generate, route and verify a Nano 20K project. No USB access."""
import argparse
import hashlib
import os
from pathlib import Path
import re
import shutil
import subprocess
import xml.etree.ElementTree as ET

HERE = Path(__file__).resolve().parent
SHARED = HERE.parent / "tang138"
RTL = HERE.parents[1] / "rtl"


def generate(out):
    with (out / "generate.log").open("w") as log:
        subprocess.run(["sbt", "-batch", "-Dsbt.offline=true", "set offline := true",
                        f'set target := file("{out / "sbt"}")',
                        f'runMain r86chip.GenerateSystem 1 9 8 "{out}" 3 2 9'],
                       env=dict(os.environ, COURSIER_MODE="offline"), cwd=RTL,
                       check=True, stdout=log, stderr=subprocess.STDOUT)
    for name in ("top.v", "video.v", "tmds.v", "serializer.v", "sdram.v", "nano.cst", "nano.sdc", "build.tcl"):
        shutil.copyfile(HERE / name, out / name)
    for name in ("monitor.vh", "memory.v", "disk.v", "link.v", "uart.v"):
        shutil.copyfile(SHARED / name, out / name)
    (out / "r86_ram.v").write_text("`ifndef VERILATOR\n`define R86_GOWIN_ROWS\n`endif\n" + (RTL / "r86_ram.v").read_text())


def require(report, field):
    match = re.search(field, report, re.M)
    if not match:
        raise ValueError(f"build check failed for {field}")
    return match


def verify(out):
    impl = out / "project/impl"
    pnr = impl / "pnr"
    timing = (pnr / "nano.tr").read_text()
    report = (pnr / "nano.rpt.txt").read_text()
    top = (out / "top.v").read_text()
    mhz = int(require(top, r"localparam MHZ = (\d+);")[1])
    # Check the actual PLL ratio independently of the SDC constraint.
    require(top, r'\.FCLKIN\("27"\)')
    div, mul = (1 + int(require(top, rf"\.{key}_SEL\((\d+)\)")[1])
                for key in ("IDIV", "FBDIV"))
    if 27 * mul != mhz * div:
        raise ValueError("PLL output differs from the board clock")
    require(timing, r"^<Part Number>: GW2AR-LV18QN88C8/I7$")
    require(timing, r"^<Device Version>: C$")
    require(timing, r"\sclk_in\s+Base\s+37\.037\s+27\.000MHz")
    require(timing, rf"\score_clk\s+Generated\s+[0-9.]+\s+{mhz}\.000MHz.*clock_gen/CLKOUT\s")
    # The worst paths need not include both domains. Check each applied
    # constraint in Gowin's active list instead of sampling one path.
    for domain, margin in (("core_clk", "1.700"), ("pixel_clk", "0.950")):
        constraint = f"set_clock_uncertainty {margin} -setup -from [get_clocks {{{domain}}}]"
        require(timing, r"TC_CLOCK_UNCERTAINTY\s+Actived\s+" + re.escape(constraint))
    require(report, r"^\s*clk\s+\| PRIMARY")
    require(report, r"^\s*rPLL\s+\|\s+2/2\s+")
    require(report, r"^\s*--ODDR\s+\|\s+1\s*$")
    require(top, r'\.FCLKIN\("27"\),\s*\.IDIV_SEL\(0\),\s*\.FBDIV_SEL\(11\),\s*\.ODIV_SEL\(2\)')
    require(top, r'\.DIV_MODE\("5"\)')
    require(timing, r"\sserial_clk\s+Generated\s+[0-9.]+\s+324\.000MHz.*video_pll/CLKOUT\s")
    require(timing, r"\spixel_clk\s+Generated\s+[0-9.]+\s+64\.800MHz.*divider/CLKOUT\s")
    require(report, r"^\s*pixel\s+\| PRIMARY")
    require(report, r"^\s*video_source\s+\| HCLK\s+\|\s+BANK4_BANK5")
    require(report, r"^\s*DHCEN\s+\|\s+1/")
    require(report, r"^\s*CLKDIV\s+\|\s+1/")
    require(report, r"^\s*--OSER10\s+\|\s+4\s*$")
    for lane, pin in enumerate((35, 37, 39, 33)):
        require(report, rf"^tmds_p\[{lane}\]\s+\| tmds_n\[{lane}\]\s+\|\s+{pin},{pin+1}/\d+\s+\| Y.*LVDS25")
    video_max = require(timing, r"\spixel_clk\s+64\.800\(MHz\)\s+([0-9.]+)\(MHz\)")[1]
    fmax = require(timing, rf"\score_clk\s+{mhz}\.000\(MHz\)\s+([0-9.]+)\(MHz\)")[1]
    for check in ("Setup", "Hold"):
        require(timing, rf"^<Numbers of {check} Violated Endpoints>:0$")
    require((pnr / "device.cfg").read_text(), "^set JTAG regular_io = false$")
    for name, pin in (("clk_in", 4), ("uart_rx", 70), ("uart_tx", 69)):
        require(report, rf"^{name}\s+\|\s+[-\w]+\s+\|\s*{pin}/\d+\s+\|\s+Y")
    # The 55 internal connections must all occupy dedicated SiP pads.
    pads = re.findall(r"^((?:IO|O)_sdram_\S+)\s+\|\s+[-\w]+\s+\|\s+(p\d+)/", report, re.M)
    if len(pads) != 55 or len({p for _, p in pads}) != 55:
        raise ValueError("incomplete SDRAM placement")
    root = ET.parse(impl / "gwsynthesis/nano_syn_rsc.xml")
    cache = root.find(".//SubModule[@name='cache']")
    if cache is None or "T_Ssram" in cache.attrib or not cache.get("T_Bsram"):
        raise ValueError("expected a block-RAM-only cache")
    logic, bsram = (require(report, rf"^\s*{r}\s+\|\s+(\d+/\d+)")[1] for r in ("Logic", "BSRAM"))
    print(f"{mhz} MHz, Fmax {fmax} MHz, logic {logic}, BSRAM {bsram}, 3 pins and 55 SiP pads checked")
    print(f"TMDS 324 MHz, 4 LVDS pairs, pixel 64.8 MHz, Fmax {video_max} MHz")
    image = pnr / "nano.fs"
    digest = hashlib.sha256(image.read_bytes()).hexdigest()
    (out / "nano.sha256").write_text(f"{digest}  {image.relative_to(out)}\n")
    print(f"{image} {digest}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("out", type=Path, help="new build directory")
    parser.add_argument("--project-only", action="store_true")
    args = parser.parse_args()
    out = args.out.resolve()
    out.mkdir(parents=True)
    generate(out)
    if not args.project_only:
        with (out / "eda.log").open("w") as log:
            subprocess.run(["gw_sh", "build.tcl"], cwd=out, check=True,
                           stdout=log, stderr=subprocess.STDOUT)
        verify(out)


if __name__ == "__main__":
    main()
