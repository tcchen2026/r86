"""Read firmware JIT histograms; the ISS runner exports the existing trace buffer.

Flags 4|8 select this fixed observation format instead of CPU boundary records.
Counters are cumulative. Opcode counts are dynamic unsupported handoffs, not
cold/tick/service fallbacks. End counts are static compilation decisions.
"""
import struct

HISTOGRAM_FLAGS = 4 | 8


def histogram(directory):
    data = (directory / "iss-boundaries.bin").read_bytes()
    magic, version, size = struct.unpack_from("<3I", data)
    if (magic, version, size) != (0x4a495432, 3, 4352) or len(data) != size:
        raise ValueError(f"{directory}: wrong histogram format, rebuild the firmware")
    counts = struct.unpack_from("<536Q", data, 16)
    return dict(
        leaves=dict(zip(("miss", "service", "tick", "interpret", "invlpg", "rdtsc"), counts[:6])),
        services=dict(zip(("unused", "context", "segment", "split_or_alignment", "tlb"), counts[6:11])),
        ends=dict(zip(("branch", "unsupported", "window", "limit"), counts[11:15])),
        unsupported={f"{op:02x}": n for op, n in enumerate(counts[15:271]) if n},
        unsupported_f7={str(op): n for op, n in enumerate(counts[271:279]) if n},
        unsupported_0f={f"{op:02x}": n for op, n in enumerate(counts[279:535]) if n},
        cache=dict(revalidated=counts[535]),
    )


def difference(before, after):
    return {kind: {key: after[kind].get(key, 0) - before[kind].get(key, 0)
                   for key in sorted(before[kind].keys() | after[kind].keys())}
            for kind in after}
