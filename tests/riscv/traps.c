#include "rt.h"

// Exceptions, privilege checks and delegation.

static u64 buf[8] __attribute__((aligned(16)));
#define UNMAPPED 0x4000000UL

// A fetch fault cannot resume after the faulting fetch: go back to the caller (ra).
static int fetch_hook(struct frame *f) {
    if (mtrap.cause == 1) {
        csrw(mepc, f->x[1]);
        return 1;
    }
    return 0;
}

static void machine_mode(void) {
    puts("-- M-mode exceptions\n");
    EXPECT("ecall", __asm__ volatile("li a7, 0\n ecall" ::: "a7"));
    EXPECT("ebreak", __asm__ volatile("ebreak"));
    EXPECT("illegal zero", __asm__ volatile(".word 0"));
    EXPECT("illegal ones", __asm__ volatile(".word 0xffffffff"));
    EXPECT("illegal opcode", __asm__ volatile(".word 0x0000007b"));
    EXPECT("illegal shift", __asm__ volatile(".word 0x40801013"));  // slli with a bad funct7
    EXPECT("jalr to a misaligned address", __asm__ volatile("jalr x0, 2(%0)" ::"r"((u64)machine_mode)));
    EXPECT("taken branch to a misaligned address", __asm__ volatile("beq zero, zero, .+6\n nop\n nop"));
    EXPECT("untaken branch to a misaligned address", __asm__ volatile("bne zero, zero, .+6"));

    buf[0] = 0x1122334455667788UL;
    buf[1] = 0x99aabbccddeeff00UL;
    u64 v = 0;
    EXPECT("misaligned ld", __asm__ volatile("ld %0, 1(%1)" : "=r"(v) : "r"(buf)));
    show("  value", v);
    EXPECT("misaligned lw", __asm__ volatile("lw %0, 7(%1)" : "=r"(v) : "r"(buf)));
    show("  value", v);
    EXPECT("misaligned sd", __asm__ volatile("sd %0, 3(%1)" ::"r"(0xa1a2a3a4a5a6a7a8UL), "r"(buf)));
    show("  buf[0]", buf[0]);
    show("  buf[1]", buf[1]);
    EXPECT("misaligned sh", __asm__ volatile("sh %0, 15(%1)" ::"r"(0xf1f2f3f4UL), "r"(buf)));
    show("  buf[1]", buf[1]);
    show("  buf[2]", buf[2]);

    u64 a = (u64)buf + 1;
    EXPECT("misaligned amoadd.w", __asm__ volatile("amoadd.w %0, %1, (%2)" : "=r"(v) : "r"(1UL), "r"(a)));
    EXPECT("misaligned amoadd.d", __asm__ volatile("amoadd.d %0, %1, (%2)" : "=r"(v) : "r"(1UL), "r"((u64)buf + 4)));
    EXPECT("misaligned lr.w", __asm__ volatile("lr.w %0, (%1)" : "=r"(v) : "r"(a)));
    EXPECT("misaligned lr.d", __asm__ volatile("lr.d %0, (%1)" : "=r"(v) : "r"((u64)buf + 4)));
    EXPECT("misaligned sc.w", __asm__ volatile("sc.w %0, %1, (%2)" : "=r"(v) : "r"(1UL), "r"(a)));
    EXPECT("amo on an unmapped address", __asm__ volatile("amoadd.w %0, %1, (%2)" : "=r"(v) : "r"(1UL), "r"(UNMAPPED)));
    EXPECT("lr on an unmapped address", __asm__ volatile("lr.d %0, (%1)" : "=r"(v) : "r"(UNMAPPED)));
    EXPECT("sc on an unmapped address", __asm__ volatile("sc.d %0, %1, (%2)" : "=r"(v) : "r"(1UL), "r"(UNMAPPED)));
    EXPECT("lr/sc pair", __asm__ volatile("lr.d %0, (%1)\n sc.d %0, %2, (%1)" : "=&r"(v) : "r"(buf), "r"(5UL)));
    show("  sc result", v);
    EXPECT("sc without lr", __asm__ volatile("sc.d %0, %1, (%2)" : "=r"(v) : "r"(6UL), "r"(buf)));
    show("  sc result", v);
    EXPECT("lr then sc to another address", __asm__ volatile("lr.d %0, (%1)\n sc.d %0, %2, (%3)" : "=&r"(v) : "r"(buf), "r"(7UL), "r"((u64)buf + 8)));
    show("  sc result", v);

    EXPECT("load from an unmapped address", __asm__ volatile("ld %0, 0(%1)" : "=r"(v) : "r"(UNMAPPED)));
    EXPECT("store to an unmapped address", __asm__ volatile("sd %0, 8(%1)" ::"r"(1UL), "r"(UNMAPPED)));
    EXPECT("byte load from an unmapped address", __asm__ volatile("lb %0, 3(%1)" : "=r"(v) : "r"(UNMAPPED)));
    m_hook = fetch_hook;
    EXPECT("fetch from an unmapped address", __asm__ volatile("jalr ra, 0(%0)" ::"r"(UNMAPPED) : "ra"));
    m_hook = 0;
}

