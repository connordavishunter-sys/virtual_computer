// A supervisor-mode program for OpenSBI to start. It uses the SBI the way a kernel does (version,
// extension probing, the console, a timer, power-off), reads the device tree pointer it was given,
// turns paging on, takes a page fault, and writes the UART directly. Every line it prints starts
// with "payload:" so a test can tell it from the firmware's banner.
typedef unsigned long u64;
typedef unsigned int u32;
typedef unsigned short u16;
typedef unsigned char u8;

struct sbiret {
    long error;
    long value;
};

static struct sbiret ecall(long eid, long fid, long a0, long a1, long a2) {
    register long r0 __asm__("a0") = a0;
    register long r1 __asm__("a1") = a1;
    register long r2 __asm__("a2") = a2;
    register long r6 __asm__("a6") = fid;
    register long r7 __asm__("a7") = eid;
    __asm__ volatile("ecall" : "+r"(r0), "+r"(r1) : "r"(r2), "r"(r6), "r"(r7) : "memory");
    return (struct sbiret){r0, r1};
}

#define EID_BASE 0x10
#define EID_TIME 0x54494D45
#define EID_SRST 0x53525354
#define EID_DBCN 0x4442434E
#define EID_HSM 0x48534D
#define EID_LEGACY_PUTCHAR 1

#define csrr(name) ({ u64 _v; __asm__ volatile("csrr %0, " #name : "=r"(_v)); _v; })
#define csrw(name, v) __asm__ volatile("csrw " #name ", %0" ::"r"((u64)(v)))
#define csrs(name, v) __asm__ volatile("csrs " #name ", %0" ::"r"((u64)(v)))

static void putc(char c) { ecall(EID_LEGACY_PUTCHAR, 0, c, 0, 0); }
static void puts(const char *s) {
    while (*s) putc(*s++);
}
static void putdec(long v) {
    char b[24];
    int n = 0;
    u64 u = v < 0 ? -(u64)v : (u64)v;
    do b[n++] = '0' + u % 10; while (u /= 10);
    if (v < 0) putc('-');
    while (n) putc(b[--n]);
}
static void puthex(u64 v) {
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
static void line(const char *name, long v) {
    puts("payload: ");
    puts(name);
    puts(": ");
    putdec(v);
    putc('\n');
}

volatile u64 timer_fired, faults, last_cause, last_tval;

__attribute__((interrupt("supervisor"), aligned(4))) void trap(void) {
    u64 cause = csrr(scause);
    if (cause >> 63) {
        if ((cause & 0xff) == 5) {
            timer_fired++;
            ecall(EID_TIME, 0, -1, 0, 0); // next timer: never
        }
    } else {
        faults++;
        last_cause = cause;
        last_tval = csrr(stval);
        u64 epc = csrr(sepc);
        u16 half = *(volatile u16 *)epc;
        csrw(sepc, epc + ((half & 3) == 3 ? 4 : 2)); // skip the instruction that faulted
    }
}

static u64 root[512] __attribute__((aligned(4096)));
char stack[16384] __attribute__((aligned(16)));

__asm__(".section .text.init\n.globl _start\n_start:\n  la sp, stack+16384\n  call main\n1: j 1b\n");

#define UART ((volatile u8 *)0x10000000UL)

void main(long hartid, u32 *dtb) {
    puts("payload: hello from supervisor mode\n");
    line("hart id", hartid);
    puts("payload: device tree magic: ");
    puts(dtb[0] == 0xedfe0dd0u ? "ok" : "BAD");
    putc('\n');

    // the SBI base extension
    struct sbiret r = ecall(EID_BASE, 0, 0, 0, 0);
    line("sbi spec major", (r.value >> 24) & 0x7f);
    line("sbi spec minor", r.value & 0xffffff);
    line("sbi implementation id", ecall(EID_BASE, 1, 0, 0, 0).value);
    line("probe TIME", ecall(EID_BASE, 3, EID_TIME, 0, 0).value != 0);
    line("probe SRST", ecall(EID_BASE, 3, EID_SRST, 0, 0).value != 0);
    line("probe DBCN", ecall(EID_BASE, 3, EID_DBCN, 0, 0).value != 0);
    line("probe HSM", ecall(EID_BASE, 3, EID_HSM, 0, 0).value != 0);
    line("probe unknown extension", ecall(EID_BASE, 3, 0x12345678, 0, 0).value != 0);
    line("call to unknown extension", ecall(0x12345678, 0, 0, 0, 0).error);

    // the debug console: write a string
    static const char msg[] = "payload: written with the debug console extension\n";
    r = ecall(EID_DBCN, 0, sizeof(msg) - 1, (long)msg, 0);
    line("DBCN bytes written", r.value);

    // the supervisor timer: ask for an interrupt in a little while and wait for it
    csrw(stvec, trap);
    csrs(sie, 1UL << 5);
    csrs(sstatus, 2);
    u64 now = csrr(time);
    ecall(EID_TIME, 0, now + 20000, 0, 0); // 2 ms at 10 MHz
    while (!timer_fired) __asm__ volatile("wfi");
    line("supervisor timer interrupts", timer_fired);

    // the UART directly (S-mode reaches devices; OpenSBI leaves them open)
    const char *s = "payload: written straight to the UART\n";
    while (*s) *UART = *s++;
    line("UART line status", UART[5]);

    // paging: identity-map the first and third gigabyte (devices and RAM), turn it on
    root[0] = (0x00000000UL >> 2) | 0xC7;  // V R W A D: devices
    root[2] = (0x80000000UL >> 2) | 0xCF;  // V R W X A D: RAM
    csrw(satp, (8UL << 60) | ((u64)root >> 12));
    __asm__ volatile("sfence.vma" ::: "memory");
    line("paging on, satp mode", csrr(satp) >> 60);
    // a page that is not mapped: the load faults, the handler skips it
    volatile u64 *hole = (volatile u64 *)0xC0000000UL;
    u64 got = *hole;
    (void)got;
    line("load page faults", faults);
    line("fault cause (13 = load page fault)", last_cause);
    puts("payload: fault address: ");
    puthex(last_tval);
    putc('\n');
    // a write to a read-only mapping
    root[1] = (0x40000000UL >> 2) | 0xC3; // V R A D, no write
    __asm__ volatile("sfence.vma" ::: "memory");
    *(volatile u64 *)0x40000000UL = 1;
    line("store page faults", faults);
    line("fault cause (15 = store page fault)", last_cause);
    csrw(satp, 0);
    __asm__ volatile("sfence.vma" ::: "memory");

    puts("payload: shutting down\n");
    ecall(EID_SRST, 0, 0, 0, 0); // shutdown, no reason
    puts("payload: SHUTDOWN RETURNED\n");
    for (;;) {}
}
