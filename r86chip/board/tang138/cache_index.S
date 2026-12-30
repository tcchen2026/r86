# SH2ADD waits for SRLI. The next LW encodes x16 in bits 24:20,
# but the base of the held addition must still come from x11.
.section .text
.option norvc
.global _start
_start:
    li a1, 0x190920
    li a6, 12
    li s2, 0x148
    li a3, 25
    sw zero, 16(a1)
    sw a1, 20(a1)
    sw a6, 32(a1)
    li t0, 9
again:
    sll a2, s2, a3
    srli a3, a2, 31
    .insn r 0x33, 4, 0x10, a4, a3, a1
    lw a5, 16(a4)
    bne a5, a1, done
    li a3, 25
    addi t0, t0, -1
    bnez t0, again
done:
    sw a3, 0(zero)
    sw a4, 4(zero)
    sw a5, 8(zero)
    sw t0, 12(zero)
    ebreak
