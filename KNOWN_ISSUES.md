# Known issues

All known defects and costs at this commit, by priority. The goal is speed
for DOS games and Windows guests. One entry each: effect, trigger, code.
Delete an entry in the commit that fixes it. `[?]` = reported by an audit
or review and not yet re-checked against this commit.

Tags: perf, cpu, device, host (frontends, console, host services), tool, build.

## P1: large speed cost, or ordinary guests hit it

- device: a Windows 98 installed under the old SeaBIOS (PnP BIOS stub,
  Code 24) has no PCI bus, so VMDisp9x and the PCI NE2000 are not found;
  the current BIOS does not repair it. Add New Hardware's automatic
  search finds the PCI bus; then remove the stale non-PCI "Standard
  Display Adapter (VGA)" and restart.
- perf: self-modifying code under the A64 JIT recompiles on every change;
  Doom costs 28% more cycles with the JIT than with the interpreter.
- perf: MMX in JIT code calls a shared helper per instruction (38% of
  Windows 2000 Start-menu fade cycles); no native lowering.
- perf: on Windows window switches the interpreter runs 0.34% of guest
  instructions for 11.5% of cycles (INT/IRET, short budgets, page-split
  instructions); JIT dispatch takes another 21%.
- perf: Windows 98 window switches on the Pi 5 take about 124 ms to
  Explorer and 54 ms to Notepad (A64 JIT, 2026-11-19). In DIBENG's text
  expansion loop the JIT lowers 17 of 22 instructions; its five loads
  through ES with a 67h prefix (16-bit addressing in 32-bit code) still
  run in the interpreter. VMDisp9x's QEMUMINI.VXD erases and redraws the
  software pointer around every drawing operation: FBHDA_access_rect
  (vxd_vbe.c) discards the drawing bounds. Per switch, 428 of 435
  repaints to Explorer and 97–104 of 104–111 to Notepad did not touch
  the pointer; skipping them would save about 34–39 ms and 6–8 ms
  (cost per repaint from a profile before these JIT changes). That
  profile also put 34 ms of the Explorer switch in JIT lookup, dispatch
  and admission.
- cpu: x87 registers are `f64` (`FpuState`, src/x86/cpu.rs). Integers
  loaded by FILD m64 or an integral 80-bit load stay exact only through
  moves, saves and integer or 80-bit stores; arithmetic, FCHS/FABS,
  compares and FBLD/FBSTP round them to 53 bits. Precision control and
  arithmetic rounding control are ignored, the tag word and deferred
  exceptions are not modelled, transcendental functions are
  approximated. [?]
- cpu: TF single-step traps and DR0-DR3 breakpoints are not delivered. [?]

## P2: specific guests or drivers; smaller or unmeasured cost; bad input

- **perf** The SDL2, Apple, browser and remote graphics frontends convert one
  full-width band between the first and last dirty rows. In a 640×340 Windows
  2000 Minesweeper restore, 8,334 pixels changed across rows 123–311. The
  smallest such band contains 120,960 pixels.
  Changing two opposite corners in a probe converted all 217,600 pixels.
  [Frontend scanout](src/frontend/scanout.rs)
- **perf** In 32-bit VBE mode, writing a VGA palette entry or rewriting the
  current pixel mask marks the entire frame dirty. Each operation triggered
  a 640×340 conversion with zero changed output pixels in the probe.
  [VGA register writes](src/devices/vga.rs)
- **host** The remote console sends a complete RGBA frame for each changed
  generation. One changed pixel at 640×340 produced an 870,432-byte binary
  message, including the 32-byte header. [WebSocket frontend](src/frontend/ws_frontend.rs)
- **perf** With playback enabled, the mixer generates every overdue stereo
  frame and drops the oldest when its queue fills. After a one-second pause
  with a silent guest, it retained 16,384 frames and discarded 31,636.
  [Audio mixer](src/devices/audio.rs)
- perf: shipped builds store the instruction address on every instruction
  (`host` enables `bus-instruction-context`); cost not measured.
- perf: every port write outside USB, sound and the NIC raises attention,
  making the next batch one instruction long.
- perf: the interpreter ends its batch after every far CALL/JMP, IRET,
  IN/OUT and INS/OUTS (STI and SS loads only when an IRQ is pending, a
  device is due or the batch ends). Per 1M instructions: 24K returns in a
  real-mode DOS game (far CALL/JMP 12K, IRET 6K), 32K in Floppy Bird (port
  I/O 22K, IRET 5K); at about 27 ns each, about 3% of RPi 5 interpreter
  CPU (`run_batch_inner`).
