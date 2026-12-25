#include "rt.h"

// Sv39 address translation: permissions for every combination of PTE flags, superpages,
// accessed/dirty updates, faults and their reporting.

#define PTE_V 1UL
#define PTE_R 2UL
#define PTE_W 4UL
#define PTE_X 8UL
#define PTE_U 16UL
#define PTE_G 32UL
#define PTE_A 64UL
#define PTE_D 128UL

#define PAGE 4096UL
static u64 root[512] __attribute__((aligned(4096)));
static u64 l1[512] __attribute__((aligned(4096)));
static u64 l0[512] __attribute__((aligned(4096)));
static u8 pages[8][4096] __attribute__((aligned(4096)));
static u64 huge[2][1] __attribute__((aligned(4096)));

#define TESTVA 0x40000000UL  // root[1] -> l1[0] -> l0[0 .. 7]
#define SATP(root_ptr) ((8UL << 60) | ((u64)(root_ptr) >> 12))

static u64 ptr_pte(void *p) { return (((u64)p >> 12) << 10) | PTE_V; }
static u64 leaf_pte(u64 pa, u64 flags) { return ((pa >> 12) << 10) | flags; }

static void map_identity(int user) {
    u64 u = user ? PTE_U : 0;
    root[0] = leaf_pte(0, PTE_V | PTE_R | PTE_W | PTE_A | PTE_D | u);                 // devices
    root[2] = leaf_pte(0x80000000UL, PTE_V | PTE_R | PTE_W | PTE_X | PTE_A | PTE_D | u);  // RAM
}

static int fetch_hook(struct frame *f) {
    if (mtrap.cause == 12 || mtrap.cause == 1) {
        csrw(mepc, f->x[1]);
        return 1;
    }
    return 0;
}

static inline void sfence(void) { __asm__ volatile("sfence.vma" ::: "memory"); }

// Run in S or U mode: one access to TESTVA. Returns 0x1000 | cause if it trapped, else a code
// that depends on the access.
static u64 probe(u64 kind) {
    u64 v = 0xdead;
    mtrap.count = 0;
    if (kind == 0) {
        __asm__ volatile("ld %0, 0(%1)" : "+r"(v) : "r"(TESTVA));
    } else if (kind == 1) {
        __asm__ volatile("sd %1, 8(%0)" ::"r"(TESTVA), "r"(0x55UL) : "memory");
    } else {
        ((void (*)(void))TESTVA)();
    }
    if (mtrap.count) leave(0x1000 | mtrap.cause);
    leave(kind == 0 ? v & 0xFFF : 1);
}

static char outcome(u64 r) {
    if (r == 0x1000 + 13 || r == 0x1000 + 15 || r == 0x1000 + 12) return 'P';
    if (r == 0x1000 + 5 || r == 0x1000 + 7 || r == 0x1000 + 1) return 'A';
    if (r >= 0x1000) return '?';
    return '.';
}

static void set_mode_bits(u64 sum, u64 mxr) {
    csrc(mstatus, MSTATUS_SUM | MSTATUS_MXR);
    csrs(mstatus, (sum ? MSTATUS_SUM : 0) | (mxr ? MSTATUS_MXR : 0));
}

static void hex2(u64 v) {
    putc("0123456789abcdef"[(v >> 4) & 15]);
    putc("0123456789abcdef"[v & 15]);
}

static void flag_table(void) {
    puts("-- every flag combination: for S (sum,mxr = 00 01 10 11) and U (mxr = 0 1): load store fetch\n");
    m_hook = fetch_hook;
    root[1] = ptr_pte(l1);
    l1[0] = ptr_pte(l0);
    // the code page holds `ret`
    *(u32 *)pages[0] = 0x00008067;
    *(u64 *)(pages[0] + 8) = 0x0123456789abcdefUL;
    for (u64 flags = 0; flags < 256; flags++) {
        if (flags & PTE_G) continue;
        l0[0] = leaf_pte((u64)pages[0], flags);
        puts("pte ");
        hex2(flags);
        puts(":");
        for (int mode = 0; mode < 6; mode++) {
            u64 user = mode >= 4;
            map_identity((int)user);
            sfence();
            if (user) set_mode_bits(0, mode == 5);
            else set_mode_bits(mode & 2 ? 1 : 0, mode & 1);
            csrw(satp, SATP(root));
            sfence();
            putc(' ');
            for (u64 kind = 0; kind < 3; kind++) {
                l0[0] = leaf_pte((u64)pages[0], flags);
                sfence();
                putc(outcome(enter(user ? 0 : 1, probe, kind)));
            }
            csrw(satp, 0);
        }
        putc('\n');
    }
    set_mode_bits(0, 0);
    m_hook = 0;
}

