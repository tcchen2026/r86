#!/usr/bin/env python3
"""Tang Console and Nano 20K RAM monitor. UART only. Never programs flash or the MCU."""
import argparse
import binascii
import json
from pathlib import Path
import struct
import subprocess
import sys
import time

import serial

STATUS, READ, WRITE, ZERO, START, FEED, FETCH, ACK, RESET = range(9)
BAUD = 1_000_000
SECTOR = 512
CONFIG = 0x180000
ATTEMPTS = 4


class PacketError(RuntimeError):
    """Incomplete or damaged UART transfer."""


def crc(data):
    return struct.pack("<H", binascii.crc_hqx(data, 0xffff))


def debugger(nano=False):
    # A separate QinHeng serial device may be present. Only open the Sipeed B interface.
    name = "20K_s_FRIEND" if nano else "USB_Debugger"
    devices = list(Path("/dev/serial/by-id").glob(f"usb-SIPEED_{name}_*-if01-port0"))
    if len(devices) != 1:
        raise RuntimeError(f"expected one Sipeed UART, found {devices}")
    return str(devices[0])


class Board:
    def __init__(self, port=None, nano=False):
        self.nano = nano
        self.feed_sectors = 4 if nano else 8
        self.capacity = (8 if nano else 32) << 20
        self.guest = (4 if nano else 8) << 20
        self.signature = b"R86N" if nano else b"R86C"
        self.link = serial.Serial(port or debugger(nano), BAUD, timeout=0.8, write_timeout=2,
                                  exclusive=True)
        self.tag = 0
        # The debugger can retain data sent before the host opened the UART.
        time.sleep(0.055)
        self.link.reset_input_buffer()

    def __enter__(self):
        return self

    def __exit__(self, *args):
        self.link.close()

    def command(self, op, arg=0, count=0, data=b""):
        # Only repeat operations whose effects are independent of the reply.
        # A lost disk acknowledgement may already have resumed the CPU.
        for attempt in range(1, ATTEMPTS + 1):
            try:
                return self._packet(op, arg, count, data)
            except PacketError as error:
                if attempt == ATTEMPTS or op not in (STATUS, READ, WRITE, ZERO, FETCH):
                    raise
                print(f"{error}, retry {attempt}", file=sys.stderr, flush=True)
                self.resync()

    def resync(self):
        time.sleep(0.4)  # Exceed the 2^23-cycle packet timeout even at 25 MHz.
        self.link.reset_input_buffer()

    def respond(self, status, count=0, data=b""):
        # A pending disk request blocks all subsequent MMIO words. A second
        # request, even at the same LBA, must advance io_words first.
        op = FEED if status["disk"] == 1 else ACK
        lba = status["lba"]
        for attempt in range(1, ATTEMPTS + 1):
            try:
                self._packet(op, lba, count, data)
                return
            except PacketError as error:
                self.resync()
                now = self.status()
                if now["reset"] or not now["ready"] or now["cycles"] < status["cycles"]:
                    raise
                if now["io_words"] != status["io_words"] or now["disk"] in (0, 4):
                    print(f"{error}, disk reply already accepted", file=sys.stderr, flush=True)
                    return
                if attempt == ATTEMPTS or now["disk"] != status["disk"] or now["lba"] != lba:
                    raise
                print(f"{error}, same disk request pending, retry {attempt}", file=sys.stderr, flush=True)

    def _packet(self, op, arg, count, data):
        if op == FEED and not 0 <= count < self.feed_sectors:
            raise ValueError("invalid read-ahead count")
        expected = SECTOR * (1 + count) if op == FEED else SECTOR if op == WRITE else 0
        if len(data) != expected:
            raise ValueError("wrong packet payload length")
        self.tag = (self.tag + 1) & 255
        body = struct.pack("<BBII", op, self.tag, arg, count) + data
        frame = (body + crc(body)).replace(b"\x7d", b"\x7d\x5d").replace(b"\x18", b"\x7d\x38")
        # A host pause can expire the write timeout even after the OS
        # accepted every byte. Use the same acknowledgement checks as a
        # missing reply. Never blindly reissue a disk response or START.
        try:
            sent = self.link.write(b"R8" + frame)
        except serial.SerialTimeoutException as e:
            raise PacketError(f"command {op} at {arg:#x} write timed out") from e
        if sent != len(frame) + 2:
            raise PacketError(f"command {op} at {arg:#x} short write {sent}")
        head = self.link.read(4)
        if len(head) != 4 or head[:3] != b"8R" + bytes([self.tag]):
            raise PacketError(f"command {op} at {arg:#x} got header {head.hex()!r}")
        result = head[3]
        size = 0 if result else {STATUS: 64, READ: SECTOR, FETCH: SECTOR}.get(op, 0)
        reply = self.link.read(size + 2)
        if len(reply) != size + 2 or crc(head[2:] + reply[:-2]) != reply[-2:]:
            raise PacketError(f"command {op} at {arg:#x} invalid response CRC or size {len(reply)}")
        if result == 1:
            raise PacketError(f"bad request CRC on command {op} at {arg:#x}")
        if result:
            reason = {2: "busy or wrong state", 3: "range", 4: "opcode"}
            raise RuntimeError(f"command {op} at {arg:#x} rejected: {reason.get(result, result)}")
        return reply[:-2]

    def status(self, wait=False):
        raw = self.command(STATUS, count=int(wait))
        if raw[:4] != self.signature:
            raise RuntimeError(f"unexpected board signature {raw[:4]!r}")
        flags, lba, pc, value, cycles, retired, last_pc, word, fills, backs, io, hz, version = \
            struct.unpack_from("<III IQQ 7I", raw, 4)
        if version != 2 or not 25_000_000 <= hz <= (63_000_000 if self.nano else 60_000_000):
            raise RuntimeError(f"unexpected monitor version {version}, clock {hz}")
        return dict(ready=bool(flags & 1), reset=bool(flags & 2), trap=bool(flags & 4),
                    drained=bool(flags & 8), cause=(flags >> 12) & 15, disk=(flags >> 8) & 7,
                    hits=(flags >> 16) & 7, lba=lba, pc=pc, value=value, cycles=cycles, retired=retired,
                    last_pc=last_pc, word=word, fills=fills, backs=backs, io_words=io, hz=hz)

    def counters(self):
        names = ("disk_stall", "memory_busy", "bank1_retired", "redirects", "operand_wait",
                 "forced_restart", "store_replay", "muldiv")
        return dict(zip(names, struct.unpack("<8Q", self.command(STATUS, count=2))))

    def video(self):
        if not self.nano:
            raise ValueError("DVI is only available on the Nano")
        raw = self.command(STATUS, count=4)
        if raw[:4] != b"DVI1":
            raise RuntimeError("expected a Nano bitstream with DVI")
        online, frames, crc32, pixels, raster, scans, underruns, mode, bursts, stalls = \
            struct.unpack_from("<9IQ", raw, 4)
        video = dict(online=bool(online), frames=frames, crc32=f"{crc32:08x}", pixels=pixels,
                     clocks=raster & 0x1fffff, lines=raster >> 21, scans=scans,
                     underruns=underruns, width=(mode & 63) * 32, height=(mode >> 6) & 1023,
                     offset=(mode >> 16) * 32, bursts=bursts, cpu_wait_cycles=stalls)
        if underruns:
            for key, pos in zip(("first_empty", "last_empty"), struct.unpack_from("<II", raw, 48)):
                video[key] = dict(scan_mod_2048=pos >> 21, x=pos & 2047, y=(pos >> 11) & 1023)
        return video

    def read(self, address, length):
        if not 0 <= address <= address + length <= self.capacity:
            raise ValueError("read outside SDRAM")
        if not length:
            return b""
        first = address // SECTOR
        data = b"".join(self.command(READ, s, 1) for s in range(
            first, (address + length + SECTOR - 1) // SECTOR))
        return data[address % SECTOR:address % SECTOR + length]

    def write(self, address, data):
        if address % SECTOR or len(data) % SECTOR or not 0 <= address <= self.capacity - len(data):
            raise ValueError("write needs whole sectors inside SDRAM")
        for i in range(0, len(data), SECTOR):
            self.command(WRITE, (address + i) // SECTOR, 1, data[i:i + SECTOR])

    def zero(self, size):
        if size % SECTOR or not 0 < size <= self.capacity:
            raise ValueError("zero needs whole sectors inside SDRAM")
        # Limit the duration of one command even on the slow clock.
        for start in range(0, size, 4 << 20):
            self.command(ZERO, start // SECTOR, min(4 << 20, size - start) // SECTOR)

    def upload(self, ram, verify):
        start = time.monotonic()
        self.zero(len(ram))
        blank = bytes(SECTOR)
        sent = 0
        for addr in range(0, len(ram), SECTOR):
            block = ram[addr:addr + SECTOR]
            if block == blank:
                continue
            self.write(addr, block)
            if verify and self.read(addr, SECTOR) != block:
                raise RuntimeError(f"SDRAM mismatch at sector {addr:#x}")
            sent += 1
            if sent % 1024 == 0:
                print(f"loaded {sent // 2} KiB", flush=True)
        print(f"loaded {sent} sectors in {time.monotonic()-start:.2f}s", flush=True)


def receive(stream, size):
    data = stream.read(size)
    if len(data) != size:
        raise RuntimeError(f"r86-run returned {len(data)} of {size} bytes")
    return data


def serve(board, runner, status, sectors):
    op, lba = status["disk"], status["lba"]
    if op == 1:
        # Limit USB bursts to four sectors before escaping on both boards.
        count = min(4 - (lba & 3), sectors - lba)
        if count < 1:
            raise RuntimeError(f"read outside disk at LBA {lba}")
        runner.stdin.write(b"".join(struct.pack("<BI", op, lba + i) for i in range(count)))
        runner.stdin.flush()
        board.respond(status, count - 1, receive(runner.stdout, count * SECTOR))
        return count
    data = board.command(FETCH, lba) if op == 2 else b""
    runner.stdin.write(struct.pack("<BI", op, lba) + data)
    runner.stdin.flush()
    if receive(runner.stdout, 1) != b"\0":
        raise RuntimeError(f"disk request {op} failed at LBA {lba}")
    board.respond(status)
    return 0


def execute(board, runner, trace, timeout, sectors):
    counts = [0] * 4
    first = pending = packets = transferred = 0
    start = report = time.monotonic()
    board.command(START)
    while True:
        # The board answers on a disk request, trap or bounded poll timeout.
        status = board.status(wait=True)
        now = time.monotonic()
        if status["reset"] or not status["ready"]:
            raise RuntimeError(f"board stopped unexpectedly {status}")
        op = status["disk"]
        if status["drained"] or 1 <= op <= 3:
            # FEED hits remain visible until the next host acknowledgement.
            # Record only sectors the CPU actually requested, in guest order.
            hits = status["hits"]
            if hits and hits >= pending:
                raise RuntimeError(f"invalid read-ahead count {status}")
            for i in range(hits):
                print(1, first + 1 + i, file=trace)
            counts[1] += hits
        if status["drained"]:
            if status["disk"]:
                raise RuntimeError(f"trap with unfinished disk transfer {status}")
            words = 129 * (counts[1] + counts[2]) + counts[3]
            if words & 0xffffffff != status["io_words"]:
                raise RuntimeError(f"expected {words} disk words, got {status['io_words']}")
            status.update(seconds=now-start, reads=counts[1], writes=counts[2], flushes=counts[3],
                          read_packets=packets, sectors_sent=transferred, **board.counters())
            # Keep IDE emulation and the MMIO transfers in the score. Only
            # the cycles blocked waiting for the external disk are excluded.
            if not 0 <= status["disk_stall"] <= status["cycles"] or not status["hz"]:
                raise RuntimeError(f"invalid run counters {status}")
            status["seconds_with_disk_wait"] = status["cycles"] / status["hz"]
            status["disk_seconds"] = status["disk_stall"] / status["hz"]
            status["seconds_without_disk_wait"] = (
                status["cycles"] - status["disk_stall"]) / status["hz"]
            return status
        if now - start > timeout:
            raise TimeoutError(f"board timeout {status}")
        if now >= report:
            print(f"{now-start:.1f}s retired={status['retired']} pc={status['last_pc']:#x} "
                  f"fills={status['fills']} writebacks={status['backs']} "
                  f"reads={counts[1]} writes={counts[2]}", flush=True)
            report = now + 15
        if 1 <= op <= 3:
            first = status["lba"]
            pending = serve(board, runner, status, sectors)
            packets += int(op == 1)
            transferred += pending
            print(op, first, file=trace)
            counts[op] += 1


def capture(board, out, status, steps):
    config = board.read(CONFIG, 1024)
    (out / "config.bin").write_bytes(config)
    code, end = struct.unpack_from("<IQ", config, 0x40)
    if status["cause"] != 3 or code != 3 or end != steps:
        size = min(0x4000, struct.unpack_from("<I", config, 0x50)[0])
        message = board.read(CONFIG + 0x8000, size).decode(errors="replace")
        raise RuntimeError(f"board trap {status}, firmware {code}, step {end}, log {message!r}")
    pointer, width, height = struct.unpack_from("<III", config, 0x120)
    size = width * height * 4
    low, high = ((board.guest, board.capacity) if board.nano else (0x190000, 0x640000))
    if size == 0 or not low <= pointer <= high - size or (board.nano and pointer != low):
        raise RuntimeError(f"invalid frame {width}x{height} at {pointer:#x}")
    frame = struct.pack("<II", width, height) + board.read(pointer, size)
    (out / "frame.bin").write_bytes(frame)
    completed, = struct.unpack_from("<Q", config, 0xf0)
    translated, invocations, blocks = struct.unpack_from("<QQQ", config, 0x58)
    clears, = struct.unpack_from("<Q", config, 0x118)
    if not translated <= completed <= end:
        raise RuntimeError("invalid x86 completion counters")
    if board.nano and any((translated, invocations, blocks, clears, status["bank1_retired"])):
        raise RuntimeError("unexpected translator activity on Nano")
    status.update(x86_steps=end, x86_completed=completed, x86_translated=translated,
                  jit_invocations=invocations, jit_blocks=blocks, jit_clears=clears,
                  width=width, height=height)


def video_crc(width, height, rgba):
    # The independent software renderer returns RGBA. The monitor decodes
    # three TMDS components per pixel, including the black border.
    if not (0 < width <= 1024 and 0 < height <= 768 and len(rgba) == width * height * 4):
        raise ValueError("invalid DVI frame")
    rgb = bytearray(1024 * 768 * 3)
    left = (1024 - width) // 2
    top = (768 - height) // 2
    for y in range(height):
        p = 3 * ((y + top) * 1024 + left)
        row = rgba[4*y*width:4*(y+1)*width]
        for i in range(3):
            rgb[p+i:p+3*width:3] = row[i::4]
    return f"{binascii.crc32(rgb):08x}"


def check_video(board, width, height, rgba):
    # Wait across two complete frames after cache drain. The current
    # scan can still have pixels from before the last dirty eviction.
    start = board.video()["frames"]
    deadline = time.monotonic() + 1
    while True:
        time.sleep(0.01)
        v = board.video()
        if (v["frames"] - start) & 0xffffffff >= 3:
            break
        if time.monotonic() > deadline:
            raise RuntimeError(f"DVI clock stopped {v}")
    if (not v["online"] or v["pixels"] != 1024*768 or v["lines"] != 806
            or v["clocks"] != 1344*806 or v["underruns"]):
        raise RuntimeError(f"invalid DVI raster {v}")
    if not v["width"] and not v["height"]:
        if v["crc32"] != f"{binascii.crc32(bytes(1024*768*3)):08x}":
            raise RuntimeError(f"unexpected pixels during blank mode {v}")
        print("DVI blank, unsupported source mode")
        return v
    expected = video_crc(width, height, rgba)
    if ((v["width"], v["height"]) != (width, height)
            or v["crc32"] != expected or not v["scans"]):
        raise RuntimeError(f"DVI differs from {width}x{height} frame CRC {expected}, got {v}")
    print(f"PASS DVI {v['scans']} scans, 0 underruns, TMDS RGB CRC32 {expected}")
    return v


def compare(out, reference, retired):
    if reference.is_file():
        if reference.read_bytes() != (out / "frame.bin").read_bytes():
            raise RuntimeError("frame differs from the reference")
        return
    # An uninterrupted ISS run has the board's exact firmware flags and
    # MMIO stream. The paired interpreter run only shares its final frame.
    for name in ("disk.log", "config.bin", "frame.bin"):
        if (reference / name).read_bytes() != (out / name).read_bytes():
            raise RuntimeError(f"{name} differs from the board ISS run")
    expected = int((reference / "retired").read_text())
    if retired != expected:
        raise RuntimeError(f"retired {retired} words, expected {expected}")
    print("PASS board ISS disk order, firmware state, frame and RV32 retirement")


def run(board, args):
    if args.ram_mib is None:
        args.ram_mib = 8 if board.nano else 24
    if not board.guest < (args.ram_mib << 20) <= board.capacity:
        raise ValueError("RAM size outside board layout")
    if args.compare:
        files = ([args.compare / name for name in ("disk.log", "config.bin", "frame.bin", "retired")]
                 if args.compare.is_dir() else [args.compare])
        for path in files:
            if not path.is_file():
                raise ValueError(f"missing reference file {path}")
    cmd = [args.runner, "r86chip", args.firmware, "--hdd-frozen", "--hdd", args.hdd,
           "--steps", str(args.steps), "--board-stdio", "--ram-mib", str(args.ram_mib)]
    if args.replay:
        cmd.extend(["--replay", args.replay])
    if args.clock_ticks_per_step is not None:
        cmd.extend(["--clock-ticks-per-step", str(args.clock_ticks_per_step)])
    if args.no_cdrom:
        cmd.append("--no-cdrom")
    if args.dvi:
        if not board.video()["online"]:
            raise RuntimeError("DVI clock unavailable")
        cmd.append("--dvi")
    args.out.mkdir()
    with subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE) as child:
        signature, size = struct.unpack("<4sI", receive(child.stdout, 8))
        if signature != board.signature or size != (args.ram_mib << 20):
            raise RuntimeError(f"bad loader header {signature!r} {size}")
        ram = receive(child.stdout, size)
        sectors, = struct.unpack_from("<I", ram, CONFIG + 8)
        board.upload(ram, args.verify)
        with (args.out / "disk.log").open("w", buffering=1) as trace:
            status = execute(board, child, trace, args.timeout, sectors)
        child.stdin.close()
        if child.wait() != 0:
            raise RuntimeError(f"disk service exited with {child.returncode}")
    result = args.out / "status.json"
    result.write_text(json.dumps(status, indent=2) + "\n")
    print(json.dumps(status), flush=True)
    capture(board, args.out, status, args.steps)
    if args.dvi:
        status["dvi"] = check_video(board, status["width"], status["height"],
                                    (args.out / "frame.bin").read_bytes()[8:])
    result.write_text(json.dumps(status, indent=2) + "\n")
    if args.compare:
        compare(args.out, args.compare, status["retired"])
    print(f"PASS {status['x86_steps']} steps, {status['width']}x{status['height']} "
          f"frame {'matched' if args.compare else 'captured'}")


def number(text):
    return int(text, 0)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--port")
    parser.add_argument("--nano20k", action="store_true", help="use the Nano debugger and 8 MiB layout")
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("status")
    commands.add_parser("video", help="read the Nano TMDS monitor")
    commands.add_parser("hold", help="reset the RV32 core only, discarding dirty lines")
    commands.add_parser("start", help="release the RV32 core at 0x1000")
    read = commands.add_parser("read", help="read bytes while held or drained")
    read.add_argument("address", type=number)
    read.add_argument("length", type=number)
    read.add_argument("dest", type=Path)
    write = commands.add_parser("write", help="write whole sectors while held")
    write.add_argument("address", type=number)
    write.add_argument("source", type=Path)
    boot = commands.add_parser("run", help="cold boot using r86-run --hdd-frozen")
    boot.add_argument("firmware", type=Path)
    boot.add_argument("out", type=Path, help="new output directory")
    boot.add_argument("--runner", type=Path, required=True)
    boot.add_argument("--hdd", type=Path, required=True)
    boot.add_argument("--steps", type=int, required=True)
    boot.add_argument("--ram-mib", type=int)
    boot.add_argument("--clock-ticks-per-step", type=int)
    boot.add_argument("--no-cdrom", action="store_true")
    boot.add_argument("--dvi", action="store_true", help="enable Nano live indexed video and verify scanout")
    boot.add_argument("--replay", type=Path)
    boot.add_argument("--timeout", type=int, default=3600)
    boot.add_argument("--verify", action="store_true", help="read back each uploaded sector")
    boot.add_argument("--compare", type=Path, help="match a frame.bin or a --board-iss directory")
    args = parser.parse_args()
    with Board(args.port, args.nano20k) as board:
        current = board.status()
        if args.command == "status":
            print(json.dumps(current, indent=2))
        elif args.command == "video":
            print(json.dumps(board.video(), indent=2))
        elif args.command == "hold":
            board.command(RESET)
            print(json.dumps(board.status(), indent=2))
        elif args.command == "read":
            data = board.read(args.address, args.length)
            with args.dest.open("xb") as f:
                f.write(data)
        elif not (current["reset"] and current["ready"]):
            raise RuntimeError("expected initialized SDRAM and RV32 in reset, see status and hold")
        elif args.command == "write":
            board.write(args.address, args.source.read_bytes())
        elif args.command == "start":
            board.command(START)
        else:
            run(board, args)


if __name__ == "__main__":
    try:
        main()
    except (OSError, RuntimeError, ValueError) as e:
        sys.exit(str(e))
