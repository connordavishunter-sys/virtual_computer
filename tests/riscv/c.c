#include "rt.h"

// The C extension in context: mixed 2- and 4-byte instructions, links, 2-byte alignment, and a
// 4-byte instruction that straddles a page boundary or the end of RAM. (cexh.c runs every
// 16-bit encoding on its own.)

#define PTE_V 1UL
#define PTE_R 2UL
#define PTE_W 4UL
#define PTE_X 8UL
#define PTE_A 64UL
#define PTE_D 128UL
#define SATP(root_ptr) ((8UL << 60) | ((u64)(root_ptr) >> 12))

static u16 buf[4096] __attribute__((aligned(4096)));
static u64 root[512] __attribute__((aligned(4096)));
static u64 l1[512] __attribute__((aligned(4096)));
static u64 l0[512] __attribute__((aligned(4096)));
static u8 pageA[4096] __attribute__((aligned(4096)));
static u8 pageB[4096] __attribute__((aligned(4096)));

#define C_NOP 0x0001
#define C_MV(rd, rs) (0x8002 | (rd) << 7 | (rs) << 2)
#define C_JR(r) (0x8002 | (r) << 7)
#define C_JALR(r) (0x9002 | (r) << 7)
#define C_LI_A0_7 0x451d          // c.li a0, 7
#define C_ADDI_A0_1 0x0505        // c.addi a0, 1
#define ADDI_A0_A0_5_LO 0x0513    // addi a0, a0, 5: low halfword
#define ADDI_A0_A0_5_HI 0x0055
#define RA 1
#define T0 5
#define A0 10
#define A1 11

static u64 call(u16 *code, u64 arg) {
    return ((u64(*)(u64))code)(arg);
}

// A fetch fault ends the call: record it and go back to the caller (ra).
static u64 fetch_faults, fetch_cause, fetch_tval, fetch_epc;

static int fetch_hook(struct frame *f) {
    if (mtrap.cause == 1 || mtrap.cause == 12) {
        fetch_faults++;
        fetch_cause = mtrap.cause;
        fetch_tval = mtrap.tval;
        fetch_epc = mtrap.epc;
        csrw(mepc, f->x[1]);
        return 1;
    }
    return 0;
}

static void straddle_ram_end(void) {
    // the first half of a 4-byte instruction is the last halfword of RAM
    u64 end = 0x80000000UL + (64UL << 20);
    *(volatile u16 *)(end - 2) = ADDI_A0_A0_5_LO;
    m_hook = fetch_hook;
    fetch_faults = 0;
    call((u16 *)(end - 2), 1);
    m_hook = 0;
    show("RAM end: faults", fetch_faults);
    show("RAM end: cause", fetch_cause);
    show("RAM end: epc offset", fetch_epc - (end - 2));
    show("RAM end: tval offset", fetch_tval - (end - 2));
}

static u64 s_call_straddle(u64 arg) {
    leave(call((u16 *)(0x40000FFEUL), arg));
}

static void map_identity(void) {
    root[0] = PTE_V | PTE_R | PTE_W | PTE_A | PTE_D;
    root[2] = ((0x80000000UL >> 12) << 10) | PTE_V | PTE_R | PTE_W | PTE_X | PTE_A | PTE_D;
    root[1] = (((u64)l1 >> 12) << 10) | PTE_V;
    l1[0] = (((u64)l0 >> 12) << 10) | PTE_V;
}

static void straddle_pages(void) {
    // VA 0x40000000 -> pageA, 0x40001000 -> pageB; the instruction starts at 0x40000ffe
    *(u16 *)(pageA + 0xFFE) = ADDI_A0_A0_5_LO;
    *(u16 *)(pageB + 0) = ADDI_A0_A0_5_HI;
    *(u16 *)(pageB + 2) = C_JR(RA);
    map_identity();
    m_hook = fetch_hook;
    csrw(satp, SATP(root));
    u64 xa[] = {PTE_X, PTE_X, 0, PTE_X, PTE_X};
    u64 xb[] = {PTE_X, 0, PTE_X, PTE_R, PTE_X | PTE_R};
    for (int i = 0; i < 5; i++) {
        l0[0] = (((u64)pageA >> 12) << 10) | PTE_V | PTE_R | PTE_A | PTE_D | xa[i];
        l0[1] = i == 1 ? 0 : (((u64)pageB >> 12) << 10) | PTE_V | PTE_A | PTE_D | xb[i];
        __asm__ volatile("sfence.vma" ::: "memory");
        fetch_faults = 0;
        u64 r = enter(1, s_call_straddle, 10);
        puts("straddle case ");
        putdec(i);
        puts(": ");
        if (fetch_faults) {
            puts("cause ");
            puthex(fetch_cause);
            puts(" tval ");
            puthex(fetch_tval);
            puts(" epc ");
            puthex(fetch_epc);
            putc('\n');
        } else {
            show("result", r);
        }
    }
    csrw(satp, 0);
    m_hook = 0;
}

int main(void) {
    CLINT_MTIMECMP = ~0UL;

    // c.nop, a 4-byte addi at a 2-byte offset, c.jr ra
    buf[0] = C_NOP;
    buf[1] = ADDI_A0_A0_5_LO;
    buf[2] = ADDI_A0_A0_5_HI;
    buf[3] = C_JR(RA);
    show("4-byte instruction at offset 2", call(buf, 100));

    // c.li a0, 7; c.addi a0, 1; addi a0, a0, 5 (4 bytes); c.jr ra
    buf[0] = C_LI_A0_7;
    buf[1] = C_ADDI_A0_1;
    buf[2] = ADDI_A0_A0_5_LO;
    buf[3] = ADDI_A0_A0_5_HI;
    buf[4] = C_JR(RA);
    show("mixed sequence", call(buf, 0));

    // jalr to an odd address: bit 0 is cleared
    buf[0] = C_NOP;
    buf[1] = ADDI_A0_A0_5_LO;
    buf[2] = ADDI_A0_A0_5_HI;
    buf[3] = C_JR(RA);
    {
        u64 r;
        __asm__ volatile("mv a0, %1\n jalr ra, 3(%2)\n mv %0, a0" : "=r"(r) : "r"(40UL), "r"((u64)buf - 1) : "a0", "ra", "memory");
        show("jalr to an odd address", r);
    }

    // links: the address after a 4-byte jal that sits at offset 2, and after a 2-byte c.jalr
    {
        u16 *stub = buf + 64;
        stub[0] = C_MV(A0, RA);  // return the link
        stub[1] = C_JR(RA);
        buf[0] = C_MV(T0, RA);   // keep the caller's ra
        long off = (long)((u64)stub - (u64)(buf + 1));
        u32 jal = 0x6F | (RA << 7) | ((off >> 1 & 0x3FF) << 21) | ((off >> 11 & 1) << 20) | ((off >> 12 & 0xFF) << 12);
        buf[1] = (u16)jal;       // jal ra, stub
        buf[2] = (u16)(jal >> 16);
        buf[3] = C_JR(T0);
        show("link of a 4-byte jal at offset 2", call(buf, 0) - (u64)buf);
        buf[0] = C_MV(T0, RA);
        buf[1] = C_JALR(A1);     // c.jalr a1
        buf[2] = C_JR(T0);
        u64 r;
        __asm__ volatile("mv a1, %1\n jalr ra, 0(%2)\n mv %0, a0" : "=r"(r) : "r"((u64)stub), "r"((u64)buf) : "a0", "a1", "t0", "ra", "memory");
        show("link of c.jalr", r - (u64)buf);
    }

    straddle_ram_end();
    straddle_pages();
    return 0;
}
