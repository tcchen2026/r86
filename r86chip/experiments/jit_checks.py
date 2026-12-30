#!/usr/bin/env python3
"""Exercise same-core JIT validity, fault boundaries and timer interrupts.

Use a --jit build of tinycore.py as --template. The same RV firmware is run with
JIT disabled/enabled on the ISS and optionally on the cached RTL. These are synthetic protected-mode
guests, distinct from the TinyCore boot gate; each guest checks its own results.
"""
import argparse
import json
from pathlib import Path
import os
import shutil
import struct
import subprocess

import system_rtl

ROOT = Path(__file__).resolve().parents[2]
OUT = ROOT / "r86chip/experiments/out/jit-checks"
PAGING = """
    cld
    mov edi, 0x4000
    mov eax, 3
    mov ecx, 1024
.page:
    stosd
    add eax, 4096
    loop .page
    mov dword [0x3000], 0x4003
    mov dword [0x3004], 0x5003
    mov dword [0x5004], 0x1003
    mov eax, 0x3000
    mov cr3, eax
    mov eax, cr0
    or eax, 0x80000000
    mov cr0, eax
"""
SMC = """
    mov ecx, 96
.warm:
    call target
    cmp eax, 1
    jne fail
    dec ecx
    jnz .warm
    mov byte [target + ALIAS + 1], 7
    mov ecx, 96
.changed:
    call target
    cmp eax, 7
    jne fail
    dec ecx
    jnz .changed
    jmp success
target:
    mov eax, 1
    ret
"""
REMAP = """
    mov byte [0x8000], 0xb8
    mov dword [0x8001], 1
    mov byte [0x8005], 0xc3
    mov byte [0x9000], 0xb8
    mov dword [0x9001], 2
    mov byte [0x9005], 0xc3
    mov ecx, 96
.warm:
    call 0x8000
    cmp eax, 1
    jne fail
    dec ecx
    jnz .warm
    mov dword [0x4020], 0x9003
    invlpg [0x8000]
    mov ecx, 96
.new_mapping:
    call 0x8000
    cmp eax, 2
    jne fail
    dec ecx
    jnz .new_mapping
    jmp success
"""
NEGATIVE = """
    ; BSWAP stays interpreted; replacing it must retire a negatively cached entry.
    mov word [0x8000], 0xc80f
    mov byte [0x8002], 0xc3
    mov ecx, 96
.warm:
    mov eax, 7
    call 0x8000
    cmp eax, 0x07000000
    jne fail
    dec ecx
    jnz .warm
    mov word [0x8000], 0x9090
    mov ecx, 96
.changed:
    mov eax, 7
    call 0x8000
    cmp eax, 7
    jne fail
    dec ecx
    jnz .changed
    jmp success
"""

IMMEDIATE_BORROW = """
    mov eax, 0x1234ffff
    mov ecx, 96
.warm:
    call target
    jc fail
    jnz fail
    cmp eax, 0x1234ffff
    jne fail
    dec ecx
    jnz .warm
    jmp success
target:
    cmp ax, byte -1
    ret
"""


def interrupt_tables(vector, handler):
    # Match enter_protected_flat's cached CS=0x10 and SS=0x18. Install actual
    # descriptors so exception delivery and IRET exercise shared x86 semantics.
    return f"""
    mov dword [0x6010], 0x0000ffff
    mov dword [0x6014], 0x00cf9b00
    mov dword [0x6018], 0x0000ffff
    mov dword [0x601c], 0x00cf9300
    mov word [0x6200], 31
    mov dword [0x6202], 0x6000
    lgdt [0x6200]
    mov word [0x7000 + {vector}*8], {handler}
    mov word [0x7002 + {vector}*8], 0x10
    mov word [0x7004 + {vector}*8], 0x8e00
    mov word [0x7006 + {vector}*8], 0
    mov word [0x6208], 2047
    mov dword [0x620a], 0x7000
    lidt [0x6208]
"""


FAULT = """
    mov dword [0x5800], 0xa003
    mov dword [0xa000], 0x11223344
    mov ecx, 96
.warm:
    call target
    cmp ebx, 0x11223344
    jne fail
    dec ecx
    jnz .warm
    mov dword [0x5800], 0
    invlpg [0x600000]
    mov ebx, 0xdecafbad
    call target
    cmp dword [0x10000], 1
    jne fail
    cmp eax, 0x80000000
    jne fail
    cmp ebx, 0x11223344
    jne fail
    jmp success
target:
    mov eax, 0x7fffffff
    add eax, 1
faulting:
    mov ebx, [0x600000]
    ret
fault_handler:
    cmp eax, 0x80000000
    jne fail
    cmp ebx, 0xdecafbad
    jne fail
    cmp dword [esp], 0
    jne fail
    cmp dword [esp+4], faulting
    jne fail
    push eax
    mov eax, cr2
    cmp eax, 0x600000
    jne fail
    mov eax, [esp+16]
    and eax, 0x8d5
    cmp eax, 0x894
    jne fail
    pop eax
    inc dword [0x10000]
    mov dword [0x5800], 0xa003
    invlpg [0x600000]
    add esp, 4
    iretd
"""
FETCH_FAULT = """
    ; INC EAX fits the first page; MOV EDX,imm32 crosses into the next.
    mov word [0x8ffc], 0xba40
    mov dword [0x8ffe], 0x12345678
    mov byte [0x9002], 0xc3
    mov ecx, 96
.warm:
    mov eax, 0x7fffffff
    call 0x8ffc
    cmp edx, 0x12345678
    jne fail
    dec ecx
    jnz .warm
    mov dword [0x4024], 0
    invlpg [0x9000]
    mov eax, 0x7fffffff
    mov edx, 0xdecafbad
    stc
    call 0x8ffc
    cmp dword [0x10000], 1
    jne fail
    cmp eax, 0x80000000
    jne fail
    cmp edx, 0x12345678
    jne fail
    jmp success
fault_handler:
    cmp eax, 0x80000000
    jne fail
    cmp edx, 0xdecafbad
    jne fail
    ; Assert non-present, supervisor, non-write, non-reserved fault bits.
    ; The shared model also reports its instruction-fetch classification.
    test dword [esp], 0xf
    jne fail
    cmp dword [esp+4], 0x8ffd
    jne fail
    push eax
    mov eax, cr2
    cmp eax, 0x9000
    jne fail
    mov eax, [esp+16]
    and eax, 0x8d5
    cmp eax, 0x895
    jne fail
    pop eax
    inc dword [0x10000]
    mov dword [0x4024], 0x9003
    invlpg [0x9000]
    add esp, 4
    iretd
"""
TIMER = """
    mov al, 0x11
    out 0x20, al
    mov al, 0x20
    out 0x21, al
    mov al, 4
    out 0x21, al
    mov al, 1
    out 0x21, al
    mov al, 0xfe
    out 0x21, al
    mov al, 0xff
    out 0xa1, al
    mov al, 0x34
    out 0x43, al
    mov al, 16
    out 0x40, al
    mov al, 0
    out 0x40, al
    ; Warm while IF=0 until IRQ0 is pending. STI must inhibit delivery for
    ; exactly the following instruction, even when the next entry is hot.
    mov ecx, 64
    mov edi, 0
    mov ebx, 0
.warm:
    add edi, 1
    add edi, 2
    sub edi, 1
    dec ecx
    jnz .warm
    sti
    mov ebx, 0x12345678
irq_start:
    mov eax, 0
    mov ecx, 2048
.loop:
    add eax, 1
    add eax, 2
    sub eax, 1
    dec ecx
    jnz .loop
    cli
    cmp eax, 4096
    jne fail
    cmp dword [0x10000], 4
    jb fail
    jmp success
irq_handler:
    pushad
    cmp dword [0x10000], 0
    jne .subsequent
    cmp ebx, 0x12345678
    jne fail
    cmp dword [esp+32], irq_start
    jne fail
.subsequent:
    inc dword [0x10000]
    mov al, 0x20
    out 0x20, al
    popad
    iretd
"""
CASES = {
    "cold": "times 64 nop\njmp success\n",
    # Preserve CMP's flags through aliased byte/word moves and all Zba scales.
    # Repeated entries ensure these execute in generated blocks after warming.
    "lanes-scaled-branches": """
    mov ecx, 96
.loop:
    mov eax, 0xa1b2c3d4
    mov ebx, 0x10203040
    mov esi, 0x80000001
    cmp esi, 0x80000002
    mov ah, al
    mov al, ah
    mov bl, al
    mov ax, bx
    lea edx, [esi+esi*2]
    lea edi, [esi+esi*4]
    lea esi, [esi+esi*8-8]
    jnc fail
    jz fail
    jo fail
    jnp fail
    jns fail
    cmp eax, 0xa1b230d4
    jne fail
    cmp edx, 0x80000003
    jne fail
    cmp edi, 0x80000005
    jne fail
    cmp esi, 0x80000001
    jne fail
    dec ecx
    jnz .loop
    jmp success
""",
    "smc": "%define ALIAS 0\n" + SMC,
    "physical-alias": "%define ALIAS 0x400000\n" + PAGING + SMC,
    "invlpg-remap": PAGING + REMAP,
    "negative-cache": NEGATIVE,
    "immediate-borrow": IMMEDIATE_BORROW,
    "precise-page-fault": interrupt_tables(14, "fault_handler") + PAGING + FAULT,
    "cross-page-fetch": interrupt_tables(14, "fault_handler") + PAGING + FETCH_FAULT,
    "timer-boundary": interrupt_tables(32, "irq_handler") + TIMER,
}


