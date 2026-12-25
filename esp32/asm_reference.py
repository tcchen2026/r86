#!/usr/bin/env python3
"""Rebuild src/x86/jit/rv32/asm_reference.in with the GNU assembler.

The source below mirrors `asm::reference` instruction by instruction, so the
encoder's choice of 16-bit forms is compared with the assembler's own.
Usage: esp32/asm_reference.py RISCV_PREFIX   (e.g. .../riscv32-esp-elf-)
"""
import pathlib, struct, subprocess, sys, tempfile

out = []
def x(n): return f"x{n}"
def emit(s): out.append(s)

for d, s in [(8, 9), (5, 26), (31, 1)]: emit(f"mv {x(d)}, {x(s)}")
for v in [0, 31, -32, 32, 2047, -2048, 2048, 0x12345678, 0xfffff000, 0x7ff0, 0x80000000, 0xdeadbeef]:
    for d in (8, 26):
        v32 = v & 0xffffffff
        s = v32 - (1 << 32) if v32 >> 31 else v32
        if -2048 <= s < 2048: emit(f"li {x(d)}, {s}")
        else:
            hi = ((s + 0x800) >> 12) & 0xfffff
            lo = ((s + 0x800) & 0xfff) - 0x800
            emit(f"lui {x(d)}, {hi:#x}")
            if lo: emit(f"addi {x(d)}, {x(d)}, {lo}")
for d, s, v in [(8, 8, 1), (8, 8, -32), (8, 9, 4), (26, 26, 31), (26, 26, 32), (19, 19, -2048)]: emit(f"addi {x(d)}, {x(s)}, {v}")
for d, s, v in [(8, 8, 255), (8, 8, -2), (8, 9, 255), (26, 26, 1), (15, 15, -256)]:
    emit(f"zext.b {x(d)}, {x(s)}" if v == 255 else f"andi {x(d)}, {x(s)}, {v}")
emit("ori x8, x8, 0x7f"); emit("not x8, x8"); emit("xori x18, x18, 1"); emit("sltiu x8, x27, 1")
for d, s in [(8, 8), (8, 9), (26, 26), (26, 8)]:
    emit(f"slli {x(d)}, {x(s)}, 24"); emit(f"srli {x(d)}, {x(s)}, 1"); emit(f"srai {x(d)}, {x(s)}, 31"); emit(f"rori {x(d)}, {x(s)}, 8")
for op in "add sub sll slt sltu xor srl sra or and mul mulh mulhu div divu rem remu sh1add sh2add sh3add andn rol ror".split():
    for d, a, b in [(8, 8, 9), (8, 9, 8), (10, 8, 9), (26, 26, 8), (8, 8, 27)]:
        # The encoder also commutes MUL into its 16-bit form; GNU as does not.
        emit("c.mul x8, x9" if (op, a, b) == ("mul", 9, 8) else f"{op} {x(d)}, {x(a)}, {x(b)}")
for op in ["clz", "ctz", "cpop", "sext.b", "sext.h", "rev8"]: emit(f"{op} x8, x8"); emit(f"{op} x26, x8")
emit("zext.h x8, x8"); emit("zext.h x26, x8")
for r, b, o in [(8, 9, 0), (8, 9, 1), (8, 9, 2), (8, 9, 3), (8, 9, 4), (8, 9, 124), (8, 9, 128), (26, 9, 0), (8, 26, -4), (26, 2, 0), (26, 2, 252), (8, 2, 36)]:
    for op in ["lbu", "lb", "lhu", "lh", "lw", "sb", "sh", "sw"]:
        if op in ("lw", "sw") and o & 3: continue
        emit(f"{op} {x(r)}, {o}({x(b)})")
emit("jr x16"); emit("jr -44(x16)"); emit("jalr x5"); emit("jalr 300(x16)")

prefix = sys.argv[1]
with tempfile.TemporaryDirectory() as tmp:
    src, obj, raw = (pathlib.Path(tmp) / n for n in ("a.s", "a.o", "a.bin"))
    src.write_text("\n".join(out) + "\n")
    subprocess.run([prefix + "as", "-march=rv32imac_zba_zbb_zcb", "-o", obj, src], check=True)
    subprocess.run([prefix + "objcopy", "-O", "binary", "-j", ".text", obj, raw], check=True)
    data = raw.read_bytes()
halves = struct.unpack(f"<{len(data) // 2}H", data)
path = pathlib.Path(__file__).parent.parent / "src/x86/jit/rv32/asm_reference.in"
lines = ["    " + " ".join(f"{h:#06x}," for h in halves[i:i + 12]) for i in range(0, len(halves), 12)]
path.write_text("[\n" + "\n".join(lines) + "\n]\n")
print(f"{path}: {len(out)} instructions, {len(halves)} halfwords")