static void access_bits(void) {
    puts("-- accessed and dirty bits\n");
    m_hook = fetch_hook;
    root[1] = ptr_pte(l1);
    l1[0] = ptr_pte(l0);
    map_identity(0);
    set_mode_bits(0, 0);
    u64 combos[] = {PTE_V | PTE_R, PTE_V | PTE_R | PTE_W, PTE_V | PTE_R | PTE_W | PTE_A, PTE_V | PTE_R | PTE_W | PTE_A | PTE_D,
                    PTE_V | PTE_R | PTE_X, PTE_V | PTE_X, PTE_V | PTE_R | PTE_D};
    for (u64 i = 0; i < sizeof combos / sizeof combos[0]; i++) {
        for (u64 kind = 0; kind < 3; kind++) {
            l0[0] = leaf_pte((u64)pages[0], combos[i]);
            csrw(satp, SATP(root));
            sfence();
            u64 r = enter(1, probe, kind);
            csrw(satp, 0);
            puts("flags ");
            hex2(combos[i]);
            puts(" kind ");
            putdec((long)kind);
            puts(" -> ");
            putc(outcome(r));
            puts(" pte ");
            hex2(l0[0] & 0xFF);
            putc('\n');
        }
    }
    m_hook = 0;
}

static u64 seen_tval;

static u64 read_page_at(u64 va) {
    u64 v = 0xdead;
    mtrap.count = 0;
    __asm__ volatile("ld %0, 0(%1)" : "+r"(v) : "r"(va));
    if (mtrap.count) {
        seen_tval = mtrap.tval;  // leaving traps again, so keep this one
        return 0x1000 | mtrap.cause;
    }
    return v;
}

static u64 s_read(u64 va) {
    u64 r = read_page_at(va);
    leave(r);
}

static void probe_va(const char *what, u64 va) {
    u64 r = enter(1, s_read, va);
    puts(what);
    puts(": ");
    puthex(r);
    if (r >= 0x1000 && r < 0x2000) {
        puts(" tval ");
        puthex(seen_tval);
    }
    putc('\n');
}

static void shapes(void) {
    puts("-- superpages, bad entries and faults\n");
    map_identity(0);
    set_mode_bits(0, 0);
    // known data
    *(u64 *)pages[1] = 0x1111111111111111UL;
    *(u64 *)pages[2] = 0x2222222222222222UL;
    *(u64 *)(0x80400000UL) = 0x4444444444444444UL;
    *(u64 *)(0x80400000UL + 0x1FF000) = 0x5555555555555555UL;
    root[1] = ptr_pte(l1);
    l1[0] = ptr_pte(l0);
    l0[0] = leaf_pte((u64)pages[1], PTE_V | PTE_R | PTE_W | PTE_A | PTE_D);
    l0[1] = leaf_pte((u64)pages[2], PTE_V | PTE_R | PTE_W | PTE_A | PTE_D);
    // a 2 MiB page and a 1 GiB page
    l1[1] = leaf_pte(0x80400000UL, PTE_V | PTE_R | PTE_W | PTE_A | PTE_D);
    root[3] = leaf_pte(0x80000000UL, PTE_V | PTE_R | PTE_W | PTE_A | PTE_D);
    csrw(satp, SATP(root));
    sfence();
    probe_va("4K page 0", TESTVA);
    probe_va("4K page 1", TESTVA + PAGE);
    probe_va("2M page start", TESTVA + 0x200000);
    probe_va("2M page last 4K", TESTVA + 0x200000 + 0x1FF000);
    probe_va("1G page (RAM again)", 0xC0000000UL + 0x400000);
    probe_va("unmapped l0 entry", TESTVA + 2 * PAGE);
    probe_va("unmapped l1 entry", TESTVA + 0x400000);
    probe_va("unmapped root entry", 0x100000000UL);
    probe_va("non-canonical (bit 39 only)", 0x8000000000UL);
    probe_va("non-canonical (bit 63 only)", 0x8000000000000000UL | TESTVA);
    probe_va("canonical high half is unmapped", 0xFFFFFFC000000000UL);
    // a page that is 8 bytes before the end of page 0: the access crosses into page 1
    probe_va("access across two mapped pages", TESTVA + PAGE - 4);
    probe_va("access across into an unmapped page", TESTVA + PAGE + PAGE - 4 + PAGE);
    l0[1] = 0;
    sfence();
    probe_va("access across into an unmapped page (again)", TESTVA + PAGE - 4);

    // bad entries
    l1[1] = leaf_pte(0x80600000UL + 0x1000, PTE_V | PTE_R | PTE_A | PTE_D);  // misaligned 2M page
    root[3] = leaf_pte(0x80200000UL, PTE_V | PTE_R | PTE_A | PTE_D);           // misaligned 1G page
    l0[2] = leaf_pte((u64)pages[3], PTE_V | PTE_W | PTE_A | PTE_D);            // W without R
    l0[3] = ptr_pte(l0);                                                        // pointer at the last level
    l0[4] = leaf_pte((u64)pages[3], PTE_V | PTE_R | PTE_A | PTE_D) | (1UL << 63);  // N bit
    l0[5] = leaf_pte((u64)pages[3], PTE_V | PTE_R | PTE_A | PTE_D) | (1UL << 61);  // PBMT
    l0[6] = leaf_pte((u64)pages[3], PTE_V | PTE_R | PTE_A | PTE_D) | (1UL << 55);  // reserved
    l0[7] = leaf_pte(0x4000000UL, PTE_V | PTE_R | PTE_A | PTE_D);              // maps to nothing
    sfence();
    probe_va("misaligned 2M page", TESTVA + 0x200000);
    probe_va("misaligned 1G page", 0xC0000000UL);
    probe_va("W without R", TESTVA + 2 * PAGE);
    probe_va("pointer at the last level", TESTVA + 3 * PAGE);
    probe_va("N bit set", TESTVA + 4 * PAGE);
    probe_va("PBMT bits set", TESTVA + 5 * PAGE);
    probe_va("reserved bit set", TESTVA + 6 * PAGE);
    probe_va("page backed by nothing", TESTVA + 7 * PAGE);
    // a page table that is not in RAM
    root[4] = ptr_pte((void *)0x4000000UL);
    sfence();
    probe_va("page table in unmapped memory", 0x100000000UL);
    root[4] = 0;
    csrw(satp, 0);
}