# Cross-page XJT entries must expire on both explicit and physical remapping.
CASES["cr3-remap"] = PAGING + REMAP.replace("invlpg [0x8000]", "mov eax, cr3\n    mov cr3, eax")

# A missing page must leave both the arithmetic destination and flags
# untouched. Retry the unaligned load once, then use an aliased high byte.
CASES["indexed-load-restart"] = interrupt_tables(14, "fault_handler") + PAGING + """
    mov dword [0x5800], 0xa003
    mov dword [0xa001], 0x11223344
    mov ebx, 0x5ffff5
    mov ecx, 1
    mov esi, 96
.warm:
    call target
    dec esi
    jnz .warm
    mov dword [0x5800], 0
    invlpg [0x600000]
    call target
    cmp dword [0x10000], 1
    jne fail
    jmp success
target:
    mov eax, 0x7fffffff
    add eax, 1
faulting:
    add eax, [ebx+ecx*4+8]
    jo fail
    cmp eax, 0x91223344
    jne fail
    stc
    mov ah, [ebx+ecx*4+10]
    jnc fail
    cmp ah, [ebx+ecx*4+10]
    jne fail
    cmp eax, 0x91222244
    jne fail
    ret
fault_handler:
    cmp eax, 0x80000000
    jne fail
    cmp dword [esp], 0
    jne fail
    cmp dword [esp+4], faulting
    jne fail
    mov edx, cr2
    cmp edx, 0x600001
    jne fail
    mov edx, [esp+12]
    and edx, 0x8d5
    cmp edx, 0x894
    jne fail
    inc dword [0x10000]
    mov dword [0x5800], 0xa003
    invlpg [0x600000]
    add esp, 4
    iretd
"""
# Both BSWAP and operand-size RET are negative entries on this page. Unlike a
# native RET, they never install a jump proof there. INVLPG still expires them.
CASES["negative-invlpg"] = PAGING + """
    mov word [0x8000], 0xc80f
    mov word [0x8002], 0xc366
    mov byte [0x9000], 0xb8
    mov dword [0x9001], 2
    mov word [0x9005], 0xc366
    mov ecx, 96
.warm:
    mov eax, 7
    call 0x8000
    add esp, 2
    cmp eax, 0x07000000
    jne fail
    dec ecx
    jnz .warm
    mov dword [0x4020], 0x9003
    invlpg [0x8000]
    mov ecx, 96
.remapped:
    call 0x8000
    add esp, 2
    cmp eax, 2
    jne fail
    dec ecx
    jnz .remapped
    jmp success
"""
# Revisit one compiled OUT with a PIC port and then with the A20 gate.
# The unsupported write must run once at its original EIP in the interpreter.
CASES["out-dx"] = """
    mov esp, 0x90000             ; RET must see the same slot with A20 off.
    mov dword [0x8000], 1
    mov dword [0x108000], 2
    mov edx, 0xabcd0021
    mov ecx, 96
.loop:
    mov eax, 0xcafeba00
    or al, cl
    mov ebx, eax
    call .write
    xor al, al
    in al, dx
    cmp eax, ebx
    jne fail
    dec ecx
    jnz .loop
    mov dx, 0x92
    xor eax, eax
    call .write
    cmp dword [0x108000], 1
    jne fail
    mov al, 2
    call .write
    cmp dword [0x108000], 2
    jne fail
    jmp success
.write:
    out dx, al
    ret
"""

CASES["a20-remap"] = """
    mov byte [0x8000], 0xb8
    mov dword [0x8001], 1
    mov byte [0x8005], 0xc3
    mov byte [0x108000], 0xb8
    mov dword [0x108001], 2
    mov byte [0x108005], 0xc3
    mov ecx, 96
.warm:
    call 0x108000
    cmp eax, 2
    jne fail
    dec ecx
    jnz .warm
    xor eax, eax
    out 0x92, al
    mov ecx, 96
.alias:
    call 0x108000
    cmp eax, 1
    jne fail
    dec ecx
    jnz .alias
    mov al, 2
    out 0x92, al
    jmp success
"""


