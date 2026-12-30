#!/usr/bin/env python3
"""Bind the reviewed Nano RV32 interpreter ELF to XNEXT for ISS runs only."""

import argparse
import hashlib
from pathlib import Path
import struct


# The reviewed link maps its three LOADs at their file offsets. Pin the
# ELF header, program headers, padding and loaded bytes through .data.
# Ignore e_shoff and the trailing debug info. A new register allocation,
# ABI or layout requires a new review of the loop and its control flow.
LOAD_DIGEST = "c51b56fae580fe4dc672f0263b693320c5744db652ba3685c90130354c32467d"
LOAD_END = 0x10f3fc
VECTOR = (LOAD_END + 0xffff) & ~0xffff
BACKEDGE = 0x266D8


def jump(pc, target):
    d = target - pc
    if d % 4 or not -(1 << 20) <= d < (1 << 20):
        raise ValueError(f"invalid jal x0 from {pc:#x} to {target:#x}")
    return ((d >> 20 & 1) << 31 | (d >> 1 & 1023) << 21 |
            (d >> 11 & 1) << 20 | (d & 0xff000) | 0x6f)


def live(image, entry, reg):
    """Can a handler use the incoming a0, a3 or s11 before redefining it?"""
    # The next iteration establishes its own inputs. The budget exit
    # restores s11 and overwrites a0/a3. Cover cold branches too.
    seen = {BACKEDGE, 0x266e0}
    pending = [entry]
    while pending:
        pc = pending.pop()
        while pc not in seen:
            if not 0x262a0 <= pc < 0x3401c:
                return True
            seen.add(pc)
            w, = struct.unpack_from("<I", image, pc)
            op, rd, f = w & 127, w >> 7 & 31, w >> 12 & 7
            a, b = w >> 15 & 31, w >> 20 & 31
            if op == 0x63:
                delta = (-(w >> 31) << 12 | (w >> 7 & 1) << 11 |
                         (w >> 25 & 63) << 5 | (w >> 7 & 30))
                pending.append(pc + delta)
                rd = 0
            elif op == 0x6f and rd == 0:
                pc += (-(w >> 31) << 20 | (w & 0xff000) |
                       (w >> 20 & 1) << 11 | (w >> 20 & 2046))
                continue
            elif op in (0x6f, 0x67):
                # A call may use argument registers. The ABI preserves s11.
                if rd != 1 or reg != 27 or (op == 0x67 and a == reg):
                    return True
                a = b = 0
            elif op in (0x37, 0x17):
                a = b = 0
            elif op in (0x13, 0x03) or (op == 0x3b and w >> 25 & 1):
                b = 0
            elif op == 0x23 or (op == 0x2b and 1 <= f <= 6) or (op == 0x53 and f in (3, 4)):
                rd = 0
            elif op not in (0x33, 0x3b, 0x0b, 0x53, 0x2b, 0x7b):
                return True
            if reg in (a, b):
                return True
            if rd == reg:
                break
            pc += 4
    return False


def bind(image):
    if hashlib.sha256(image[:32] + image[36:LOAD_END]).hexdigest() != LOAD_DIGEST:
        raise ValueError("expected the reviewed Nano firmware, see experiments/XNEXT.md")

    # Preserve the original LLVM table for software prefix continuations.
    # The fixed primary slots use its exact same handler destinations.
    table = struct.unpack_from("<256I", image, 0xbfeec)
    load, reset = struct.unpack_from("<II", image, 0x266e0)  # LW s4, SB s9
    publish, = struct.unpack_from("<I", image, 0x26720)  # SW s10, 32(s2)
    vectors = bytearray(4096)
    # Budget exit, then the miss path. Reset the override and reproduce
    # XWOP's -1 in s11 before the original XWRECALL.
    vectors.extend(struct.pack("<4I", jump(VECTOR + 4096, 0x2694c),
                               reset, 0xfff00d93, jump(VECTOR + 4108, 0x266f0)))
    tails = {}
    for opcode, target in enumerate(table):
        if live(image, target, 10):
            raise ValueError(f"handler {target:#x} needs the original indirect target")
        # Two stores first. Materialize the opcode and descriptor copies
        # only where needed. Share a tail if both are live in a 4-word slot.
        words = [reset, publish]
        if live(image, target, 13):
            words.append(opcode << 20 | 0x693)  # li a3, opcode
        if live(image, target, 27):
            copy = 0x48d93  # mv s11, s1
            if len(words) == 2:
                words.append(copy)
            else:
                if target not in tails:
                    tail = VECTOR + len(vectors)
                    tails[target] = tail
                    vectors.extend(struct.pack("<II", copy, jump(tail + 4, target)))
                target = tails[target]
        offset = opcode * 16
        words.append(jump(VECTOR + offset + 4 * len(words), target))
        struct.pack_into(f"<{len(words)}I", vectors, offset, *words)

    # The live Cpu always backs the native EIP load. A budget exit
    # restores s4 before use. Only the backedge charges a prior attempt.
    entry = 0x813a7d53 | (VECTOR >> 16) << 25
    struct.pack_into("<4I", image, BACKEDGE, load, entry | (1 << 30), load, entry)
    struct.pack_into("<I", image, 0x266fc, entry)  # successful XWRECALL

    # One extra RX LOAD in the checked header padding. Sections stay intact.
    image.extend(bytes(-len(image) % 4096))
    struct.pack_into("<8I", image, 52 + 5 * 32, 1, len(image), VECTOR, VECTOR,
                     len(vectors), len(vectors), 5, 4096)
    struct.pack_into("<H", image, 44, 6)
    image.extend(vectors)
    return len(vectors)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    try:
        image = bytearray(args.source.read_bytes())
        size = bind(image)
        with args.output.open("xb") as out:
            out.write(image)
    except (OSError, ValueError) as error:
        parser.error(str(error))
    print(f"ISS only, XNEXT at {VECTOR:#x}, {size} additional executable bytes")
