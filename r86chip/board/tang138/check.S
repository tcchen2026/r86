# Monitor test at the RV32 reset vector. No BIOS, disk image or TF card.
.section .text
.global _start
.option norvc
_start:
    # Exercise both hot indirect targets after the predictor reset sweep.
    li t0, 0xcc418
    li sp, 0x20000
    li t3, 0x20000
    li s0, 65536
indirect:
    jalr ra, 0(t0)
    bne sp, t3, fail
    addi s0, s0, -1
    bnez s0, indirect

    # XALU.C ADD of -1 and 1, then XFGET. Expect CF, PF, AF and ZF.
    li t0, -1
    li t1, 1
    .insn r 0x0b, 0, 8, t2, t0, t1
    bnez t2, fail
    .insn i 0x0b, 5, t3, zero, 0
    li t4, 0x55
    bne t3, t4, fail

    # Fill eight lines in one four-way D set. Force evictions on both loops.
    li s1, 0x613ac572
    li a0, 0x20000
    li a1, 0xa0000
    li a2, 0x10000
fill:
    xor a3, a0, s1
    sw a3, 0(a0)
    not a3, a3
    sw a3, 28(a0)
    add a0, a0, a2
    bne a0, a1, fill
    li a0, 0x20000
check:
    xor a3, a0, s1
    lw a4, 0(a0)
    bne a3, a4, fail
    not a3, a3
    lw a4, 28(a0)
    bne a3, a4, fail
    add a0, a0, a2
    bne a0, a1, check

    # Take two read-ahead hits. A write must discard the rest of the packet.
    lui s0, 0x80000
    li a2, 96
    li a3, 99
    li a1, 0x10000
next:
    sw a2, 0(s0)
    jal ra, read
    addi a2, a2, 1
    bne a2, a3, next
    sw a3, 4(s0)
    li a1, 0x10000
    li t0, 128
1:  lw t1, 0(a1)
    sw t1, 12(s0)
    addi a1, a1, 4
    addi t0, t0, -1
    bnez t0, 1b
    sw a3, 0(s0)
    li a1, 0x10600
    jal ra, read
    sw zero, 8(s0)
    ebreak
read:
    li t0, 128
2:  lw t1, 12(s0)
    sw t1, 0(a1)
    addi a1, a1, 4
    addi t0, t0, -1
    bnez t0, 2b
    ret
fail:
    .word 0

    # Keep these exact cache indices from the Micro95 boot failure.
    .org 0xcbc78 - 0x1000
    addi sp, sp, -16
    addi sp, sp, 16
    ret
    .org 0xcc418 - 0x1000
    auipc t1, 0
    jalr zero, -0x7a0(t1)