# Runtime-specific service boundaries added with resident memory/stack lowering.
CASES["split-stack-call"] = """
    mov ecx, 64
.loop:
    mov ebp, esp
    mov esp, 0x200002
    mov eax, 0x89abcdef
    call target
    cmp esp, 0x200002
    jne fail
    cmp edx, 0x89abcdef
    jne fail
    mov esp, ebp
    dec ecx
    jnz .loop
    jmp success
target:
    push eax
    pop edx
    ret
"""
CASES["based-fs-reload"] = """
    mov dword [0x6020], 0x000000ff
    mov dword [0x6024], 0x00409301
    mov word [0x6200], 39
    mov dword [0x6202], 0x6000
    lgdt [0x6200]
    mov dword [0x10080], 0x12345678
    mov dword [0x20080], 0x89abcdef
    mov ax, 0x20
    mov fs, ax
    mov ecx, 96
.first:
    call target
    cmp edx, 0x12345678
    jne fail
    dec ecx
    jnz .first
    mov dword [0x6024], 0x00409302
    mov fs, ax
    mov ecx, 96
.second:
    call target
    cmp edx, 0x89abcdef
    jne fail
    dec ecx
    jnz .second
    jmp success
target:
    mov edx, [fs:0x80]
    ret
"""
# The first six stores would fit. The missing page is needed only by
# the last two slots. Keep sentinels below the four-word fault frame.
CASES["pushad-restart"] = interrupt_tables(14, "fault_handler") + PAGING + """
    mov esp, 0x9018
    mov ecx, 96
    mov edi, 0x11223344
target:
    pushad
    xor edi, edi
    popad
    cmp edi, 0x11223344
    jne fail
    cmp esp, 0x9018
    jne fail
    dec ecx
    jnz target
    cmp dword [0x10000], 1
    je success
    mov dword [0x9004], 0xfeedcafe
    mov dword [0x9000], 0xabcd1234
    mov dword [0x4020], 0
    invlpg [0x8000]
    mov ecx, 1
    jmp target
fault_handler:
    cmp esp, 0x9008
    jne fail
    cmp dword [esp], 2
    jne fail
    cmp dword [esp+4], target
    jne fail
    cmp dword [0x9004], 0xfeedcafe
    jne fail
    cmp dword [0x9000], 0xabcd1234
    jne fail
    mov edx, cr2
    cmp edx, 0x8ffc
    jne fail
    inc dword [0x10000]
    mov dword [0x4020], 0x8003
    invlpg [0x8000]
    add esp, 4
    iretd
"""

# Enter through the same CS while changing descriptors behind the same
# selector. Dword slot size does not give PUSH FS a dword store.
CASES["resident-selectors"] = PAGING + """
    mov dword [0x6020], 0x000000ff
    mov dword [0x6024], 0x00409301
    mov word [0x6200], 39
    mov dword [0x6202], 0x6000
    lgdt [0x6200]
    mov dword [0x10080], 0x11223344
    mov dword [0x20080], 0x55667788
    mov eax, 0xdead0020
    mov ebx, 0x11223344
    mov ecx, 192
.loop:
    mov fs, ax
    mov dword [esp-4], 0xfeedcafe
    push fs
    cmp dword [esp], 0xfeed0020
    jne fail
    pop gs
    mov edx, gs
    cmp edx, 0x20
    jne fail
    cmp ebx, [gs:0x80]
    jne fail
    cmp ecx, 96
    jne .next
    mov dword [0x6024], 0x00409202
    mov ebx, 0x55667788
.next:
    dec ecx
    jnz .loop
    test byte [0x6025], 1
    jz fail
    cmp esp, 0x200000
    jne fail
    jmp success
"""

CASES["carry-double-shift"] = """
    mov esi, 96
.warm:
    mov eax, 0x80000001
    mov edx, 3
    mov ebx, 0x1234c002
    mov ecx, 1
    shrd eax, edx, cl
    jnc fail
    jo fail
    rcr bl, 1
    jc fail
    jno fail
    rcl bh, 1
    jnc fail
    jo fail
    shld ecx, eax, cl
    jc fail
    cmp ecx, 3
    jne fail
    cmp ebx, 0x12348081
    jne fail
    mov ecx, 32
    stc
    shrd eax, edx, cl
    jnc fail
    cmp eax, 0xc0000000
    jne fail
    shld edx, eax, 4
    cmp edx, 0x3c
    jne fail
    mov byte [0x8001], 3
    stc
    rcr byte [0x8001], 1
    jnc fail
    cmp byte [0x8001], 0x81
    jne fail
    dec esi
    jnz .warm
    jmp success
"""

CASES["shift-cl-readonly"] = PAGING + """
    mov dword [0xa000], 1
    mov eax, cr0
    or eax, 0x10000
    mov cr0, eax
    mov ebx, 0x9ffc
    mov ecx, 1
    mov esi, 96
.loop:
    mov dword [0xa000], 1
    call target
    cmp dword [0xa000], 2
    jne fail
    call rotate
    cmp dword [0xa000], 1
    jne fail
    dec esi
    jnz .loop
    mov dword [0x4028], 0xa001
    invlpg [0xa000]
    mov ecx, 32
    stc
    call target
    jnc fail
    mov ecx, 8
    call rotate
    jnc fail
    cmp dword [0xa000], 1
    jne fail
    test byte [0x4028], 0x40
    jnz fail
    jmp success
target:
    shl dword [ebx+4], cl
    ret
rotate:
    ror byte [ebx+4], cl
    jc fail
    rol byte [ebx+4], 8
    ret
"""

CASES["rmw-write-fault"] = interrupt_tables(14, "fault_handler") + PAGING + """
    mov dword [0x5800], 0xa003
    mov dword [0xa000], 7
    mov eax, cr0
    or eax, 0x10000
    mov cr0, eax
    mov ecx, 96
.warm:
    call target
    dec ecx
    jnz .warm
    mov dword [0x5800], 0xa001
    invlpg [0x600000]
    call target
    cmp dword [0x10000], 1
    jne fail
    cmp dword [0xa000], 104
    jne fail
    jmp success
target:
    mov eax, 0x7fffffff
    stc
    inc eax
faulting:
    add dword [0x600000], byte 1
    ret
fault_handler:
    cmp eax, 0x80000000
    jne fail
    cmp dword [esp], 3
    jne fail
    cmp dword [esp+4], faulting
    jne fail
    cmp dword [0xa000], 103
    jne fail
    push eax
    mov eax, [esp+16]
    and eax, 0x8d5
    cmp eax, 0x895
    jne fail
    pop eax
    inc dword [0x10000]
    mov dword [0x5800], 0xa003
    invlpg [0x600000]
    add esp, 4
    iretd
"""


