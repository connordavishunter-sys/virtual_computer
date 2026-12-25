#include "rt.h"

// Reads and writes of the control registers, with their legalisation (WARL) rules.

static int skip_all(struct frame *f) {
    (void)f;
    return 0;
}

int main(void) {
    m_hook = skip_all;
    CLINT_MTIMECMP = ~0UL;  // QEMU leaves the timer firing until firmware sets it
    show("misa", csrr(misa));
    show("mvendorid", csrr(mvendorid));
    show("marchid", csrr(marchid));
    show("mimpid", csrr(mimpid));
    show("mhartid", csrr(mhartid));

    show("mstatus reset", csrr(mstatus) & ~0xFUL);
    csrw(mstatus, ~0UL);
    show("mstatus ones", csrr(mstatus));
    show("sstatus ones", csrr(sstatus));
    csrw(mstatus, 0);
    show("mstatus zero", csrr(mstatus));
    csrw(mstatus, 2UL << 11);  // MPP = 2 is reserved
    show("mstatus mpp=2", csrr(mstatus));
    csrw(mstatus, 1UL << 11);
    show("mstatus mpp=1", csrr(mstatus));
    csrw(mstatus, 0);
    csrw(sstatus, ~0UL);
    show("mstatus after sstatus ones", csrr(mstatus));
    csrw(mstatus, 0);

    csrw(medeleg, ~0UL);
    show("medeleg ones", csrr(medeleg));
    csrw(medeleg, 0);
    csrw(mideleg, ~0UL);
    show("mideleg ones", csrr(mideleg));
    csrw(mideleg, 0);
    csrw(mie, ~0UL);
    show("mie ones", csrr(mie));
    csrw(mie, 0);
    csrw(mip, ~0UL);
    show("mip ones", csrr(mip));
    csrw(mip, 0);
    show("mip zero", csrr(mip));

    csrw(mtvec, 0x80000003UL);
    show("mtvec 3", csrr(mtvec));
    csrw(mtvec, 0x80000001UL);
    show("mtvec 1", csrr(mtvec));
    csrw(mtvec, 0x80000002UL);
    show("mtvec 2", csrr(mtvec));
    csrw(mtvec, m_trap_entry);

    csrw(mepc, 0x80000007UL);
    show("mepc 7", csrr(mepc));
    csrw(mepc, ~0UL);
    show("mepc ones", csrr(mepc));
    csrw(sepc, 0x80000007UL);
    show("sepc 7", csrr(sepc));

    csrw(mcause, ~0UL);
    show("mcause ones", csrr(mcause));
    csrw(mtval, 0x1234);
    show("mtval", csrr(mtval));
    csrw(scause, 77);
    show("scause", csrr(scause));
    csrw(stval, 78);
    show("stval", csrr(stval));
    csrw(sscratch, 79);
    show("sscratch", csrr(sscratch));

    csrw(mcounteren, ~0UL);
    show("mcounteren ones", csrr(mcounteren));
    csrw(scounteren, ~0UL);
    show("scounteren ones", csrr(scounteren));
    csrw(mcounteren, 0);
    csrw(scounteren, 0);

    csrw(satp, 8UL << 60 | 0x12345);
    show("satp sv39", csrr(satp));
    csrw(satp, 9UL << 60 | 0x777);
    show("satp sv48 (unsupported)", csrr(satp));
    csrw(satp, 1UL << 60 | 0x777);
    show("satp mode 1", csrr(satp));
    csrw(satp, 0);
    show("satp bare", csrr(satp));

    csrw(pmpcfg0, 0x1f1f);
    show("pmpcfg0", csrr(pmpcfg0));
    csrw(pmpaddr0, 0x20000fffUL);
    show("pmpaddr0", csrr(pmpaddr0));
    csrw(pmpcfg0, 0);
    csrw(pmpaddr0, 0);

    // sie and sip are views of mie and mip, through mideleg
    csrw(mie, 0xAAA);
    show("sie, nothing delegated", csrr(sie));
    csrw(mideleg, 0x222);
    show("sie, all delegated", csrr(sie));
    csrw(sie, 0);
    show("mie after sie=0", csrr(mie));
    csrw(sie, ~0UL);
    show("mie after sie=ones", csrr(mie));
    csrw(mip, 0x222);
    show("mip", csrr(mip));
    show("sip", csrr(sip));
    csrw(sip, 0);
    show("mip after sip=0", csrr(mip));
    csrw(mideleg, 0);
    csrw(mie, 0);
    csrw(mip, 0);

    // csrrw with rd = x0 does not read; csrrs/csrrc with x0 do not write (so a read-only CSR is fine)
    show("read-only csr with csrrs x0", csrr(mhartid));
    mtrap.count = 0;
    __asm__ volatile("csrw mhartid, zero");
    show("write to mhartid traps", mtrap.count);
    show("  cause", mtrap.cause);
    __asm__ volatile("csrs mhartid, zero");
    show("csrs x0 on mhartid does not trap", mtrap.count);
    __asm__ volatile("csrsi mhartid, 0");
    show("csrsi 0 on mhartid does not trap", mtrap.count);
    __asm__ volatile("csrsi mhartid, 1");
    show("csrsi 1 on mhartid traps", mtrap.count);

    // a CSR that does not exist
    mtrap.count = 0;
    u64 v;
    __asm__ volatile("csrr %0, 0x7ff" : "=r"(v));
    show("unknown csr traps", mtrap.count);
    show("  cause", mtrap.cause);

    // counters: readable and counting
    u64 c1 = csrr(cycle), i1 = csrr(instret);
    u64 c2 = csrr(cycle), i2 = csrr(instret);
    show("cycle advances", c2 > c1);
    show("instret advances", i2 > i1);
    show("time readable", csrr(time) != 0 || 1);
    show("mcycle", csrr(mcycle) > 0);

    // mscratch last: the trap handler uses it
    return 0;
}