static u64 s_misc(u64 flags) {
    puts("-- in S-mode, flags ");
    puthex(flags);
    putc('\n');
    u64 v;
    EXPECT("s ecall", __asm__ volatile("li a7, 0\n ecall" ::: "a7"));
    EXPECT("s ebreak", __asm__ volatile("ebreak"));
    EXPECT("s mret", __asm__ volatile("mret"));
    EXPECT("s csrr mstatus", __asm__ volatile("csrr %0, mstatus" : "=r"(v)));
    EXPECT("s csrr sstatus", __asm__ volatile("csrr %0, sstatus" : "=r"(v)));
    EXPECT("s csrr satp", __asm__ volatile("csrr %0, satp" : "=r"(v)));
    EXPECT("s sfence.vma", __asm__ volatile("sfence.vma"));
    EXPECT("s csrr cycle", __asm__ volatile("csrr %0, cycle" : "=r"(v)));
    EXPECT("s csrr time", __asm__ volatile("csrr %0, time" : "=r"(v)));
    EXPECT("s csrr instret", __asm__ volatile("csrr %0, instret" : "=r"(v)));
    EXPECT("s csrr mcounteren", __asm__ volatile("csrr %0, mcounteren" : "=r"(v)));
    EXPECT("s csrw mcounteren", __asm__ volatile("csrw mcounteren, zero"));
    if (flags & 4) EXPECT("s sret", __asm__ volatile("sret"));
    if (flags & 2) EXPECT("s wfi", __asm__ volatile("wfi"));
    leave(0);
}

static u64 u_misc(u64 flags) {
    puts("-- in U-mode, counteren ");
    puthex(flags);
    putc('\n');
    u64 v;
    EXPECT("u ecall", __asm__ volatile("li a7, 0\n ecall" ::: "a7"));
    EXPECT("u ebreak", __asm__ volatile("ebreak"));
    EXPECT("u mret", __asm__ volatile("mret"));
    EXPECT("u sret", __asm__ volatile("sret"));
    EXPECT("u wfi", __asm__ volatile("wfi"));
    EXPECT("u sfence.vma", __asm__ volatile("sfence.vma"));
    EXPECT("u csrr sstatus", __asm__ volatile("csrr %0, sstatus" : "=r"(v)));
    EXPECT("u csrr cycle", __asm__ volatile("csrr %0, cycle" : "=r"(v)));
    EXPECT("u csrr time", __asm__ volatile("csrr %0, time" : "=r"(v)));
    EXPECT("u csrr instret", __asm__ volatile("csrr %0, instret" : "=r"(v)));
    EXPECT("u csrw cycle", __asm__ volatile("csrw cycle, zero"));
    leave(0);
}

static int s_exit_hook(struct frame *f) {
    if (f->x[A7] == EXIT_TO_M) leave_by_fault(f->x[A0]);
    return 0;
}

