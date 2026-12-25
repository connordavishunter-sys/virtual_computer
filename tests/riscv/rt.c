#include "rt.h"

void puts(const char *s) {
    while (*s) putc(*s++);
}

void puthex(u64 v) {
    puts("0x");
    int started = 0;
    for (int i = 60; i >= 0; i -= 4) {
        int d = (v >> i) & 15;
        if (d || started || i == 0) {
            putc("0123456789abcdef"[d]);
            started = 1;
        }
    }
}

void putdec(long v) {
    if (v < 0) {
        putc('-');
        v = -v;
    }
    char buf[24];
    int n = 0;
    do {
        buf[n++] = '0' + v % 10;
        v /= 10;
    } while (v);
    while (n) putc(buf[--n]);
}

void show(const char *name, u64 v) {
    puts(name);
    puts(": ");
    puthex(v);
    putc('\n');
}

#ifdef QEMU
volatile u64 con_addr = 0x10000000UL;
volatile u64 halt_addr = 0x100000UL;
volatile u32 halt_value = 0x5555;
#else
volatile u64 con_addr = 0x11000090UL;
volatile u64 halt_addr = 0x110000C0UL;
volatile u32 halt_value = 0;
#endif

void halt(void) {
    *(volatile u32 *)halt_addr = halt_value;
    for (;;) {}
}

struct trapinfo mtrap, strap;
int (*m_hook)(struct frame *);
int (*s_hook)(struct frame *);
extern char leave_point[];

void show_trap(const char *what, struct trapinfo *t) {
    puts(what);
    puts(": cause ");
    puthex(t->cause);
    puts(" epc ");
    puthex(t->epc);
    puts(" tval ");
    puthex(t->tval);
    puts(" status ");
    puthex(t->status);
    putc('\n');
}

static int is_exception_to_skip(u64 cause) {
    return !(cause >> 63);
}

void c_mtrap(struct frame *f) {
    mtrap.count++;
    mtrap.cause = csrr(mcause);
    mtrap.epc = csrr(mepc);
    mtrap.tval = csrr(mtval);
    mtrap.status = csrr(mstatus);
    if (mtrap.cause == 8 + 0 || mtrap.cause == 9 || mtrap.cause == 11) {
        if (f->x[A7] == EXIT_TO_M) {
            csrw(mepc, leave_point);
            csrs(mstatus, MSTATUS_MPP);  // return to machine mode
            return;
        }
    }
    if (mtrap.cause == 7 && mtrap.tval == EXIT_FAULT_ADDR) {
        csrw(mepc, leave_point);
        csrs(mstatus, MSTATUS_MPP);
        return;
    }
    if (m_hook && m_hook(f)) return;
    if (is_exception_to_skip(mtrap.cause)) {
        csrw(mepc, mtrap.epc + 4);
    }
}

void c_strap(struct frame *f) {
    strap.count++;
    strap.cause = csrr(scause);
    strap.epc = csrr(sepc);
    strap.tval = csrr(stval);
    strap.status = csrr(sstatus);
    if (s_hook && s_hook(f)) return;
    if (is_exception_to_skip(strap.cause)) {
        csrw(sepc, strap.epc + 4);
    }
}
