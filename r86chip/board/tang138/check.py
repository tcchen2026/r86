#!/usr/bin/env python3
"""Check a loaded Tang bitstream. Overwrites test locations in volatile SDRAM."""
import argparse
import binascii
from pathlib import Path
import random
import struct
import subprocess
import tempfile
import time

from board import Board, FETCH, START, RESET, ZERO, SECTOR


def firmware(source="check.S"):
    with tempfile.TemporaryDirectory() as name:
        binary = Path(name) / "check.bin"
        subprocess.run(["clang", "--target=riscv32", "-march=rv32im", "-mabi=ilp32",
                        "-nostdlib", "-fuse-ld=lld", "-Wl,-Ttext=0x1000,-e,_start,--no-relax,--oformat=binary",
                        "-o", binary, Path(__file__).resolve().parent / source], check=True)
        return binary.read_bytes()


def run_memory_test(board, image, name):
    status = board.status()
    if not status["ready"] or not status["reset"] or len(image) > SECTOR:
        raise RuntimeError(f"expected a held RV32 and a single-sector {name} test")
    board.write(0, b"\xff" * SECTOR)
    board.write(0x1000, image.ljust(SECTOR, b"\0"))
    board.command(START)
    deadline = time.monotonic() + 25
    while True:
        status = board.status(wait=True)
        if status["drained"]:
            break
        if status["disk"] or status["reset"] or time.monotonic() > deadline:
            raise RuntimeError(f"{name} test stalled {status}")
    if status["cause"] != 3 or status["io_words"]:
        raise RuntimeError(f"{name} test stopped unexpectedly {status}")
    board.command(RESET)
    return status


def check_copy(board, image):
    run_memory_test(board, image, "copy")
    address, expected, actual, left = struct.unpack("<4I", board.read(0, 16))
    if address or left:
        raise RuntimeError(f"copy test at {address:#x}, expected {expected:#x}, "
                           f"read {actual:#x}, {left} passes left")
    print("PASS 64 mixed copy and eviction passes")


def check_stack(board, image):
    if not board.status()["reset"]:
        raise RuntimeError("stack test requires a held RV32")
    board.write(0x2d2e00, b"\x9a" * SECTOR)
    status = run_memory_test(board, image, "stack")
    ra, = struct.unpack("<I", board.read(0, 4))
    expected = (ra, 0x2d33b0, 0x190410, 0x10fef4, 0xffe70100, 0x400000,
                0x500000, 1, 0x2dda07, 0x2d3880, 0x2de3c0, 0x190408, 0x41abcd07)
    actual = struct.unpack("<13I", board.read(0x2d2f1c, 52))[::-1]
    if status["retired"] != 68 or ra != 0x1078:
        raise RuntimeError(f"unexpected stack test control flow {status}, ra={ra:#x}")
    for i, (want, got) in enumerate(zip(expected, actual)):
        if got != want:
            raise RuntimeError(f"stack store at {0x2d2f4c - i * 4:#x}, "
                               f"expected {want:#x}, got {got:#x}")
    print("PASS consecutive stack stores after sp update")


def check_hold(board, image):
    status = run_memory_test(board, image, "held store")
    flags, = struct.unpack("<I", board.read(0x2eaf3c, 4))
    if status["retired"] != 73 or flags != 0x86:
        raise RuntimeError(f"held store got {flags:#x}, status {status}")
    print("PASS dependent flags store before jump")


def check_index(board, image):
    status = run_memory_test(board, image, "held index")
    index, address, value, left = struct.unpack("<4I", board.read(0, 16))
    if status["retired"] != 85 or (index, address, value, left) != (25, 0x190924, 0x190920, 0):
        raise RuntimeError(f"held index {index:#x}, address {address:#x}, "
                           f"value {value:#x}, {left} iterations left, status {status}")
    print("PASS dependent SH2ADD before load")