# The high dword of a previously hot pair becomes read-only. Its fault
# must precede the low store, either register update and ZF publication.
CASES["cmpxchg8b-high-fault"] = interrupt_tables(14, "fault_handler") + PAGING + """
    mov dword [0x5800], 0xa003
    mov dword [0x5804], 0xb003
    mov dword [0xaffc], 7
    mov dword [0xb000], 9
    mov eax, cr0
    or eax, 0x10000
    mov cr0, eax
    mov esi, 96
    mov ebx, 7
    mov ecx, 9
.warm:
    call target
    dec esi
    jnz .warm
    mov dword [0x5804], 0xb001
    invlpg [0x601000]
    mov ebx, 5
    mov ecx, 6
    call target
    jnz fail
    cmp dword [0x10000], 1
    jne fail
    cmp dword [0xaffc], 5
    jne fail
    cmp dword [0xb000], 6
    jne fail
    jmp success
target:
    mov eax, 7
    mov edx, 9
    test eax, eax
faulting:
    lock cmpxchg8b [0x600ffc]
    ret
fault_handler:
    cmp eax, 7
    jne fail
    cmp edx, 9
    jne fail
    cmp dword [esp], 3
    jne fail
    cmp dword [esp+4], faulting
    jne fail
    test dword [esp+12], 64
    jnz fail
    cmp dword [0xaffc], 7
    jne fail
    cmp dword [0xb000], 9
    jne fail
    mov edi, cr2
    cmp edi, 0x601000
    jne fail
    inc dword [0x10000]
    mov dword [0x5804], 0xb003
    invlpg [0x601000]
    add esp, 4
    iretd
"""

# A short loop crosses budgets. Rewrite only the taken target of a hot
# comparison and run the unchanged caller again.
CASES["compare-link"] = """
    mov esi, 1
.round:
    mov ecx, 96
.again:
    mov edx, 0x7ff0
.count:
    inc dx
    cmp dx, 0x8000
    jb .count
    jne fail
    jc fail
    mov eax, 0x12ab
    mov ebx, 0x12
    call compare
    cmp eax, esi
    jne fail
    dec ecx
    jnz .again
    inc esi
    cmp esi, 3
    je success
    mov [hit + 1], esi
    jmp .round
compare:
    cmp ah, bl
    je hit
    jmp fail
hit:
    mov eax, 1
    jne fail
    ret
"""

# Five entries in the same four-way set. An evicted entry can still have
# live callers until the arena or its backing page is retired.
CASES["link-collision"] = """
    mov dword [0x2000], 0xc301c083
    mov dword [0x6085], 0xc302c083
    mov dword [0xa10a], 0xc303c083
    mov dword [0xe18f], 0xc304c083
    mov dword [0x12214], 0xc305c083
    xor eax, eax
    mov edx, 6
.round:
""" + "".join(f"""
    mov ecx, 96
.warm{pc}:
    call {pc}
    dec ecx
    jnz .warm{pc}
""" for pc in (0x2000, 0x6085, 0xa10a, 0xe18f, 0x12214)) + """
    dec edx
    jnz .round
    cmp eax, 8640
    jne fail
    jmp success
"""


# Windows 2000 clears A on a dirty page after a read. Its first store
# needs a write proof, even though the read mapping can stay resident.
CASES["first-write-after-clear"] = PAGING + """
    mov dword [0x5800], 0xa063
    mov ecx, 96
.read:
    mov ebx, [0x600000]
    dec ecx
    jnz .read
    and byte [0x5800], 0xdf
    mov [0x600000], ebx
    test byte [0x5800], 0x20
    jz fail
    jmp success
"""

# An interpreted XLAT fills a colliding software row. A stale hardware
# translation would still read the previous mapping through a linked block.
CASES["data-eviction"] = PAGING + """
    mov dword [0x300c], 0xc003
    mov dword [0xc800], 0xd063
    mov dword [0x5800], 0xa063
    mov dword [0xa000], 11
    mov dword [0xb000], 22
    mov ecx, 96
.read:
    call read
    cmp edx, 11
    jne fail
    dec ecx
    jnz .read
    mov dword [0x5800], 0xb063
    mov ebx, 0xe00000
    xor eax, eax
    xlatb
    call read
    cmp edx, 22
    jne fail
    jmp success
read:
    mov edx, [0x600000]
    ret
"""

# Win98 loads the same 32-bit expand-down descriptor into SS, DS and ES.
# Exercise a nonzero lower bound and reject equality at the load itself.
CASES["expand-down"] = interrupt_tables(13, "fault_handler") + """
    mov dword [0x6020], 0x0000ee60
    mov dword [0x6024], 0x00409700
    mov word [0x6200], 39
    lgdt [0x6200]
    mov ax, 0x20
    mov ds, ax
    mov es, ax
    mov ss, ax
    mov edi, 0xee61
    mov ecx, 96
.loop:
    mov dword [es:edi], 0x01234567
    call read
    cmp edx, 0x01234567
    jne fail
    dec ecx
    jnz .loop
    dec edi
    call read
    cmp dword [0x10000], 1
    jne fail
    jmp success
read:
    mov edx, [edi]
    ret
fault_handler:
    cmp dword [esp], 0
    jne fail
    cmp dword [esp+4], read
    jne fail
    inc dword [0x10000]
    inc edi
    add esp, 4
    iretd
"""


USER_SETUP = (interrupt_tables(14, "fault_handler")
              + PAGING.replace("mov eax, 3", "mov eax, 7")
                      .replace("0x4003", "0x4007").replace("0x5003", "0x5007")
              + """
    ; Add ring-3 code/data and a 32-bit TSS to the real descriptor table.
    mov dword [0x6020], 0x0000ffff
    mov dword [0x6024], 0x00cffb00
    mov dword [0x6028], 0x0000ffff
    mov dword [0x602c], 0x00cff300
    mov dword [0x6030], 0xb0000067
    mov dword [0x6034], 0x00008900
    mov word [0x6200], 55
    lgdt [0x6200]
    mov dword [0xb004], 0x1f0000
    mov word [0xb008], 0x18
    mov word [0xb066], 0x68
    mov ax, 0x30
    ltr ax
""")
ENTER_USER = """
    push dword 0x2b
    push dword 0x200000
    push dword 2
    push dword 0x23
    push dword user_start
    iretd
user_start:
    mov ax, 0x2b
    mov ds, ax
    mov es, ax
"""


