# Evict dirty lines while mixing byte,  halfword and unaligned word
# accesses. Two streams cover a 64 KiB region and a hot 8 KiB subset.
# Keep the loop and initial register values fixed for the ISS signatures.
.section .text
.global _start
.option norvc
_start:
    li s0, 0x418000
    li s1, 0x428040
    mv a0, s0
    li t0, 0xc2b2ae35
    li t1, 0x12345679
clear:
    sw t0, 0(a0)
    add t0, t0, t1
    addi a0, a0, 4
    bltu a0, s1, clear
    li s2, 0x6f37a19d
    li s3, 0xe26153d5
    li s4, 0x30100
    li s5, 0x31100
    li s6, 0xffff
    li s7, 0x1ffc
    li s8, 0x420000
    li a2, 0xabcde504
again:
    li t4, 4096
loop:
    # Xorshift32 supplies an independent byte address. Load results
    # feed the hot address and later stores so lost writes stay visible.
    slli a0, s2, 13
    xor s2, s2, a0
    srli a1, s2, 17
    xor s2, s2, a1
    slli a0, s2, 5
    xor s2, s2, a0
    and a0, s2, s6
    add a0, a0, s0
    and a1, t0, s7
    add a1, a1, s8
    lw t2, 0(a0)
    add t0, t0, t1
    sb t0, 1(a0)
    lhu t3, 0(a0)
    sh t0, 2(a0)
    lw t5, 0(a1)
    sw t2, 3(a0)
    lhu t6, 2(a1)
    add s3, s3, t2
    sw s3, 4(a1)
    lbu t2, 4(a0)
    lw t1, 1(a1)
    xor t5, t5, t3
    add a2, a2, t6
    xor s3, s3, t5
    slli a3, s3, 7
    srli a4, s3, 25
    or s3, a3, a4
    xor s3, s3, t1
    sub t0, t0, t2
    xor a2, a2, t0
    addi t4, t4, -1
    bnez t4, loop
    # Save a pair of rolling checks every 4096 iterations.
    sw s3, 0(s4)
    sw a2, 4(s4)
    addi s4, s4, 8
    bltu s4, s5, again
    ebreak
