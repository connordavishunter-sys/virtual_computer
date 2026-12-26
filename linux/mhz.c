// mhz: an approximate clock speed, for the emulator.
//
// Pebble does not model cycles: every instruction takes one step, so "the clock speed" of the
// machine is how many instructions per second the emulator gets through, as seen from inside.
// This runs loops with a known number of instructions per pass (plain ALU work, loads and
// stores, multiplies), times them against the kernel's monotonic clock, and prints millions of
// instructions per second, which is MHz for a core that does one instruction every cycle.
// The first line of the report is the answer; the rest shows how much it moves with the mix.
//
// With --steps-timer N the clock itself is the instruction count (one tick per N instructions),
// so the answer is the speed that setting gives the machine, not the speed of the host.
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

typedef unsigned long u64;

static u64 now_ns(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return (u64)t.tv_sec * 1000000000ul + (u64)t.tv_nsec;
}

// each loop body is written in assembly so the instruction count per pass is exact
#define LOOP(name, per_pass, body)                                                                       \
    static void name(u64 n, long *buf) {                                                                 \
        register u64 count __asm__("a0") = n;                                                            \
        register long *p __asm__("a1") = buf;                                                            \
        __asm__ volatile("1:\n" body "addi a0, a0, -1\nbnez a0, 1b\n"                                    \
                         : "+r"(count), "+r"(p)                                                          \
                         :                                                                               \
                         : "t0", "t1", "t2", "t3", "t4", "memory");                                      \
    }                                                                                                    \
    enum { name##_per = per_pass }

// 8 ALU instructions that depend on each other, plus the counter and the branch: 10 a pass
LOOP(alu, 10,
     "add t0, t0, t1\nxor t1, t1, t0\nadd t2, t2, t0\nor t3, t3, t1\n"
     "sub t0, t0, t2\nand t1, t1, t3\nadd t4, t4, t0\nxor t2, t2, t4\n");
// 2 loads and 2 stores, and the same two: 6 a pass
LOOP(mem, 6, "ld t0, 0(a1)\nsd t0, 8(a1)\nld t1, 16(a1)\nsd t1, 24(a1)\n");
// multiplies and a divide: 6 a pass
LOOP(mul, 6, "mul t0, t0, t1\nmulhu t2, t0, t1\nadd t1, t1, t2\nremu t3, t0, t1\n");

typedef void (*loop_fn)(u64, long *);

// Runs the loop for about `want_ns`: doubles the pass count until a run is long enough, then
// reports the last run. Returns instructions per second.
static double measure(loop_fn f, int per_pass, u64 want_ns, long *buf) {
    u64 n = 1 << 12, ns = 0;
    for (;;) {
        u64 t0 = now_ns();
        f(n, buf);
        ns = now_ns() - t0;
        if (ns >= want_ns || n > (1ul << 40)) break;
        // aim past the target in one step when the run was long enough to trust
        n = ns > want_ns / 64 ? (u64)((double)n * (double)want_ns / (double)ns * 1.1) + 1 : n * 8;
    }
    return (double)n * per_pass * 1e9 / (double)(ns ? ns : 1);
}

int main(int argc, char **argv) {
    u64 want_ms = 400;
    int rounds = 3;
    for (int i = 1; i < argc; i++) {
        if (!strcmp(argv[i], "-t") && i + 1 < argc) want_ms = strtoul(argv[++i], 0, 10);
        else if (!strcmp(argv[i], "-n") && i + 1 < argc) rounds = atoi(argv[++i]);
        else {
            fprintf(stderr, "usage: mhz [-t MS_PER_RUN] [-n ROUNDS]\n");
            return 2;
        }
    }
    static long buf[8];
    struct { const char *name; loop_fn f; int per; double best; } k[] = {
        {"alu", alu, alu_per, 0}, {"load/store", mem, mem_per, 0}, {"mul/div", mul, mul_per, 0},
    };
    for (int r = 0; r < rounds; r++)
        for (int i = 0; i < 3; i++) {
            double v = measure(k[i].f, k[i].per, want_ms * 1000000ul, buf);
            if (v > k[i].best) k[i].best = v;
        }
    double mean = (k[0].best + k[1].best + k[2].best) / 3;
    printf("approx. clock speed: %.0f MHz (if one instruction takes one cycle)\n", mean / 1e6);
    for (int i = 0; i < 3; i++) printf("  %-10s %8.1f MIPS\n", k[i].name, k[i].best / 1e6);
    return 0;
}