def check_mixed(board, image):
    # ISS results cover both intermediate observations and final DRAM.
    # A dropped partial write can leave the instruction count unchanged.
    status = run_memory_test(board, image, "mixed-width")
    if status["retired"] != 69_274_199:
        raise RuntimeError(f"unexpected mixed-width retirement {status}")
    for address, length, expected in ((0x30100, 4096, 0x233cb6ea),
                                      (0x418000, 65536 + 64, 0x909ac39f)):
        actual = binascii.crc32(board.read(address, length))
        if actual != expected:
            raise RuntimeError(f"mixed-width region {address:#x}, expected CRC {expected:08x}, "
                               f"got {actual:08x}")
    print("PASS mixed-width stores, split loads and dirty evictions")


def check(board, program):
    status = board.status()
    if not status["ready"] or not status["reset"]:
        raise RuntimeError("SDRAM must be ready and RV32 held before testing")
    rng = random.Random(6502)
    total = board.capacity // SECTOR
    sectors = [0, 1, 2, 3] + [1 << i for i in range(2, total.bit_length() - 1)]
    sectors += [bank * (total // 4) - 1 for bank in range(1, 5)]
    expected = {i: rng.randbytes(SECTOR) for i in sectors}
    for i, data in expected.items():
        board.write(i * SECTOR, data)
    for i, data in expected.items():
        if board.read(i * SECTOR, SECTOR) != data:
            raise RuntimeError(f"SDRAM mismatch at sector {i}")
    board.command(ZERO, 1, 2)
    if board.read(0, 2048) != expected[0] + bytes(1024) + expected[3]:
        raise RuntimeError("SDRAM clear changed the wrong sectors")

    # The two indirect targets are far from the reset vector.
    for address in range(0, len(program), SECTOR):
        part = program[address:address + SECTOR]
        if any(part):
            board.write(0x1000 + address, part.ljust(SECTOR, b"\0"))
    board.command(START)
    requests = [(1, 96, 0), (2, 99, 2), (1, 99, 0), (3, 0, 0)]
    packet = rng.randbytes(board.feed_sectors * SECTOR)
    sector = packet[:SECTOR]
    for _ in range(40):
        status = board.status(wait=True)
        if status["drained"]:
            break
        op, lba = status["disk"], status["lba"]
        if op in (1, 2, 3):
            if not requests or requests.pop(0) != (op, lba, status["hits"]):
                raise RuntimeError(f"unexpected disk command {status}")
            if op == 1:
                if lba == 96:
                    board.respond(status, board.feed_sectors - 1, packet)
                else:
                    board.respond(status, data=sector)
            else:
                if op == 2 and board.command(FETCH, lba) != sector:
                    raise RuntimeError("sector data mismatch on write")
                board.respond(status)
        time.sleep(0.002)
    if not (status["drained"] and status["cause"] == 3 and status["io_words"] == 646
            and status["disk"] == 0 and not requests):
        raise RuntimeError(f"unexpected stop {status}")
    if board.read(0x10000, 4 * SECTOR) != packet[:3 * SECTOR] + sector:
        raise RuntimeError("sector data mismatch after cache drain")
    counters = board.counters()
    if not (0 < counters["disk_stall"] < status["cycles"] and counters["bank1_retired"] == 0):
        raise RuntimeError(f"invalid counters {counters}")
    for address in range(0x20000, 0xa0000, 0x10000):
        x = address ^ 0x613ac572
        if struct.unpack("<I24xI", board.read(address, 32)) != (x, x ^ 0xffffffff):
            raise RuntimeError(f"dirty eviction mismatch at {address:#x}")
    board.command(RESET)
    if not board.status()["reset"]:
        raise RuntimeError("RV32 did not return to reset")
    print("PASS SDRAM address bits, indirect jumps, XALU, eviction, sector I/O and final cache drain")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--port")
    parser.add_argument("--nano20k", action="store_true")
    args = parser.parse_args()
    image = firmware()
    stack_image = firmware("cache_stack.S")
    hold_image = firmware("cache_hold.S")
    index_image = firmware("cache_index.S")
    copy_image = firmware("cache_copy.S")
    mixed_image = firmware("cache_mixed.S")
    with Board(args.port, args.nano20k) as board:
        check_stack(board, stack_image)
        check_hold(board, hold_image)
        check_index(board, index_image)
        check_copy(board, copy_image)
        check_mixed(board, mixed_image)
        check(board, image)
