#ifndef R86_TOOLS_MAGIC_H
#define R86_TOOLS_MAGIC_H
#include <windows.h>

/* Constants mirror src/machine/magic.rs, the protocol authority. */
#define MAGIC_PORT 0x5286
#define MAGIC_VALUE 0x21363872
#define MAGIC_CPUID 0x40000000
#define MAGIC_VERSION 0
#define MAGIC_POINTER 2
#define MAGIC_REQUEST 3
#define MAGIC_REPORT 4
#define MAGIC_RECOMMENDED_MODE 5
#define MAGIC_CAP_POINTER 2
#define MAGIC_CAP_REQUESTS 4
#define MAGIC_CAP_RECOMMENDED_MODE 8
#define MAGIC_CAP_SHARE 16

static int cpuid_tools;

struct magic_regs { DWORD a, b, c, d, s, i; };

static int r86_present(void)
{
    DWORD before, after, a, b, c, d;
    /* 386/early 486 guests may not implement CPUID. Restore EFLAGS. */
    __asm__ volatile("pushfl; popl %0; movl %0,%1; xorl $0x200000,%1; "
                     "pushl %1; popfl; pushfl; popl %1; pushl %0; popfl"
                     : "=&r"(before), "=&r"(after) : : "cc");
    if (!((before ^ after) & 0x200000))
        return 0;
    a = MAGIC_CPUID;
    c = 0;
    __asm__ volatile("cpuid" : "+a"(a), "=b"(b), "+c"(c), "=d"(d));
    if (b != 0x72363872 || c != 0x38723638 || d != 0x36387236)
        return 0;
    cpuid_tools = a == MAGIC_CPUID + 1;
    return a == MAGIC_CPUID || cpuid_tools;
}

static struct magic_regs magic_call(DWORD command, DWORD b, DWORD s, DWORD i)
{
    struct magic_regs r = { MAGIC_VALUE, b, command, MAGIC_PORT, s, i };
    /* A hardware VP can fault a ring-3 IN before a port exit reaches r86. */
    if (cpuid_tools) {
        r.a = MAGIC_CPUID + 1;
        __asm__ volatile("cpuid"
                         : "+a"(r.a), "+b"(r.b), "+c"(r.c), "+d"(r.d), "+S"(r.s), "+D"(r.i));
    } else {
        __asm__ volatile("inl %%dx,%%eax"
                         : "+a"(r.a), "+b"(r.b), "+c"(r.c), "+d"(r.d), "+S"(r.s), "+D"(r.i));
    }
    return r;
}
#endif
