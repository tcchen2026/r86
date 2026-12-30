#!/usr/bin/env python3
"""Test live video on a held Nano. Overwrites volatile code and VRAM."""
import argparse
from pathlib import Path
import sys
import time

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "tang138"))
from board import Board, START, RESET, SECTOR, check_video
from check import firmware


def pattern():
    colors = [bytes((i, (i & 15) << 4, 255-i, 255)) for i in range(256)]
    rows = [b"".join(colors[x ^ y] for x in range(256)) * 4 for y in range(256)]
    return b"".join(rows) * 3


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--port")
    args = parser.parse_args()
    image = firmware(HERE / "pattern.S")
    with Board(args.port, nano=True) as board:
        status = board.status()
        if not (status["reset"] and status["ready"] and board.video()["online"]):
            raise RuntimeError(f"expected a held Nano, SDRAM and active DVI clock {status}")
        board.write(0x1000, image.ljust(SECTOR, b"\0"))
        board.command(START)
        deadline = time.monotonic() + 5
        while True:
            status = board.status(wait=True)
            if status["drained"]:
                break
            if status["disk"] or time.monotonic() > deadline:
                raise RuntimeError(f"video pattern stalled {status}")
        if status["cause"] != 3 or status["io_words"] or board.counters()["disk_stall"]:
            raise RuntimeError(f"unexpected stop or disk activity {status}")
        video = check_video(board, 1024, 768, pattern())
        if not (video["width"] and video["cpu_wait_cycles"]):
            raise RuntimeError(f"no concurrent scanout {video}")
        board.command(RESET)
        print(video)


if __name__ == "__main__":
    main()