# Remap the user's warm page while CPL 0 is active. The final return
# probes a warm supervisor page from the same user load instruction.
CASES["cpl-data"] = USER_SETUP + """
    mov word [0x7180], service
    mov dword [0x7182], 0xee000010
    mov word [0x7186], 0
    mov dword [0x5800], 0xa003
    mov dword [0x5804], 0xc007
    mov dword [0xa000], 0
    mov dword [0xc000], 0x11223344
    mov dword [0xd000], 0x55667788
    mov esi, 0x601000
    mov edi, 0x11223344
    xor ebp, ebp
""" + ENTER_USER + """
user_loop:
    mov ecx, 64
read_user:
    mov ebx, [esi]
    cmp ebx, edi
    jne bad
    dec ecx
    jnz read_user
    int 0x30
    jmp user_loop
bad:
    mov ebp, -1
    int 0x30
service:
    cmp ebp, 1
    ja fail
    mov ecx, 64
.warm:
    inc dword [0x600000]
    dec ecx
    jnz .warm
    inc ebp
    cmp ebp, 2
    je .supervisor
    mov dword [0x5804], 0xd007
    invlpg [0x601000]
    mov edi, 0x55667788
    iretd
.supervisor:
    mov esi, 0x600000
    mov ebx, 0xdecafbad
    iretd
fault_handler:
    cmp dword [esp], 5
    jne fail
    cmp dword [esp+4], read_user
    jne fail
    cmp dword [esp+8], 0x23
    jne fail
    cmp ebx, 0xdecafbad
    jne fail
    mov eax, cr2
    cmp eax, 0x600000
    jne fail
    cmp dword [0xa000], 128
    jne fail
    jmp success
"""


# While the user jump is inactive, remap it, then write its code through
# an alias. The last call must fault on a page warmed only by the kernel.
CASES["cpl-jump"] = USER_SETUP + """
    mov word [0x7180], service
    mov dword [0x7182], 0xee000010
    mov word [0x7186], 0
    mov byte [0x9000], 0xb8
    mov dword [0x9001], 1
    mov byte [0x9005], 0xc3
    mov byte [0xa000], 0xb8
    mov dword [0xa001], 2
    mov byte [0xa005], 0xc3
    mov dword [0x5800], 0xc003
    mov byte [0xc000], 0xc3
    mov edx, 0x9000
    mov edi, 1
""" + ENTER_USER + """
.next:
    mov ecx, 96
.warm:
    call edx
    cmp eax, edi
    jne .bad
    dec ecx
    jnz .warm
    int 0x30
    jmp .next
.bad:
    xor edi, edi
    int 0x30
service:
    cmp edi, 1
    je .remap
    cmp edi, 2
    je .patch
    cmp edi, 3
    jne fail
    mov edx, 0x600000
    mov ecx, 96
.supervisor:
    call edx
    dec ecx
    jnz .supervisor
    inc edi
    iretd
.remap:
    mov dword [0x4024], 0xa007
    invlpg [0x9000]
    inc edi
    iretd
.patch:
    mov dword [0xa001], 3
    inc edi
    iretd
fault_handler:
    cmp edi, 4
    jne fail
    cmp dword [esp], 5
    jne fail
    cmp dword [esp+4], 0x600000
    jne fail
    cmp dword [esp+8], 0x23
    jne fail
    mov eax, cr2
    cmp eax, 0x600000
    jne fail
    jmp success
"""


# A 16-bit caller enters a 32-bit interrupt gate. Later the 32-bit
# caller temporarily uses a 16-bit stack. The instruction after MOV SS
# belongs to the interrupt shadow even when the JIT becomes eligible.
CASES["resume-cs32"] = interrupt_tables(0x30, "handler") + """
    mov dword [0x6020], 0x0000ffff
    mov dword [0x6024], 0x00009b00
    mov dword [0x6028], 0x0000ffff
    mov dword [0x602c], 0x00009300
    mov word [0x6200], 47
    lgdt [0x6200]
    mov esp, 0xf000
    xor ebx, ebx
    xor edx, edx
    mov ecx, 96
    jmp 0x20:legacy
bits 16
legacy:
    int 0x30
    dec cx
    jnz legacy
    push word 0x10
    push word resumed
    retf
bits 32
handler:
    inc ebx
    add edx, ebx
    iretd
resumed:
    cmp ebx, 96
    jne fail
    cmp edx, 4656
    jne fail
    mov ecx, 96
    xor edi, edi
.stack:
    mov ax, 0x28
    mov ss, ax
    mov ax, 0x18
    mov ss, ax
    inc edi
    add edx, edi
    dec ecx
    jnz .stack
    cmp edi, 96
    jne fail
    cmp edx, 9312
    jne fail
    cmp esp, 0xf000
    jne fail
    jmp success
"""


# A warm near RET must leave ESP unchanged on a CS limit fault. The
# descriptor has D=1 and a byte limit, as opposed to a 16-bit code segment.
CASES["bounded-cs"] = interrupt_tables(13, "fault_handler") + """
    mov dword [0x6020], 0x00001fff
    mov dword [0x6024], 0x00409b00
    mov word [0x6200], 39
    lgdt [0x6200]
    jmp 0x20:bounded
bounded:
    mov ecx, 96
.warm:
    call target
    dec ecx
    jnz .warm
    push dword 0x2000
    jmp target
target:
    inc ebx
    ret
fault_handler:
    cmp dword [esp], 0
    jne fail
    cmp dword [esp+4], target+1
    jne fail
    cmp dword [esp+16], 0x2000
    jne fail
    cmp ebx, 97
    jne fail
    jmp success
"""

CASES["control-flags"] = """
    mov ecx, 96
.loop:
    stc
    std
    pushfd
    cld
    clc
    popfd
    jnc fail
    pushfd
    pop eax
    and eax, 0x601
    cmp eax, 0x401
    jne fail
    cld
    sti
    pushfd
    cli
    pop eax
    test eax, 0x200
    jz fail
    dec ecx
    jnz .loop
    jmp success
"""


# The displacement is a live fetch on the second page. Rewrite it through
# the data view and then remove that page on an untaken branch.
CASES["split-branch"] = interrupt_tables(14, "fault_handler") + PAGING + """
    mov word [0x8ffe], 0x850f
    mov dword [0x9000], 0x10
    mov byte [0x9004], 0xc3
    mov word [0x9014], 0xc340
    mov word [0x9024], 0xc343
    xor eax, eax
    xor ebx, ebx
    mov ecx, 96
.loop:
    test ecx, ecx
    call 0x8ffe
    dec ecx
    jnz .loop
    cmp eax, 96
    jne fail
    mov dword [0x9000], 0x20
    test eax, eax
    call 0x8ffe
    cmp ebx, 1
    jne fail
    mov dword [0x4024], 0
    invlpg [0x9000]
    xor ecx, ecx
    call 0x8ffe
    cmp ebx, 1
    jne fail
    cmp dword [0x10000], 1
    jne fail
    jmp success
fault_handler:
    cmp dword [esp+4], 0x8ffe
    jne fail
    mov eax, cr2
    cmp eax, 0x9000
    jne fail
    inc dword [0x10000]
    mov dword [0x4024], 0x9003
    invlpg [0x9000]
    add esp, 4
    iretd
"""

