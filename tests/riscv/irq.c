#include "rt.h"

// Interrupts: the CLINT's software and timer interrupts, priority, masking, delegation and wfi.

static volatile u64 order[8];
static volatile u64 norder;

static int clear_hook(struct frame *f) {
    (void)f;
    if (!(mtrap.cause >> 63)) return 0;
    u64 code = mtrap.cause & 0xFF;
    if (norder < 8) order[norder++] = code;
    if (code == 3) CLINT_MSIP = 0;
    if (code == 7) CLINT_MTIMECMP = ~0UL;
    return 1;
}

static int s_clear_hook(struct frame *f) {
    if (f->x[A7] == EXIT_TO_M && !(strap.cause >> 63)) leave_by_fault(f->x[A0]);
    if (!(strap.cause >> 63)) return 0;
    u64 code = strap.cause & 0xFF;
    if (norder < 8) order[norder++] = code;
    if (code == 1) csrc(sip, 2);
    return 1;
}

static void spin(u64 n) {
    for (volatile u64 i = 0; i < n; i++) {}
}

static void show_order(const char *what) {
    puts(what);
    puts(": [");
    for (u64 i = 0; i < norder; i++) {
        if (i) putc(' ');
        puthex(order[i]);
    }
    puts("]\n");
    norder = 0;
}

// Wait up to a while for `norder` to reach n.
static void wait_for(u64 n) {
    for (u64 i = 0; i < 2000000 && norder < n; i++) {}
}

static u64 s_waits(u64 arg) {
    (void)arg;
    csrs(sstatus, MSTATUS_SIE);
    wait_for(1);
    show("S-mode sees interrupt", norder);
    leave(0);
}

static u64 s_with_sie_clear(u64 arg) {
    (void)arg;
    spin(20000);
    show("S-mode, SIE clear: handled", norder);
    // an M-mode interrupt arrives even though mstatus.MIE is clear, because we are in S-mode
    CLINT_MSIP = 1;
    wait_for(1);
    show("S-mode, MSIP with MIE clear: handled", norder);
    leave(0);
}

int main(void) {
    m_hook = clear_hook;
    CLINT_MTIMECMP = ~0UL;
    CLINT_MSIP = 0;

    puts("-- machine software interrupt\n");
    csrw(mie, 1UL << 3);
    CLINT_MSIP = 1;
    spin(100);
    show("MIE clear: handled", norder);
    show("mip.MSIP", (csrr(mip) >> 3) & 1);
    csrs(mstatus, MSTATUS_MIE);
    wait_for(1);
    show_order("MIE set");
    show_trap("trap", &mtrap);
    show("mstatus (MIE, MPIE, MPP)", csrr(mstatus) & (MSTATUS_MIE | MSTATUS_MPIE | MSTATUS_MPP));
    show("mip.MSIP after", (csrr(mip) >> 3) & 1);

    puts("-- machine timer interrupt\n");
    csrw(mie, 1UL << 7);
    CLINT_MTIMECMP = CLINT_MTIME + 2000;
    wait_for(1);
    show_order("timer");
    show("mip.MTIP after", (csrr(mip) >> 7) & 1);
    CLINT_MTIMECMP = 0;
    wait_for(1);
    show_order("timer already due");
    show("mtimecmp reads back", CLINT_MTIMECMP);

    puts("-- priority\n");
    csrc(mstatus, MSTATUS_MIE);
    csrw(mie, (1UL << 3) | (1UL << 7));
    CLINT_MTIMECMP = 0;
    CLINT_MSIP = 1;
    show("mip", csrr(mip) & 0x88);
    csrs(mstatus, MSTATUS_MIE);
    wait_for(2);
    show_order("both pending");

    puts("-- mie masks\n");
    csrw(mie, 0);
    CLINT_MSIP = 1;
    spin(100);
    show("handled with mie clear", norder);
    show("mip.MSIP", (csrr(mip) >> 3) & 1);
    csrw(mie, 1UL << 3);
    wait_for(1);
    show_order("after enabling");

    puts("-- wfi\n");
    csrc(mstatus, MSTATUS_MIE);
    csrw(mie, 1UL << 7);
    CLINT_MTIMECMP = CLINT_MTIME + 3000;
    __asm__ volatile("wfi");
    show("mip.MTIP after wfi (interrupts disabled)", (csrr(mip) >> 7) & 1);
    show("nothing handled", norder);
    csrs(mstatus, MSTATUS_MIE);
    wait_for(1);
    show_order("then taken");

    puts("-- delegated to S-mode\n");
    csrw(mie, 1UL << 1);
    csrw(mideleg, 1UL << 1);
    csrw(stvec, s_trap_entry);
    set_stack_for_s();
    s_hook = s_clear_hook;
    csrs(mip, 2);  // supervisor software interrupt pending
    show("sip", csrr(sip));
    csrc(mstatus, MSTATUS_MIE);
    show("S-mode run returns", enter(1, s_with_sie_clear, 0));
    show("sip still pending", csrr(sip));
    csrw(mie, (1UL << 1) | (1UL << 3));
    set_stack_for_s();
    show("S-mode run returns", enter(1, s_waits, 0));
    show_order("delegated SSI");
    show_trap("S trap", &strap);
    show("sstatus (SPP, SIE, SPIE)", csrr(sstatus) & (MSTATUS_SPP | MSTATUS_SIE | MSTATUS_SPIE));
    show("mip.SSIP after", (csrr(mip) >> 1) & 1);

    puts("-- interrupts from U-mode with SIE clear\n");
    csrs(mip, 2);
    set_stack_for_s();
    // U-mode is below S, so a delegated interrupt is taken whatever sstatus.SIE says
    norder = 0;
    enter(0, s_waits, 0);
    show_order("delegated SSI in U-mode");
    return 0;
}
