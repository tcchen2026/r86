# r86

**A heavily optimized x86 emulator for ARM32 and ARM64 devices.**

r86 emulates a complete PC and boots DOS, Linux and even Windows. Our main focus
is iOS, macOS and Raspberry Pi-based devices such as the M5Stack Cardputer Zero.
The core interpreter needs no JIT, hypervisor or executable memory; optional
JITs add speed on ARM64 and ARMv6K.

## Try it now

Get `TinyCore-current.iso` from [tinycorelinux.net](http://tinycorelinux.net/downloads.html)
and the SDL2 development package (`libsdl2-dev`), then:

```sh
cargo run --release --features sdl2-frontend --bin r86-run -- \
  --sdl2 --iso TinyCore-current.iso \
  --bios firmware/seabios/bios.bin --vga-bios firmware/seabios/vgabios-stdvga.bin
```

### Nintendo 3DS

The 3DS runs the shared handheld VM library, new-VM wizard, settings, guest
display, sound, CD controls, and Wi-Fi import and remote console. Build with
`ports/3ds/build.sh` using Rust nightly with `rust-src`, devkitARM, libctru,
and 3dsxtools. The package includes the BIOS ROMs, the local FreeDOS kit in
`tmp/freedos/share/dos.zip` and the tools disc in `assets/`. The new-VM wizard
offers bundled FreeDOS, a local CD image or an existing disk image.

Copy `r86.3dsx` to `/3ds/r86/` and launch **r86** from Homebrew Launcher.
Use `ports/3ds/build.sh --cia` for the installable `r86.cia` or `--cxi` for a
standalone CXI. Both require Project_CTR's `makerom` on PATH or `MAKEROM`
set to its executable. The native title requests
178 MiB of application memory on New 3DS and the 96 MiB mode on original 3DS.
The default **Auto** CPU setting and the explicit **JIT** setting both accelerate
eligible Win16 and 32-bit protected-mode code. **Interpreter** selects software interpretation.

Build the Windows 2000 boot test with `ports/3ds/build.sh --cia --w2k-clock-test`.
Its `r86-w2k-clock.cia` installs in the 32 MiB test slot. It advances device
timers with guest instructions, uses a 32 MiB JIT arena and discards guest
disk writes at exit. The regular build uses realtime device timers.

VM definitions and managed disks live under `VMs/`, disk imports under
`vhd/`, and CD images under `iso/`, all inside that SD folder. On the first
library startup, an existing `micro95.img` becomes a 16 MiB Micro95 VM with a
frozen disk. New VM disks persist guest writes.

New VMs default to **64 MiB** when it fits. Guest RAM occupies one contiguous
allocation in the linear heap. Its limit is measured at runtime with room for
display and audio buffers. The bottom screen shows the guest RAM limit at startup.
During a VM session it shows the CPU engine, guest steps per second in thousands,
CS:EIP, disk traffic and the percentage of each two-second sample spent in disk I/O.
The 32 MiB application heap holds VGA, emulator state, A32 JIT metadata and
the 4 MiB executable code arena.
Closing a VM releases its guest RAM and JIT allocations. The picker offers
120 MiB on launches with sufficient linear memory. JIT requires Luma3DS and
can be selected per VM in Settings.

The top screen uses 800×240 2D mode on supported models. The original 2DS
uses 400×240. Both use a 400:240 display aspect ratio. In **keep aspect**,
a 640×480 desktop is centered in 640×240 wide-mode samples. The PICA200 GPU uses nearest-neighbor scaling, retains all 640 columns and
rotates the image for the top LCD.
In 80×25 text mode, the wide display uses native 8×8 VGA glyphs in cells
10 samples wide and 9 or 10 rows tall. Integer zoom uses the guest raster.

The top screen shows the library or guest. Use the D-pad to navigate, **A/B**
for Enter/Back, **X/Y** for Tab/Space and **START** for the VM menu. The Circle
Pad and touchscreen move the mouse. **R/L** click left/right, **ZL/ZR** send
Ctrl/Alt, and **SELECT** opens the guest keyboard. Guest sound uses NDSP when
the console's DSP firmware is available.

## Display refresh

VGA stamps each written VRAM page, including pages granted directly to the
CPU, with the current guest epoch. Palette changes invalidate the scanout.
After activity, the machine closes the epoch at the next 60 Hz VGA clock
boundary and retires writable mappings. An idle VGA schedules no frame event.

Each frontend owns its display clock, last layout and last-seen epoch. On a
refresh it reads pages stamped in or after that epoch. The last-seen epoch is
inclusive because the CPU can still write through a grant after a viewer has
sampled it. A layout change refreshes the full view. Text refreshes fully on
any change. Reading the display leaves the guest and its mappings untouched.
Missed presentation slots coalesce.

The 3DS uses every third top-screen vblank and the CardputerZero uses a 20 Hz
timer. Both compare the visible bytes of candidate pages with the previous frame
in 32×8-pixel blocks. The Zero decodes and scales changed rectangles for its
LCD. The 3DS decodes and uploads those rectangles, then the GPU scales the
whole view with nearest-neighbor sampling. The comparison buffer uses up to
1 MiB of the 3DS application heap. Apple apps target 60 Hz. Browser displays
target 20 Hz, including the remote console. An explicit debugger screenshot
captures the current guest image.

## Why it's fast

![ReactOS 0.4.15 LiveCD boot time: r86 vs QEMU on a Raspberry Pi 5](media/reactos-boot-time.svg)

- **No middle layer.** QEMU translates x86 into its own intermediate code (TCG)
  before reaching ARM, and its interpreter runs that code, not x86. r86 goes
  straight from x86 to ARM, and its JIT keeps EAX to EDI in ARM registers
  across blocks.
- **Made for small chips.** The interpreter core has a hard 256 KiB code
  budget, so it stays in the CPU caches of phones, watches and the Pi.
- **No busywork.** Most x86 instructions update six EFLAGS bits that nobody
  reads. r86 keeps the operands and computes a flag only when it is needed.
  Devices are checked between batches of thousands of instructions, not after
  every one.
- **One engine.** Whatever the JIT does not handle runs in the same
  interpreter, with identical registers and flags, so speed never costs
  compatibility.

## License

r86 is licensed under the [Apache License 2.0](LICENSE). Included and adapted
third-party material retains its own terms; see
[Third-party notices](THIRD_PARTY_NOTICES.md) for copyright notices and full
licence texts. The separate FreeDOS kit retains its packages' notices and
sources; [its manifest](assets/freedos.json) identifies their licences.

## Credits

**Included or adapted components.**

- [QEMU](https://www.qemu.org/): MIT-licensed UHCI, USB control and HID code
  adapted in [the USB controller and tablet](src/devices/usb/README.txt).
- [ymfm](https://github.com/aaronsgiles/ymfm): BSD-3-Clause OPL2 synthesis
  adapted in [the audio device](src/devices/audio/README.txt).
- [fatfs](https://github.com/rafalh/rust-fatfs): MIT FAT filesystem library,
  [vendored with local changes](vendor/fatfs/provenance.txt).
- [SeaBIOS](https://www.seabios.org/): LGPLv3 PC and VGA BIOS, with separately
  licensed components and build tools documented in the notices. Both the
  [source](vendor/seabios) and [firmware](firmware/seabios) are bundled.
- [VMDisp9x](https://github.com/JHRobotics/vmdisp9x): MIT Windows 95/98/Me
  display-driver package on [the public tools disc](r86-tools/README.md).
- Joseph Gil's fntcol16 collection: public-domain IBM VGA font data used by
  SeaBIOS and [the handheld frontend](src/frontend/handheld/vgafont.rs).
- [The tiny386 compatibility patch](patches/tiny386-reactos-compat.patch):
  BSD-3-Clause; distributed as a patch, not linked into r86.
- [VibeOffice](https://github.com/tcchen2026/VibeOffice): Apache-2.0 desktop
  helper adapted for [the CardputerZero launcher](ports/cardputerzero/packaging/helpers.sh).
- [FreeDOS](https://www.freedos.org/): the separate DOS kit contains the
  kernel, shell, utilities and games under the licences in its manifest.

**Design and compatibility references.** r86's design started from
[tiny386](https://github.com/hchunhui/tiny386) (BSD-3-Clause),
which remains its performance baseline. [v86](https://github.com/copy/v86)
(BSD-2-Clause) is used as a reference for operating-system compatibility.

**How x86 behavior was checked.** r86 follows Intel's published architecture
manuals. Where details are ambiguous or undocumented, such as fault ordering,
paging and device edge cases, [QEMU](https://www.qemu.org/),
[Bochs](https://bochs.sourceforge.io/) and [86Box](https://86box.net/) were
consulted as references: their source code was read to understand their
behavior, and Bochs and QEMU are run in testing, as installed programs, to
compare results. The QEMU adaptations listed above use those files' MIT
licence. Bochs and 86Box are behavior references, not included emulator code.

**How the code is reviewed.** r86 is written with the help of AI coding
assistants. Such tools are trained on large amounts of public code, which may
include other emulators, and can occasionally produce code that resembles their
training material. To reduce that risk, r86's code is reviewed against the
open-source projects it could most plausibly resemble. Code that matches or
closely resembles work under terms r86 does not accept is removed and rewritten
independently. If you believe something in r86 comes from your work without
credit, please open an issue: we take such reports seriously and review each
one.