# The ModR/M byte comes from the next code page. Remap that page
# without touching the opcode, then revoke its execute translation.
CASES["split-modrm"] = interrupt_tables(14, "fault_handler") + PAGING + """
    mov byte [0x8fff], 0x33
    mov word [0x9000], 0xc3c0
    mov word [0xa000], 0xc3db
    mov ecx, 96
.loop:
    mov eax, 77
    mov ebx, 11
    call 0x8fff
    test eax, eax
    jnz fail
    cmp ebx, 11
    jne fail
    dec ecx
    jnz .loop
    mov dword [0x4024], 0xa003
    invlpg [0x9000]
    mov eax, 77
    call 0x8fff
    cmp eax, 77
    jne fail
    test ebx, ebx
    jnz fail
    mov dword [0x4024], 0
    invlpg [0x9000]
    call 0x8fff
    test eax, eax
    jnz fail
    cmp dword [0x10000], 1
    jne fail
    jmp success
fault_handler:
    cmp dword [esp+4], 0x8fff
    jne fail
    cmp eax, 77
    jne fail
    mov edi, cr2
    cmp edi, 0x9000
    jne fail
    inc dword [0x10000]
    mov dword [0x4024], 0x9003
    invlpg [0x9000]
    add esp, 4
    iretd
"""

# Win2000 clears A on a dirty source page. A REP MOVS bulk miss on
# the destination walks BOTH pages even when the source is cached.
CASES["rep-paired-walk"] = PAGING + """
    mov dword [0x5800], 0xa063
    mov dword [0x5804], 0xb063
    mov dword [0xa000], 0xcafebabe
    mov edx, 96
.warm:
    call target
    dec edx
    jnz .warm
    and byte [0x5800], 0xdf
    invlpg [0x601000]
    call target
    test byte [0x5800], 0x20
    jz fail
    cmp dword [0xb000], 0xcafebabe
    jne fail
    jmp success
target:
    cld
    mov esi, 0x600000
    mov edi, 0x601000
    mov ecx, 14
    rep movsd
    ret
"""

# The shared interpreter walks both pages before rejecting an overlapping
# copy. A cached writable destination must not hide that A-bit update.
CASES["rep-overlap-walk"] = PAGING + """
    mov dword [0x5800], 0xa063
    mov edx, 96
.warm:
    call target
    dec edx
    jnz .warm
    mov dword [0x600010], 0xcafebabe
    and byte [0x5800], 0xdf
    call target
    test byte [0x5800], 0x20
    jz fail
    cmp dword [0x600000], 0xcafebabe
    jne fail
    jmp success
target:
    mov esi, 0x600010
    mov edi, 0x600000
    mov ecx, 16
    rep movsd
    ret
"""

# The caller and callee use the same fetch slot. A published jump or
# return cannot bypass the walk after the caller ages the target PTE.
CASES["execute-collision"] = PAGING + """
    mov dword [0x41180], 0xc3909043
    mov ecx, 256
    xor ebx, ebx
.again:
    and byte [0x4104], 0xdf
    call 0x41180
    test byte [0x4104], 0x20
    jz fail
    dec ecx
    jnz .again
    cmp ebx, 256
    jne fail
    jmp success
"""

# Refill the tail of a split jump after a conflicting fetch. A jump
# table flush still leaves the native caller running. Its self-INVLPG
# must requalify the very next instruction before a local link can run.
CASES["split-self-invlpg"] = PAGING + """
    mov dword [0x49000], 0xc3909090
    mov byte [0x8ffe], 0xe9
    mov dword [0x8fff], 0x8200-0x9003
    mov esi, old_page
    mov edi, 0x8200
    mov ecx, old_end-old_page
    rep movsb
    mov esi, new_page
    mov edi, 0xa200
    mov ecx, new_end-new_page
    rep movsb
    mov edx, 0x8063
    mov ecx, 192
.prime:
    call 0x8200
    dec ecx
    jnz .prime
    mov ecx, 192
.hot:
    call 0x8ffe
    dec ecx
    jnz .hot
    mov ecx, 288
    xor ebx, ebx
.again:
    ; Remap on the final visit without changing the call site.
    mov edx, ecx
    sub edx, 2
    shr edx, 31
    shl edx, 13
    or edx, 0x8063
    call 0x49000
    call 0x8ffe
    dec ecx
    jnz .again
    cmp ebx, 286
    jne fail
    jmp success
old_page:
    mov [0x4020], edx
    invlpg [0x8000]
    inc ebx
    ret
old_end:
new_page:
    mov [0x4020], edx
    invlpg [0x8000]
    dec ebx
    ret
new_end:
"""

# Watch code in one part of a page and store to another. Force a cold
# data row on each iteration. Its read grant must also survive a CR3
# reload when the page is global. No fetch can set A during the test.
CASES["watched-write-read"] = PAGING + """
    mov dword [0x3008], 0x6003
    mov dword [0x6024], 0xa063
    mov dword [0x9000], 0xc3909043
    mov ecx, 192
    xor ebx, ebx
.warm:
    call 0x9000
    dec ecx
    jnz .warm
    cmp ebx, 192
    jne fail
    mov eax, cr4
    or eax, 0x80
    mov cr4, eax
    mov edx, 512
.next:
    mov ecx, [0x809000]
    mov dword [0x4024], 0x9163
    mov [0x9e00], edx
    and byte [0x4024], 0xdf
    cmp [0x9e00], edx
    jne fail
    test byte [0x4024], 0x20
    jnz fail
    dec edx
    jnz .next
    mov eax, cr3
    mov cr3, eax
    cmp dword [0x9e00], 1
    jne fail
    test byte [0x4024], 0x20
    jnz fail
    jmp success
"""

# A write to a watched page cannot get a writable token. It must still
# displace the unrelated read translation in the same software TLB slot.
CASES["watched-write-collision"] = PAGING + """
    mov dword [0x3008], 0x6003
    mov dword [0x6004], 0xa023
    mov edx, 96
.warm:
    call target
    dec edx
    jnz .warm
    mov ebx, [0x801000]
    and byte [0x6004], 0xdf
    mov eax, 0xcafebabe
    mov edi, 0x1e00
    mov ecx, 8
    rep stosd
    cmp ebx, [0x801000]
    jne fail
    test byte [0x6004], 0x20
    jz fail
    mov ecx, 96
.scalar:
    and byte [0x6004], 0xdf
    mov [0x1e00], al
    cmp ebx, [0x801000]
    jne fail
    test byte [0x6004], 0x20
    jz fail
    and byte [0x6004], 0xdf
    mov [0x1e04], ax
    cmp ebx, [0x801000]
    jne fail
    test byte [0x6004], 0x20
    jz fail
    and byte [0x6004], 0xdf
    mov [0x1e08], eax
    cmp ebx, [0x801000]
    jne fail
    test byte [0x6004], 0x20
    jz fail
    dec ecx
    jnz .scalar
    cmp dword [0x1e1c], eax
    jne fail
    jmp success
target:
    inc ebx
    ret
"""

