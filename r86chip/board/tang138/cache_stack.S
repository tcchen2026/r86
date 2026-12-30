# Exercise the ALU-to-address bypass at every distance. The fifth
# consecutive store uses the register file just as the new sp reaches W.
.section .text
.global _start
.option norvc
_start:
    li s0, 0x2d33b0
    li s1, 0x190410
    li s2, 0x10fef4
    li s3, 0xffe70100
    li s4, 0x400000
    li s5, 0x500000
    li s6, 1
    li s7, 0x2dda07
    li s8, 0x2d3880
    li s9, 0x2de3c0
    li s10, 0x190408
    li s11, 0x41abcd07
    li sp, 0x2d2f50
    li t0, 2
    li t6, 0x2d2f10
    sw zero, -4(sp)
    sw zero, -36(sp)
    sw zero, -64(sp)
loop:
    jal ra, burst
    addi t0, t0, -1
    bnez t0, loop
    sw ra, 0(zero)
    ebreak
    .balign 32
    nop
burst:
    addi sp, sp, -64
    sw ra, 60(sp)
    sw s0, 56(sp)
    sw s1, 52(sp)
    sw s2, 48(sp)
    sw s3, 44(sp)
    sw s4, 40(sp)
    sw s5, 36(sp)
    sw s6, 32(sp)
    sw s7, 28(sp)
    sw s8, 24(sp)
    sw s9, 20(sp)
    sw s10, 16(sp)
    sw s11, 12(sp)
    addi sp, sp, 64
    ret
