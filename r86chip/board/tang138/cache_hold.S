# Fill the issue queue before a late flags result stalls a store.
# The following jump must never overwrite bits of the held word.
.section .text
.option norvc
.global _start
_start:
    li s1, 0x2eaf18
    li s9, 0xc0
    li t1, -1
    li t2, 0x42
    sw t1, 0(s1)
    sw t2, 36(s1)
    li t0, 4
    j begin
back:
    addi t0, t0, -1
    beqz t0, exit
begin:
    li a0, 0
    li s10, -1
    srli a1, s9, 1
    andi a1, a1, 0x1c
    add a1, s1, a1
    lw a1, 0(a1)
    lw a2, 36(s1)
    li a0, 0
    and a1, a1, s10
    ori a2, a2, 2
    .insn r 0x0b, 0, 9, zero, a1, a0
    .insn r 0x0b, 5, 0, a0, a2, zero
    sw a0, 36(s1)
    j back
exit:
    ebreak