# A complete copy or fill updates indices once. Physical overlap and
# backwards copies retain the interpreter's element ordering.
CASES["rep-ranges"] = PAGING + """
    mov edx, 96
.loop:
    cld
    mov edi, 0xa000
    mov eax, 0x12345678
    mov ecx, 8
    rep stosd
    cmp edi, 0xa020
    jne fail
    mov edi, 0xb000
    mov esi, 0xa000
    mov ecx, 2
    rep movsd
    cmp esi, 0xa008
    jne fail
    cmp edi, 0xb008
    jne fail
    cmp dword [edi-4], 0x12345678
    jne fail
    mov esi, 0xb000
    mov edi, 0xb001
    mov ecx, 3
    rep movsb
    cmp dword [0xb000], 0x78787878
    jne fail
    std
    mov esi, 0xa002
    mov edi, 0xb002
    mov ecx, 2
    rep movsw
    cld
    cmp dword [0xb000], 0x12345678
    jne fail
    cmp ecx, 0
    jne fail
    dec edx
    jnz .loop
    jmp success
"""

# POP uses the new ESP for its store but must fault with the old ESP.
# Negative bit indices reach the dword just below the destination.
CASES["pop-memory-restart"] = interrupt_tables(14, "fault_handler") + PAGING + """
    mov esp, 0xa004
    mov edi, 0xb004
    mov dword [edi-4], 0
    mov edx, -1
    xor ebx, ebx
    mov ecx, 96
again:
    push 0x12345678
faulting:
    pop dword [esp+0x1000]
    cmp esp, 0xa004
    jne fail
    cmp dword [edi], 0x12345678
    jne fail
    lock bts [edi], edx
    jc fail
    cmp dword [edi-4], 0x80000000
    jne fail
    lock btr [edi], edx
    jnc fail
    dec ecx
    jnz again
    cmp ebx, 1
    je success
    mov dword [0x402c], 0
    invlpg [edi]
    mov ecx, 1
    jmp again
fault_handler:
    cmp esp, 0x9ff0
    jne fail
    cmp dword [esp], 2
    jne fail
    cmp dword [esp+4], faulting
    jne fail
    cmp dword [esp+16], 0x12345678
    jne fail
    mov eax, cr2
    cmp eax, edi
    jne fail
    inc ebx
    mov dword [0x402c], 0xb003
    invlpg [edi]
    add esp, 4
    iretd
"""

# A mismatch stops before the missing page. An equal first byte reaches
# the page fault and the original instruction restarts at the second pair.
CASES["compare-restart"] = interrupt_tables(14, "fault_handler") + PAGING + """
    mov dword [0x9000], 0x232221
    mov byte [0xafff], 0x21
    mov word [0xb000], 0x2422
    xor ebx, ebx
    mov ebp, 96
.warm:
    call compare
    jnc fail
    jz fail
    mov ecx, -1
    mov edi, 0x8ffc
    mov eax, 0x232221
    repne scasd
    jnz fail
    cmp ecx, -3
    jne fail
    dec ebp
    jnz .warm
    mov dword [0x402c], 0
    invlpg [0xb000]
    mov byte [0xafff], 0x20
    call compare
    cmp ecx, 2
    jne fail
    test ebx, ebx
    jnz fail
    mov byte [0xafff], 0x21
    call compare
    jnc fail
    jz fail
    test ecx, ecx
    jnz fail
    cmp esi, 0x9003
    jne fail
    cmp edi, 0xb002
    jne fail
    cmp ebx, 1
    jne fail
    jmp success
compare:
    mov ecx, 3
    mov esi, 0x9000
    mov edi, 0xafff
faulting:
    repe cmpsb
    ret
fault_handler:
    cmp dword [esp+4], faulting
    jne fail
    cmp esi, 0x9001
    jne fail
    cmp edi, 0xb000
    jne fail
    cmp ecx, 2
    jne fail
    mov eax, cr2
    cmp eax, edi
    jne fail
    inc ebx
    mov dword [0x402c], 0xb003
    invlpg [0xb000]
    add esp, 4
    iretd
"""

# The second dword faults after one committed element. Resumption
# must keep the first destination and consume just the remaining count.
CASES["short-rep-restart"] = interrupt_tables(14, "fault_handler") + PAGING + """
    mov dword [0x9000], 7
    mov dword [0x9004], 11
    mov edx, 96
.warm:
    mov ecx, 2
    call copy
    dec edx
    jnz .warm
    mov dword [0xaffc], 0
    mov dword [0xb000], 0
    mov dword [0x402c], 0
    invlpg [0xb000]
    mov ecx, 2
    call copy
    test ecx, ecx
    jnz fail
    cmp dword [0xaffc], 13
    jne fail
    cmp dword [0xb000], 11
    jne fail
    mov ecx, 20
    call copy
    cmp edi, 0xb04c
    jne fail
    jmp success
copy:
    mov esi, 0x9000
    mov edi, 0xaffc
faulting:
    rep movsd
    ret
fault_handler:
    cmp dword [esp+4], faulting
    jne fail
    cmp ecx, 1
    jne fail
    cmp esi, 0x9004
    jne fail
    cmp edi, 0xb000
    jne fail
    cmp dword [0xaffc], 7
    jne fail
    mov dword [0xaffc], 13
    mov dword [0x402c], 0xb003
    invlpg [0xb000]
    add esp, 4
    iretd
"""

# Promote a RET stub to a longer body and then replace it with RET again.
# Discarding the stale body must leave the adjacent data writable.
CASES["return-stub"] = """
    mov byte [0x18000], 0xc3
    mov byte [0x19000], 0xe8
    mov dword [0x19001], 0x18000 - 0x19005
    mov byte [0x19005], 0xc3
    xor eax, eax
    mov ecx, 96
.stub:
    call 0x19000
    inc dword [0x18800]
    inc dword [0x19800]
    dec ecx
    jnz .stub
    mov byte [0x19000], 0xc3
    mov word [0x18000], 0xc340
    mov ecx, 96
.body:
    call 0x18000
    dec ecx
    jnz .body
    mov byte [0x18000], 0xc3
    mov ecx, 96
.again:
    call 0x18000
    inc dword [0x18800]
    dec ecx
    jnz .again
    cmp eax, 96
    jne fail
    cmp dword [0x18800], 192
    jne fail
    cmp dword [0x19800], 96
    jne fail
    jmp success
"""

# A data counter shares a page with code. Cross a 64-byte line with the
# subsequent edit and execute both an unchanged caller and its changed target.
# Repeat after each edit to exercise native re-entry and its deferred flush.
CASES["mixed-code-data"] = """
    mov ecx, 128
.loop:
    call caller
    cmp eax, 1
    jne fail
    inc dword [0x1f80]
    dec ecx
    jnz .loop
    mov dword [target-1], 0x0007b890
    mov ecx, 96
.again:
    call caller
    cmp eax, 7
    jne fail
    dec ecx
    jnz .again
    cmp dword [0x1f80], 128
    jne fail
    jmp success
caller:
    jmp target
    align 64
target:
    mov eax, 1
    ret
"""

