#include "rt.h"

// Every compressed encoding, run as a single instruction in a known register state. The output is
// one line per encoding (what trapped and how, which registers and memory changed), so a machine
// that expands even one of the 49152 encodings differently shows up. The instruction sits in the
// middle of a page of `c.ebreak`s: falling off the end of it, or jumping anywhere inside the page,
// ends the case with a breakpoint whose address says where control went.

static u16 code[2048] __attribute__((aligned(4096)));
static u8 scratch[2048] __attribute__((aligned(16)));
static u8 pristine[2048];
static u64 init[32];

extern void run_case(u64 *regs, u64 pc);

static struct frame result;
static u64 r_cause, r_epc, r_tval;

static int hook(struct frame *f) {
    for (int i = 0; i < 32; i++) result.x[i] = f->x[i];
    r_cause = mtrap.cause;
    r_epc = mtrap.epc;
    r_tval = mtrap.tval;
    csrw(mepc, leave_point_addr());
    csrc(mstatus, MSTATUS_MPIE);  // come back with interrupts off
    return 1;
}

static u64 digest = 0xcbf29ce484222325UL;

static void out(char c) {
    digest = (digest ^ (u8)c) * 0x100000001b3UL;
    putc(c);
}

static void out_str(const char *s) {
    while (*s) out(*s++);
}

static void out_hex(u64 v) {
    int started = 0;
    for (int i = 60; i >= 0; i -= 4) {
        int d = (v >> i) & 15;
        if (d || started || i == 0) {
            out("0123456789abcdef"[d]);
            started = 1;
        }
    }
}

static void out_raw(u64 v, int digits) {
    for (int i = digits - 1; i >= 0; i--) out("0123456789abcdef"[(v >> (4 * i)) & 15]);
}

static void out_sdec(long v) {
    if (v < 0) {
        out('-');
        v = -v;
    }
    char buf[24];
    int n = 0;
    do {
        buf[n++] = '0' + v % 10;
        v /= 10;
    } while (v);
    while (n) out(buf[--n]);
}

static int scratch_changed(void) {
    const u64 *a = (const u64 *)scratch, *b = (const u64 *)pristine;
    for (int i = 0; i < 256; i++)
        if (a[i] != b[i]) return 1;
    return 0;
}

int main(void) {
    CLINT_MTIMECMP = ~0UL;
    m_hook = hook;
    csrw(mie, 1UL << 7);
    for (int i = 0; i < 2048; i++) {
        scratch[i] = (u8)(i * 37 + 11);
        pristine[i] = scratch[i];
    }
    for (int i = 0; i < 2048; i++) code[i] = 0x9002;
    u64 base = (u64)scratch + 1024;
    for (int i = 1; i < 32; i++) init[i] = base + 17 * i - 260;

    u64 n = 0;
    for (u64 enc = 0; enc < 65536; enc++) {
        if ((enc & 3) == 3) continue;
        u64 at = 1024 + (n++ & 1);  // halfword index: alternately 4-byte aligned and not
        code[at] = (u16)enc;
        mtrap.count = 0;
        CLINT_MTIMECMP = CLINT_MTIME + 20000;  // some encodings loop for ever
        run_case(init, (u64)&code[at]);
        CLINT_MTIMECMP = ~0UL;
        code[at] = 0x9002;

        out_raw(enc, 4);
        out(' ');
        out_hex(r_cause);
        out_str(" @");
        out_sdec((long)(r_epc - (u64)&code[1024]));
        if (r_cause != 3) {
            out_str(" t");
            out_hex(r_tval);
        }
        for (int i = 1; i < 32; i++) {
            if (result.x[i] != init[i]) {
                out_str(" x");
                out_raw(i, 2);
                out('=');
                out_hex(result.x[i]);
            }
        }
        if (scratch_changed()) {
            out_str(" mem");
            for (int i = 0; i < 2048; i++) {
                if (scratch[i] != pristine[i]) {
                    out_str(" ");
                    out_hex(i);
                    out_str(":");
                    out_hex(scratch[i]);
                    scratch[i] = pristine[i];
                }
            }
        }
        out('\n');
    }
    puts("digest ");
    puthex(digest);
    putc('\n');
    return 0;
}
