#!/usr/bin/env python3
"""Compare matched PC windows after both firmware and RTL checks.

Each root contains rtl-STEP directories from a single PC run. Different
firmware may change the native state. Use --same-image for an RTL-only
comparison. Keep the input images and device transcripts private.
"""
import argparse
import json
from pathlib import Path

from system_rtl import check_result, frame_hash, pc_layout


def load(image, start):
    iss = json.loads((image / "iss-run.json").read_text())
    rtl = json.loads((image / "rtl-run.json").read_text())
    layout = pc_layout(image, iss)
    check_result(image, iss, rtl)
    if (iss["start"] != start or not 0 <= start < iss["x86_steps"]
            or not 0 <= iss["x86_completed"] <= iss["x86_steps"] - start
            or rtl["native_bytes"] != iss["native_bytes"] or rtl["cycles"] <= 0):
        raise ValueError(f"{image}: inconsistent PC window")
    return layout, iss, rtl


def compare_bytes(left, right, name, spans):
    with (left / name).open("rb") as a, (right / name).open("rb") as b:
        for label, offset, size in spans:
            a.seek(offset)
            b.seek(offset)
            while size:
                chunk = min(size, 1 << 20)
                data = a.read(chunk)
                if len(data) != chunk or data != b.read(chunk):
                    raise ValueError(f"{left} vs {right}: {label} differs or is truncated")
                size -= chunk


def compare(before, after, starts, same_image=False):
    rows = []
    end = 0
    timing = None
    for start in sorted(starts):
        left, right = (root / f"rtl-{start}" for root in (before, after))
        layout, a, old = load(left, start)
        other, b, new = load(right, start)
        if start < end or layout != other:
            raise ValueError(f"{start}: overlapping windows or different RAM layouts")
        end = a["x86_steps"]
        for field in ("x86_steps", "x86_completed", "io_words", "guest_ram_fnv64", "panel"):
            if a[field] != b[field]:
                raise ValueError(f"{start}: guest {field} differs")
        if "video_box" in old and "video_box" in new:
            if frame_hash(left, old) != frame_hash(right, new):
                raise ValueError(f"{start}: final RGB565 frame differs")
        if timing is None:
            timing = (old["ram_latency"], old["ram_beat"])
        if any((r["ram_latency"], r["ram_beat"]) != timing for r in (old, new)):
            raise ValueError(f"{start}: different burst timing")
        config, heap, video, _, size = layout
        if same_image:
            if a != b:
                raise ValueError(f"{start}: different ISS results for RTL-only comparison")
            spans = [("native RAM", 0, size)]
        else:
            # PC loader header, X86_COMPLETED, INPUT..OUTPUT and VIDEO..end
            # in firmware/machine_abi.rs. Skip firmware and translation state.
            if config + 0x8000 > heap:
                raise ValueError(f"{start}: missing PC input area")
            spans = [("loader settings", config, 32),
                     ("prior completions", config + 0xf0, 8),
                     ("PS/2 input", config + 0x1000, 0x7000),
                     ("video and guest RAM", video, size - video)]
        compare_bytes(left, right, "window.ram", spans)
        compare_bytes(left, right, "window.io", [("disk transcript", 0, a["io_words"] * 8)])
        rows.append((start, a["x86_completed"], old["cycles"], new["cycles"],
                     old["line_fills"] + old["write_backs"], new["line_fills"] + new["write_backs"]))
    return rows


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("before", type=Path)
    parser.add_argument("after", type=Path)
    parser.add_argument("starts", nargs="+", type=int, help="start steps passed to --rtl-at")
    parser.add_argument("--same-image", action="store_true", help="require identical native images")
    args = parser.parse_args()
    try:
        rows = compare(args.before, args.after, args.starts, args.same_image)
    except (OSError, KeyError, ValueError) as error:
        parser.error(str(error))
    totals = [sum(column) for column in zip(*rows)][1:]
    print("start completed old_clocks new_clocks old_bursts new_bursts clock_change")
    for row in [*rows, ("total", *totals)]:
        print(*row, f"{row[3] / row[2] - 1:+.2%}")
    count, old, new, _, _ = totals
    if count:
        print(f"clocks/completed x86 {old / count:.3f} -> {new / count:.3f}")


if __name__ == "__main__":
    main()
