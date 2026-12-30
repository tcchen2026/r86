# Nano scanout test. Publish 256 distinct colors, enable video, then
# fill VRAM through the data cache while scanout is reading it.
.section .text
.global _start
.option norvc
_start:
    li t0, 0x80000010
    li t1, 0
    li t2, 256
palette:
    slli a0, t1, 24
    xori a1, t1, 255
    slli a1, a1, 16
    or a0, a0, a1
    andi a1, t1, 15
    slli a1, a1, 12
    or a0, a0, a1
    or a0, a0, t1
    sw a0, 0(t0)
    addi t1, t1, 1
    bne t1, t2, palette
    li t1, (768 << 6) | 32
    sw t1, 4(t0)
    li t0, 0x300000
    li t1, 0x3c0000
    li t2, 0x03020100
    li t3, 0x01010101
fill:
    srli a0, t0, 10
    xor a0, a0, t0
    andi a0, a0, 255
    mul a0, a0, t3
    xor a0, a0, t2
    sw a0, 0(t0)
    addi t0, t0, 4
    bne t0, t1, fill
    ebreak
