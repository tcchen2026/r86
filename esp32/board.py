#!/usr/bin/env python3
"""Load r86 into RAM on an ESP32-S31 or ESP32-P4 v3.1+, or pack a NestStation boot request.

  bash esp32/build.sh esp32s31 <directory>
  python esp32/board.py <directory> --disk <disk.img> \\
      [--run "jit 250000000 8"] [--keys w95a.keys]

  bash esp32/build.sh neststation <directory>
  python esp32/board.py <directory> --port <port> --sd r86/disk.img --live

Run with ESP-IDF's Python. Serial runs keep the host (--disk) or SD (--sd)
image read-only. Guest writes live in RAM until board reset. Fixed runs
write log and frame.png to <directory>.
Compare RAM hashes with esp32/machine.sh at the same step count and RAM.

NestStation live mode starts the JIT with 20 MiB and releases the port.
Use --sd without a path to select the first .img in the SD root or r86/.
With --sd --live --pack, save a pathless request without opening a port.
The standalone flash app opens the selected SD image read/write.
Center the stick at startup. Move it to point and press it to left-click.
SW1..6 send Esc, Tab, Ctrl+Esc, left click, right click and Enter.
"""
import argparse
import math
import re
import struct
import time
import zlib
from pathlib import Path

BAUD = 921_600
CHUNK = 8192  # To the board.
SEND = 1024  # From the board.
NEST_MIB = 20
NEST_MAX_MIB = 24
P4_PROGRAM_BYTES = 1152 << 10  # app.c, including code copied into SRAM


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--port", default="/dev/ttyUSB0")
    parser.add_argument("directory", type=Path, help="output of esp32/build.sh")
    source = parser.add_mutually_exclusive_group(required=True)
    source.add_argument("--disk", type=Path)
    source.add_argument("--sd", nargs="?", const="", metavar="PATH",
                        help="NestStation SD disk, default to the first .img in / then /r86/")
    source.add_argument("--probe", action="store_true", help="test NestStation LCD, controls and SD")
    parser.add_argument("--check-sd", action="store_true", help="with --sd, print CRC-32 without booting")
    parser.add_argument("--test-sd-write", action="store_true",
                        help="with --probe, create, verify and delete R86TEST.TMP on the card")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--run", help="engine, steps and MiB, e.g. 'jit 650000000 24'")
    mode.add_argument("--live", action="store_true", help="boot from SD with LCD and controls, then disconnect")
    parser.add_argument("--keys", type=Path)
    parser.add_argument("--pack", type=Path, help="save the standalone --sd --live payload without a disk path")
    parser.add_argument("--timeout", type=float, default=600)
    args = parser.parse_args()
    sd = args.sd is not None
    if not math.isfinite(args.timeout) or args.timeout <= 0:
        parser.error("--timeout must be a positive number")
    if args.test_sd_write and not args.probe:
        parser.error("--test-sd-write requires --probe")
    if args.check_sd and not sd:
        parser.error("--check-sd requires --sd")
    if (args.probe or args.check_sd) and (args.run or args.live or args.keys):
        parser.error("diagnostics cannot be combined with a guest run")
    if args.live and (not sd or args.keys):
        parser.error("--live requires --sd and uses physical controls instead of --keys")
    if args.pack and (not args.live or args.sd):
        parser.error("--pack requires --sd --live without a disk path")
    path = (args.sd or "").encode()
    if path and (len(path) > 511 or not path.lower().endswith((b".img", b".raw"))):
        parser.error("the optional --sd path must end in .img or .raw and fit in 511 UTF-8 bytes")
    if args.run is not None:
        request = re.fullmatch(r"(?:jit|interp) ([1-9][0-9]{0,19})(?: ([1-9][0-9]{0,9}))?", args.run)
        if not request or int(request[1]) >= 2**64 or int(request[2] or 1) >= 2**32:
            parser.error("--run requires 'jit|interp steps [MiB]' with positive integers")
        if sd and request[2] and int(request[2]) > NEST_MAX_MIB:
            parser.error(f"NestStation supports at most {NEST_MAX_MIB} MiB")
    # Read and validate the request before resetting the board.
    disk = args.disk.open("rb") if args.disk else None
    program = run = keys = b""
    if args.probe:
        header = struct.pack("<6I", 0x52383650, args.test_sd_write, 0, 0, 0, 0)
    else:
        if not args.check_sd:
            default = f"jit 250000000 {NEST_MIB if sd else 8}"
            run = (f"jit live {NEST_MIB}" if args.live else args.run or default).encode()
            program = (args.directory / "r86.bin").read_bytes()
            if not program:
                parser.error("empty r86.bin")
            keys = args.keys.read_bytes() if args.keys else b""
            if len(run) + len(keys) > 32768:
                parser.error("run and key script exceed 32 KiB")
        if sd:
            # The P4 ROM expands the firmware into its final PSRAM range.
            if program:
                if len(program) > P4_PROGRAM_BYTES:
                    parser.error("r86.bin exceeds the P4 firmware region")
                program = zlib.compress(program)
            magic, size = 0x5238365A, len(path)
        else:
            size, remainder = divmod(args.disk.stat().st_size, 512)
            if not 0 < size < 2**32 or remainder:
                parser.error("the raw disk must contain 1 to 2^32-1 whole sectors")
            magic = 0x52383643
        body = program + run + keys + path
        header = struct.pack("<6I", magic, len(program), len(run), len(keys), size, zlib.crc32(body))

    if args.pack:
        args.pack.write_bytes(header + body)
        return

    from esptool.bin_image import LoadFirmwareImage
    from esptool.cmds import detect_chip, load_ram
    from esptool.targets import ROM_LIST

    # Check the IDF image before opening a port. load_ram only warns on
    # a mismatched chip ID and skips the flash bootloader's revision check.
    loader = args.directory / "loader.bin"
    if not loader.is_file():
        parser.error(f"missing RAM loader in {args.directory}")
    data = loader.read_bytes()
    if len(data) < 24 or data[0] != 0xe9:
        parser.error(f"invalid ESP image in {loader}")
    chip_id = int.from_bytes(data[12:14], "little")
    model = next((t.CHIP_NAME for t in ROM_LIST if t.IMAGE_CHIP_ID == chip_id), None)
    if model not in ("ESP32-S31", "ESP32-P4"):
        parser.error(f"unsupported RAM loader target in {loader}")
    if (sd or args.probe) and model != "ESP32-P4":
        parser.error("NestStation requires the ESP32-P4 loader")
    image = LoadFirmwareImage(model, data)
    if any(image.is_flash_addr(s.addr) for s in image.segments):
        parser.error("expected a RAM loader, got a flash application")
    if image.calculate_checksum() != image.checksum or not image.append_digest or image.stored_digest != image.calc_digest:
        parser.error(f"invalid checksum or digest in {loader}")

    chip = detect_chip(port=args.port, baud=115200, connect_attempts=5)
    if chip.CHIP_NAME != model:
        parser.error(f"{loader} targets {model}, connected to {chip.CHIP_NAME}")
    revision = chip.get_chip_revision()
    if not image.min_rev_full <= revision <= image.max_rev_full or (model == "ESP32-P4" and revision < 301):
        parser.error(f"{loader} does not support {model} v{revision // 100}.{revision % 100}")
    if sd or args.probe:
        chip.change_baud(BAUD)
    load_ram(chip, data)
    port = chip._port
    port.baudrate = 115200
    port.timeout = 0.1

    def until(marker, seconds):
        data, end = b"", time.monotonic() + seconds
        while marker not in data and time.monotonic() < end:
            data += port.read(256)
            if b"[done]" in data or b"CPU halted" in data:
                break
        print(data.decode("utf8", "replace"), end="", flush=True)
        if marker not in data:
            raise SystemExit("RAM loader did not become ready")

    until(b"loader: ready\n", 20)
    time.sleep(0.05)
    port.baudrate = BAUD
    port.timeout = 10
    for part in (header, program, run + keys + path):
        for at in range(0, len(part), CHUNK):
            port.write(part[at:at + CHUNK])
            answer = port.read(1)
            if answer != b"k":
                raise SystemExit(f"loader rejected data at offset {at}: {answer + port.read(200)!r}")
    port.timeout = 1
    log, files, end = b"", {}, time.monotonic() + args.timeout
    while time.monotonic() < end:
        line = port.readline()
        if match := re.search(rb"\x01READ (\d+) (\d+)\n", line):
            disk.seek(int(match[1]) * 512)
            data = disk.read(int(match[2]))
            port.write(data + struct.pack("<I", zlib.crc32(data)))
            continue
        if match := re.search(rb"\x01FILE (\S+) (\d+)\n", line):
            size, data, failures = int(match[2]), b"", 0
            port.timeout = 0.2
            while len(data) < size:
                wanted = min(SEND, size - len(data))
                part = port.read(wanted + 8)
                good = len(part) == wanted + 8 and zlib.crc32(part[:-4]) == struct.unpack("<I", part[-4:])[0]
                at = struct.unpack("<I", part[:4])[0] if good else None
                if at == len(data):
                    data += part[4:-4]
                if good:  # Possibly a chunk whose answer was lost.
                    port.write(b"k")
                else:  # The board sends it again after a pause.
                    failures += 1
                    if failures >= 100:
                        raise SystemExit(f"{match[1]}: {len(data)} of {size} bytes")
            port.timeout = 1
            files[match[1]] = files.get(match[1], b"") + data
            continue
        log += line
        print(line.decode("utf8", "replace"), end="", flush=True)
        if args.live and b"r86 on RV32, jit, live" in line:
            port.close()
            (args.directory / "log").write_bytes(log)
            return
        if b"[done]" in line or b"CPU halted" in line:
            break
    (args.directory / "log").write_bytes(log)
    if b"loader: pass" not in log or b"[done]" not in log:
        raise SystemExit("board failed or timed out")
    if b"frame.bin" in files:
        frame = files[b"frame.bin"]
        width, height = struct.unpack("<II", frame[:8])
        if not width or not height or len(frame) != 8 + width * height * 4:
            raise SystemExit("invalid RGBA frame")
        rows = []
        for at in range(8, len(frame), width * 4):
            rgba = frame[at:at + width * 4]
            rgb = bytearray(width * 3)
            for channel in range(3):
                rgb[channel::3] = rgba[channel::4]
            rows.append(b"\0" + rgb)
        chunk = lambda kind, body: struct.pack(">I", len(body)) + kind + body + struct.pack(">I", zlib.crc32(kind + body))
        (args.directory / "frame.png").write_bytes(
            b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">2I5B", width, height, 8, 2, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(b"".join(rows))) + chunk(b"IEND", b""))


main()
