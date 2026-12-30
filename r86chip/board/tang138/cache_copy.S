# Mixed fills and dirty evictions from a cold cache. Run as a separate
# reset-vector image to preserve the failing store and fetch alignment.
.section .text
.global _start
.option norvc
_start:
    li s0, 0x1921c0
    li s1, 0x4681a0
    li s2, 0x468fa0
    li s3, 0x522000
    li s4, 64
    li s5, 0x1f635775
    li s6, 0x698759ab
    li s7, 0x2000

    # Repeat a 512-byte pattern over 64 KiB. Read at a different offset
    # and copy seven 8 KiB blocks in reverse order to another region.
pass:
    mv a0, s0
    addi a3, a0, 512
    mv a1, s5
make:
    sw a1, 0(a0)
    add a1, a1, s6
    addi a0, a0, 4
    bne a0, a3, make
    mv a0, s1
    li t0, 128
put:
    mv a1, s0
    addi a3, a0, 512
    jal ra, copy
    addi t0, t0, -1
    bnez t0, put
    mv t0, s3
    mv a1, s2
    li t1, 7
reverse:
    mv a0, t0
    add a3, a0, s7
    jal ra, copy
    sub t0, t0, s7
    addi t1, t1, -1
    bnez t1, reverse

    # Evict the Nano data cache. Each pass checks both copies and
    # changes the pattern so the previous pass cannot satisfy a read.
    li t0, 0x650000
    li t1, 0x660000
evict:
    lw t2, 0(t0)
    addi t0, t0, 32
    bne t0, t1, evict
    mv t5, s1
    mv a0, s1
    li t1, 0x10000
    add a3, a0, t1
    mv a1, s5
    jal ra, verify
    mv a1, s5
    mv t0, s2
    sub t0, t0, s1
    andi t0, t0, 511
    li t5, 0x516000
    sub t5, t5, t0
    srli t0, t0, 2
    mul t0, t0, s6
    add a1, a1, t0
    li a0, 0x516000
    li a3, 0x524000
    jal ra, verify
    addi s5, s5, 29
    not s5, s5
    addi s4, s4, -1
    bnez s4, pass
    li a0, 0
    j finish

copy:
    lw a7, 0(a1)
    sw a7, 0(a0)
    addi a0, a0, 4
    addi a1, a1, 4
    bltu a0, a3, copy
    ret

    # t5 is the address at which the first pattern word would occur.
verify:
    sub t4, a0, t5
    andi t4, t4, 511
    lw a2, 0(a0)
    bne a1, a2, finish
    add a1, a1, s6
    li t3, 508
    bne t4, t3, next
    mv a1, s5
next:
    addi a0, a0, 4
    bltu a0, a3, verify
    ret

    # A bad read leaves its address, expected word, observed word and
    # remaining pass count. Address and count are zero on success.
finish:
    sw a0, 0(zero)
    sw a1, 4(zero)
    sw a2, 8(zero)
    sw s4, 12(zero)
    ebreak