# Compile new code through an alias of a writable 64-byte range. The
# subsequent edit must retire its translation before the next call.
CASES["write-line"] = PAGING + """
    mov edi, 0x1e00
    mov dword [0x401e00], 0x000001b8
    mov word [0x401e04], 0xc300
    mov ecx, 96
.write:
    mov eax, [0x401e00]
    mov [0x401e00], eax
    inc dword [0x401e20]
    dec ecx
    jnz .write
    mov ecx, 96
.warm:
    call edi
    cmp eax, 1
    jne fail
    dec ecx
    jnz .warm
    cmp dword [0x401e20], 96
    jne fail
    mov byte [0x401e01], 7
    mov ecx, 96
.again:
    call edi
    cmp eax, 7
    jne fail
    dec ecx
    jnz .again
    jmp success
"""

# Exercise two physical aliases, a store across a coverage boundary
# and a later write into translated code.
CASES["watched-store"] = PAGING + """
    mov ecx, 128
.loop:
    call target
    cmp eax, 1
    jne fail
    mov dword [0x401e3e], 0x11223344
    mov [0x401e40], cx
    mov [0x1e41], ah
    cmp word [0x1e3e], 0x3344
    jne fail
    cmp word [0x401e40], cx
    jne fail
    mov [0x1e00], ecx
    dec ecx
    jnz .loop
    cmp dword [0x401e00], 1
    jne fail
    mov byte [target + 0x400000 + 1], 7
    mov ecx, 96
.again:
    call target
    cmp eax, 7
    jne fail
    dec ecx
    jnz .again
    jmp success
target:
    mov eax, 1
    ret
"""

# Read and latch the PIT at the guest instruction's time. A full register
# checksum makes a changed sample or an overwritten high byte observable.
CASES["pit-samples"] = """
    mov al, 0x34
    out 0x43, al
    mov al, 0x03
    out 0x40, al
    mov al, 0x41
    out 0x40, al
    mov eax, 0xc0ffee00
    mov ecx, 128
    xor ebx, ebx
.loop:
    xor al, al
    out 0x43, al
    in al, 0x40
    mov ah, al
    mov dx, 0x40
    in al, dx
    cmp ecx, 128
    jne .checksum
    mov esi, eax
.checksum:
    xor ebx, eax
    rol ebx, 3
    dec ecx
    jnz .loop
    cmp esi, eax
    je fail
    shr eax, 16
    cmp eax, 0xc0ff
    jne fail
    jmp success
"""


def serial(text):
    # Unroll the observation code so the cold case cannot become hot merely
    # because a serial print loop revisits the same guest PC.
    return "mov dx, 0x3f8\n" + "".join(f"mov al, {byte}\nout dx, al\n" for byte in text.encode())


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--template", type=Path, default=OUT.parent / "tinycore-jit-checks-template")
    parser.add_argument("--out", type=Path, default=OUT)
    parser.add_argument("--case", action="append", choices=CASES)
    parser.add_argument("--engine", choices=("iss", "rtl"), default="iss", help="rtl also checks against the ISS")
    parser.add_argument("--system", type=Path, help="run both engines using this Vr86_system")
    parser.add_argument("--simulator", type=Path, default=ROOT / os.environ.get("CARGO_TARGET_DIR", "target") / "release/r86chip-sim")
    args = parser.parse_args()
    template = args.template.resolve()
    out = args.out.resolve()
    out.mkdir(parents=True, exist_ok=True)
    system = args.system
    if args.engine == "rtl" and system is None:
        system = template / "sys/obj/Vr86_system"
    results = {}
    for name, body in CASES.items():
        if args.case and name not in args.case:
            continue
        case = out / name
        case.mkdir(exist_ok=True)
        source = "bits 32\norg 0x1000\ncli\nmov esp, 0x200000\n" + body
        source += "success:\n" + serial("R86_CHIP_TINYCORE_OK") + "jmp $\n"
        source += "fail:\n" + serial("R86_B1_TEST_FAIL") + "cli\nhlt\njmp $\n"
        (case / "guest.asm").write_text(source)
        subprocess.run(["nasm", "-f", "bin", str(case / "guest.asm"), "-o", str(case / "guest.bin")], check=True)
        code = (case / "guest.bin").read_bytes()
        assert len(code) < 4096
        guest = case / "guest.ram"
        with guest.open("wb") as memory:
            memory.truncate(128 << 20)
            memory.seek(0x1000)
            memory.write(code)
        reports = {}
        for jit in (False, True):
            directory = case / ("jit" if jit else "interp")
            directory.mkdir(exist_ok=True)
            for filename in ("firmware.bin", "firmware.elf"):
                shutil.copyfile(template / filename, directory / filename)
            target = directory / "guest.ram"
            target.unlink(missing_ok=True)
            target.hardlink_to(guest)
            (directory / "config.bin").write_bytes(struct.pack("<8I", 0x5238364d, 1, 0x1000, 0x90000,
                                                                   128 << 20, 50000, 0, 2 if jit else 0))
            command = [args.simulator.resolve(), "machine", directory / "firmware.elf", directory, "500000000", "60"]
            with (directory / "iss-console.log").open("w") as output:
                subprocess.run(command, check=True, stdout=output, stderr=output)
            report = json.loads((directory / "iss-run.json").read_text())
            assert report["status"] == 3 and report["marker"], (name, jit, report)
            if name == "cold":
                assert report["jit_native_steps"] == 0, report
            elif jit:
                assert report["jit_native_steps"] > 100 and report["jit_compiled_blocks"] > 0, report
                if name in ("smc", "physical-alias", "negative-cache"):
                    assert report["jit_invalidations"] > 0, report
                if name in ("mixed-code-data", "watched-store", "write-line", "return-stub"):
                    assert report["jit_invalidations"] == 1, report
            reports[(jit, "iss")] = report
            if system is not None:
                reports[(jit, "rtl")] = system_rtl.verify(system, directory, cycles=1_000_000_000)
            (directory / "guest.ram").unlink()
        for field in ("guest_ram_fnv64", "x86_steps", "x86_regs", "eflags", "eip", "tsc"):
            assert reports[(False, "iss")][field] == reports[(True, "iss")][field], (name, field, reports)
        results[name] = {f"{'jit' if j else 'interp'}-{e}": r for (j, e), r in reports.items()}
        sample = reports[(True, "iss")]
        print(f"PASS {name}: x86={sample['x86_steps']} native={sample['jit_native_steps']}", flush=True)
        guest.unlink()
        (out / "report.json").write_text(json.dumps(results, indent=2) + "\n")


if __name__ == "__main__":
    main()