static u64 deleg_from_u(u64 arg) {
    (void)arg;
    EXPECT_S("u ecall", __asm__ volatile("li a7, 0\n ecall" ::: "a7"));
    EXPECT_S("u ebreak", __asm__ volatile("ebreak"));
    EXPECT_S("u illegal", __asm__ volatile(".word 0"));
    EXPECT_S("u csrr mstatus", { u64 v; __asm__ volatile("csrr %0, mstatus" : "=r"(v)); });
    EXPECT_S("u ld from an unmapped address", { u64 v; __asm__ volatile("ld %0, 0(%1)" : "=r"(v) : "r"(UNMAPPED)); });
    leave(7);
}

static u64 deleg_from_s(u64 arg) {
    (void)arg;
    EXPECT_S("s ecall", __asm__ volatile("li a7, 0\n ecall" ::: "a7"));
    EXPECT_S("s illegal", __asm__ volatile(".word 0"));
    EXPECT_S("s breakpoint", __asm__ volatile("ebreak"));
    EXPECT_S("s mret", __asm__ volatile("mret"));
    leave(8);
}

int main(void) {
    CLINT_MTIMECMP = ~0UL;
    machine_mode();

    for (u64 flags = 0; flags < 8; flags += 2) {
        // flags: bit 0 TVM, bit 1 TW, bit 2 TSR
        u64 want = (flags & 1 ? MSTATUS_TVM : 0) | (flags & 2 ? MSTATUS_TW : 0) | (flags & 4 ? MSTATUS_TSR : 0);
        csrc(mstatus, MSTATUS_TVM | MSTATUS_TW | MSTATUS_TSR);
        csrs(mstatus, want);
        csrw(mcounteren, flags == 2 ? 0 : 7);
        show("S-mode run returns", enter(1, s_misc, flags));
    }
    csrc(mstatus, MSTATUS_TVM | MSTATUS_TW | MSTATUS_TSR);
    csrs(mstatus, MSTATUS_TVM);
    csrw(mcounteren, 7);
    enter(1, s_misc, 1);
    csrc(mstatus, MSTATUS_TVM);
    csrs(mstatus, MSTATUS_TW | MSTATUS_TSR);
    enter(1, s_misc, 6);
    csrc(mstatus, MSTATUS_TW | MSTATUS_TSR);

    csrw(mcounteren, 0);
    csrw(scounteren, 0);
    enter(0, u_misc, 0);
    csrw(mcounteren, 7);
    enter(0, u_misc, 1);
    csrw(scounteren, 5);
    enter(0, u_misc, 2);
    csrw(scounteren, 7);
    enter(0, u_misc, 3);

    // delegation
    puts("-- delegation\n");
    csrw(stvec, s_trap_entry);
    set_stack_for_s();
    s_hook = s_exit_hook;
    csrw(medeleg, (1UL << 8) | (1UL << 2) | (1UL << 3) | (1UL << 5));
    show("U-mode run returns", enter(0, deleg_from_u, 0));
    show("sstatus after", csrr(sstatus) & (MSTATUS_SPP | MSTATUS_SIE | MSTATUS_SPIE));
    set_stack_for_s();
    csrw(medeleg, (1UL << 9) | (1UL << 2) | (1UL << 3));
    show("S-mode run returns", enter(1, deleg_from_s, 0));
    csrw(medeleg, 0);

    // a trap taken in M-mode is never delegated
    csrw(medeleg, ~0UL);
    EXPECT("m illegal with everything delegated", __asm__ volatile(".word 0"));
    EXPECT("m ebreak with everything delegated", __asm__ volatile("ebreak"));
    csrw(medeleg, 0);

    // MIE/MPIE/MPP across a trap taken from M-mode
    csrs(mstatus, MSTATUS_MIE);
    EXPECT("ecall with MIE set", __asm__ volatile("li a7, 0\n ecall" ::: "a7"));
    show("mstatus after (MIE, MPIE, MPP)", csrr(mstatus) & (MSTATUS_MIE | MSTATUS_MPIE | MSTATUS_MPP));
    csrc(mstatus, MSTATUS_MIE);
    EXPECT("ecall with MIE clear", __asm__ volatile("li a7, 0\n ecall" ::: "a7"));
    show("mstatus after (MIE, MPIE, MPP)", csrr(mstatus) & (MSTATUS_MIE | MSTATUS_MPIE | MSTATUS_MPP));
    return 0;
}