- cpu: an instruction longer than 15 bytes with fewer than 15 prefixes
  executes instead of raising #GP(0).
- cpu: INT3 and INTO in virtual-8086 mode with IOPL < 3 raise #GP. [?]
- cpu: byte and word read-modify-write instructions report a read page
  fault where a write fault is due; zero-count shifts skip the write
  check. [?]
- cpu: execute page faults set the I/D error-code bit although the model
  has neither NX nor SMEP. [?]
- device: VGA text assumes 80 columns and 400 lines; blink, cursor shape,
  9th dot and font select are not rendered; 16-colour modes ignore row
  repeat (200-line EGA modes); CGA modes 4-6 have no renderer; no pel
  panning or line compare; retrace is fixed at 60 Hz. [?]
- device: IDE drive selection clears the other drive's pending
  interrupt; ATAPI lacks READ SUB-CHANNEL and reports medium type 0 with
  an empty drive. [?]
- device: the ACPI tables declare an MPU-401 at 330h that does not exist.
- host: the console checks a browser's Origin only against the Host
  header; a DNS-rebinding page can still connect (`WebSocket::accept`,
  src/frontend/ws.rs).
- host: `files-get` reads a whole guest file into memory; an interrupted
  `files-put` overwrite loses the original; a disc built from uploaded
  files is staged in RAM with no entry limit. [?]
- host: a host socket error in the user-mode network, an audio queue
  error, or a settings write error ends the running session. [?]
- host: the console accept loop stops at the first accept error; dead
  clients keep their slot and their held keys; JSON keys are found by
  substring search. [?]
- host: a VHD that fails to grow (disk full) fails every later read; the
  handheld does not re-check a VM's RAM size against the device. [?]
- host: the Mac app is built with abort-on-panic, so one VM's panic ends
  the app. [?]
- build: no CI builds or tests the emulator (only the Mac app); the
  no-JIT translation-cache layout used by the Apple build is not in the
  default test run.
- build: the FreeDOS kit ships SHSUCDX 3.09, whose files say only
  "Freeware", and UDVD2, which has sources but no explicit redistribution
  grant (`assets/freedos.json`). Windows packages' MinGW-w64 runtime
  notices are not inventoried.

## P3: rare paths, model honesty, structure

- cpu: CR4 reserved bits are masked silently; RDPMC returns 0; P6 MSRs
  are storage only; LES/BOUND second fields ignore 16-bit address wrap;
  split loads read the first page before the second page can fault. [?]
- host: unclaimed-access diagnostics grow without bound; a triple fault
  stores a formatted dump of the whole CPU. [?]
- tool: r86-tool formats into a 256-byte buffer and sets display modes
  without CDS_TEST. [?]
- structure: the `Bus` trait has 70 methods; devices live in four places
  and port dispatch in six functions; the translation cache has two
  layouts selected by the `jit` feature.

## Deferred: no known guest depends on them

- device: a page-table accessed/dirty store into device memory or ROM is
  refused by `HostBus::check_write_range` and stops the machine.
- device: reading the IDE data port during a write transfer drops the
  write (`IdeChannel::read_data_u8`, `finish_data_if_drained`).
- cpu: FXSAVE/FXRSTOR and aligned SSE memory operands test alignment on
  the segment offset, not the linear address (`aligned_fxsave_memory`).

## Limits by design

CPUID remains Pentium II. SSE/SSE2 executes in the interpreter without being
advertised: arithmetic rounds to nearest, conversions honor MXCSR.RC, and
SIMD floating-point exceptions return masked results regardless of masks.
PE is not raised, and tininess at the smallest-normal rounding boundary is
not modeled. Sound is SB16 with OPL2: no OPL3, MPU-401, recording or ADPCM.
Networking is IPv4 TCP, ARP, DHCP and DNS A only. USB is UHCI with one
HID tablet. Real-mode and V86 code always runs in the interpreter. The A64
JIT compiles 32-bit protected-mode code segments of any size and 16-bit
protected-mode code with a 16-bit stack. The other JITs compile only 32-bit
code segments. Far transfers, string instructions, LES/LDS and SS loads in
16-bit code still run in the interpreter.

## Unexplained

- VSHARE.386 without DOS SHARE loops in FreeDOS on a cyclic buffer chain.

## Not measured

Sound (OPL2, SB16) CPU share in games; any workload on the CardputerZero
or an Apple device; Windows 98 and XP guests.
