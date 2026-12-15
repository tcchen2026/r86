# r86 on Nintendo 3DS

**Send your AI assistant the guide link for your device and ask it to build r86 for you.**

## Build

From the repository root, prepare the [build inputs](assets/README.md#build-inputs), including the FreeDOS kit.
Try building any missing BIOS images or the r86 tools ISO from source.
If the required tools are unavailable, use the latest prebuilt versions
from GitHub Releases, including prereleases.

Install devkitPro's devkitARM, libctru, `smdhtool` and `3dsxtool`. Set
`DEVKITPRO` if the SDK is outside `/opt/devkitpro`.

```sh
rustup toolchain install nightly --profile minimal --component rust-src
export CARGO_TARGET_DIR=tmp/target-intern
ports/3ds/build.sh
```

The output is `tmp/target-intern/armv6k-nintendo-3ds/release/r86.3dsx`.
For an installable CIA or standalone CXI, pass `--cia` or `--cxi` to the
[build script](ports/3ds/build.sh). Both need Project_CTR's `makerom` on
`PATH` or its path in `MAKEROM`.

## Install and run

Copy `r86.3dsx` to `/3ds/r86/` on the SD card. Open **r86** in Homebrew
Launcher. Create a FreeDOS VM or put a CD image in `iso/` or an existing
disk in `vhd/` under that folder. Managed VMs live in `VMs/`. Guest writes
persist. On first launch, an existing `micro95.img` becomes a 16 MiB Micro95 VM.

| Controls | Action |
| --- | --- |
| D-pad, A / B | Navigate, Enter / Back |
| X / Y, ZL / ZR | Tab / Space, Ctrl / Alt |
| Circle Pad or touchscreen, R / L | Move the mouse, left / right click |
| START / SELECT | VM menu / guest keyboard |

Sound uses NDSP when the console's DSP firmware is available. **Auto** and
**JIT** accelerate eligible Win16 and 32-bit protected-mode code on Luma3DS.
Select **Interpreter** in VM settings for software interpretation.

## Memory and display

The lower screen shows the guest RAM limit at startup, then the CPU engine,
JIT cache, throughput, CS:EIP and disk activity. New VMs default to 64 MiB
when it fits. Guest RAM needs one contiguous allocation alongside video and audio.

The native title requests 178 MiB on New 3DS and 96 MiB on original 3DS.
The extended grant provides 136 MiB of linear memory and a 16 MiB JIT cache
with up to 57,344 block records. Other launches use 4 MiB and up to 16,384
records. Guest instruction copies take another eighth of the code capacity.
Closing a VM releases its RAM and JIT allocations.

The top screen uses 800×240 samples on supported models and 400×240 on the
original 2DS. **Keep aspect** preserves all 640 columns of a 640×480 desktop
in wide mode by averaging pairs of rows. Other reductions use area weights.
Enlargement uses nearest pixel centers. Wide 80×25 text uses native 8×8 VGA
glyphs. New 3DS can render on core 2 when available. Other launches render
on the emulation thread.
