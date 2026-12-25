#!/usr/bin/env python3
"""Run r86 on an ESP32-S31 or an ESP32-P4 v3 from RAM; flash is never written.

  bash esp32/build.sh esp32s31 <directory>
  python esp32/board.py <directory> --disk <disk.img> \\
      [--run "jit 250000000 8"] [--keys w95a.keys]

Run it with ESP-IDF's Python, which has esptool. Everything goes through the
serial port: the loader, r86, and the disk's sectors, which are only read. The
log and frame.png are written to <directory>. Compare the log's RAM hashes with
an esp32/machine.sh run of the same steps and guest RAM.
"""
import argparse
import re
import struct
import time
import zlib
from pathlib import Path

from esptool.cmds import detect_chip, load_ram

BAUD = 921_600
CHUNK = 8192  # To the board.
SEND = 1024  # From the board.


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--port", default="/dev/ttyUSB0")
    parser.add_argument("directory", type=Path, help="output of esp32/build.sh")
    parser.add_argument("--disk", type=Path, required=True)
    parser.add_argument("--run", default="jit 250000000 8")
    parser.add_argument("--keys", type=Path)
    parser.add_argument("--timeout", type=float, default=600)
    args = parser.parse_args()
    disk = args.disk.open("rb")
    sectors = args.disk.stat().st_size // 512

    chip = detect_chip(port=args.port, baud=115200, connect_attempts=5)
    revision = chip.get_chip_revision()
    assert chip.CHIP_NAME == "ESP32-S31" or chip.CHIP_NAME == "ESP32-P4" and revision >= 301, \
        f"{chip.CHIP_NAME} v{revision // 100}.{revision % 100} is not supported"
    load_ram(chip, str(args.directory / "loader.bin"))
    port = chip._port
    port.baudrate = 115200
    port.timeout = 0.1

    def until(marker, seconds):
        data, end = b"", time.time() + seconds
        while marker not in data and time.time() < end:
            data += port.read(256)
            if b"[done]" in data:
                break
        print(data.decode("utf8", "replace"), end="", flush=True)
        assert marker in data, f"no {marker!r}"

    until(b"loader: ready\n", 20)
    time.sleep(0.05)
    port.baudrate = BAUD
    program, run = (args.directory / "r86.bin").read_bytes(), args.run.encode()
    keys = args.keys.read_bytes() if args.keys else b""
    body = program + run + keys
    header = struct.pack("<6I", 0x52383643, len(program), len(run), len(keys), sectors, zlib.crc32(body))
    port.timeout = 10
    for part in (header, program, run + keys):
        for at in range(0, len(part), CHUNK):
            port.write(part[at:at + CHUNK])
            answer = port.read(1)
            assert answer == b"k", (at, answer + port.read(200))
    port.timeout = 1
    log, files, end = b"", {}, time.time() + args.timeout
    while time.time() < end:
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
                    assert failures < 100, f"{match[1]}: {len(data)} of {size} bytes"
            port.timeout = 1
            files[match[1]] = files.get(match[1], b"") + data
            continue
        log += line
        print(line.decode("utf8", "replace"), end="", flush=True)
        if b"[done]" in line or b"CPU halted" in line:
            break
    (args.directory / "log").write_bytes(log)
    if b"frame.bin" in files:
        frame = files[b"frame.bin"]
        width, height = struct.unpack("<II", frame[:8])
        rows = [b"\0" + bytes(v for i in range(width) for v in frame[8 + (y * width + i) * 4:][:3])
                for y in range(height)]
        chunk = lambda kind, body: struct.pack(">I", len(body)) + kind + body + struct.pack(">I", zlib.crc32(kind + body))
        (args.directory / "frame.png").write_bytes(
            b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">2I5B", width, height, 8, 2, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(b"".join(rows))) + chunk(b"IEND", b""))


main()