static void mprv(void) {
    puts("-- MPRV: M-mode data accesses with another privilege\n");
    map_identity(0);
    set_mode_bits(0, 0);
    root[1] = ptr_pte(l1);
    l1[0] = ptr_pte(l0);
    *(u64 *)pages[1] = 0xabcdabcdabcdabcdUL;
    l0[0] = leaf_pte((u64)pages[1], PTE_V | PTE_R | PTE_A | PTE_D);          // read-only for S
    l0[1] = leaf_pte((u64)pages[1], PTE_V | PTE_R | PTE_W | PTE_U | PTE_A | PTE_D);  // user page
    l0[2] = leaf_pte((u64)pages[1], PTE_V | PTE_X | PTE_A | PTE_D);          // execute-only
    csrw(satp, SATP(root));
    sfence();
    for (u64 mpp = 0; mpp < 4; mpp++) {
        if (mpp == 2 || mpp == 3) continue;  // MPP=3 is not translated: 0x40000000 is PCI space on QEMU
        for (u64 sum = 0; sum < 2; sum++) {
            for (u64 mxr = 0; mxr < 2; mxr++) {
                set_mode_bits(sum, mxr);
                csrc(mstatus, MSTATUS_MPP);
                csrs(mstatus, mpp << 11);
                puts("MPP=");
                putdec((long)mpp);
                puts(" SUM=");
                putdec((long)sum);
                puts(" MXR=");
                putdec((long)mxr);
                puts(":");
                for (u64 page = 0; page < 3; page++) {
                    u64 va = TESTVA + page * PAGE;
                    u64 v = 0xdead;
                    mtrap.count = 0;
                    csrs(mstatus, MSTATUS_MPRV);
                    __asm__ volatile("ld %0, 0(%1)" : "+r"(v) : "r"(va));
                    csrc(mstatus, MSTATUS_MPRV);
                    putc(' ');
                    putc(mtrap.count ? (mtrap.cause == 13 ? 'P' : '?') : '.');
                    mtrap.count = 0;
                    csrs(mstatus, MSTATUS_MPRV);
                    __asm__ volatile("sd %1, 8(%0)" ::"r"(va), "r"(1UL) : "memory");
                    csrc(mstatus, MSTATUS_MPRV);
                    putc(mtrap.count ? (mtrap.cause == 15 ? 'P' : '?') : '.');
                }
                putc('\n');
            }
        }
    }
    csrc(mstatus, MSTATUS_MPP | MSTATUS_SUM | MSTATUS_MXR);
    csrw(satp, 0);
    // M-mode accesses are not translated, whatever satp holds
    csrw(satp, SATP(root));
    show("M-mode load with satp set", *(volatile u64 *)(u64)pages[1]);
    csrw(satp, 0);
}

static u64 s_satp_fun(u64 arg) {
    // S-mode writes satp itself: the next instruction is already translated
    csrw(satp, SATP(root));
    sfence();
    u64 v = *(volatile u64 *)(u64)pages[1];
    csrw(satp, 0);
    leave(v & 0xFFF);
}

int main(void) {
    CLINT_MTIMECMP = ~0UL;
    flag_table();
    access_bits();
    shapes();
    mprv();
    map_identity(0);
    set_mode_bits(0, 0);
    show("S-mode switches paging on and off", enter(1, s_satp_fun, 0));
    (void)huge;
    return 0;
}
