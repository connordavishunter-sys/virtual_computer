// A tiny /init for the first Linux boot: no C library, just system calls. It says hello, shows
// what the kernel knows about the machine, then echoes lines typed on the console until "exit"
// (or end of input), and powers the machine off.
typedef unsigned long u64;

static long sys(long n, long a, long b, long c, long d) {
    register long a0 __asm__("a0") = a;
    register long a1 __asm__("a1") = b;
    register long a2 __asm__("a2") = c;
    register long a3 __asm__("a3") = d;
    register long a4 __asm__("a4") = 0; // the fifth argument: mount() reads it
    register long a7 __asm__("a7") = n;
    __asm__ volatile("ecall" : "+r"(a0) : "r"(a1), "r"(a2), "r"(a3), "r"(a4), "r"(a7) : "memory");
    return a0;
}

#define WRITE 64
#define READ 63
#define OPENAT 56
#define MOUNT 40
#define MKDIRAT 34
#define UNAME 160
#define REBOOT 142
#define SYNC 81
#define CLOCK_GETTIME 113
#define NANOSLEEP 101

static unsigned long slen(const char *s) {
    unsigned long n = 0;
    while (s[n]) n++;
    return n;
}
static void puts_(const char *s) { sys(WRITE, 1, (long)s, slen(s), 0); }
static void putdec(u64 v) {
    char b[24];
    int n = 24;
    b[--n] = 0;
    do b[--n] = '0' + v % 10; while (v /= 10);
    puts_(b + n);
}

static void show_file(const char *path, int max_lines) {
    int fd = sys(OPENAT, -100, (long)path, 0, 0);
    if (fd < 0) {
        puts_("init: cannot open ");
        puts_(path);
        puts_("\n");
        return;
    }
    char buf[2048];
    long n = sys(READ, fd, (long)buf, sizeof(buf) - 1, 0);
    for (long i = 0, lines = 0; i < n && lines < max_lines; i++) {
        sys(WRITE, 1, (long)&buf[i], 1, 0);
        if (buf[i] == '\n') lines++;
    }
}

struct utsname {
    char sys[65], node[65], rel[65], ver[65], mach[65], dom[65];
};

void main(void) {
    puts_("\ninit: hello from user space\n");
    struct utsname u;
    if (sys(UNAME, (long)&u, 0, 0, 0) == 0) {
        puts_("init: kernel ");
        puts_(u.sys);
        puts_(" ");
        puts_(u.rel);
        puts_(" on ");
        puts_(u.mach);
        puts_("\n");
    }
    sys(MKDIRAT, -100, (long)"/proc", 0555, 0);
    sys(MOUNT, (long)"proc", (long)"/proc", (long)"proc", 0);
    show_file("/proc/cpuinfo", 12);
    show_file("/proc/meminfo", 3);
    show_file("/proc/interrupts", 12);

    long ts[2];
    sys(CLOCK_GETTIME, 1, (long)ts, 0, 0);
    puts_("init: uptime ");
    putdec(ts[0]);
    puts_(" s\n");
    long req[2] = {0, 20000000}; // 20 ms
    sys(NANOSLEEP, (long)req, 0, 0, 0);
    long ts2[2];
    sys(CLOCK_GETTIME, 1, (long)ts2, 0, 0);
    puts_("init: slept ");
    putdec((ts2[0] - ts[0]) * 1000 + (ts2[1] - ts[1]) / 1000000);
    puts_(" ms (asked for 20)\n");

    puts_("init: type something; \"exit\" powers off\n");
    for (;;) {
        puts_("> ");
        char line[128];
        long n = 0;
        for (;;) {
            char c;
            long r = sys(READ, 0, (long)&c, 1, 0);
            if (r <= 0) {
                if (n == 0) goto done;
                break;
            }
            if (c == '\n') break;
            if (n < (long)sizeof(line) - 1) line[n++] = c;
        }
        line[n] = 0;
        if (n == 4 && line[0] == 'e' && line[1] == 'x' && line[2] == 'i' && line[3] == 't') break;
        puts_("you said: ");
        puts_(line);
        puts_("\n");
    }
done:
    puts_("init: powering off\n");
    sys(SYNC, 0, 0, 0, 0);
    sys(REBOOT, 0xfee1dead, 672274793, 0x4321fedc, 0); // LINUX_REBOOT_CMD_POWER_OFF
    for (;;) {}
}

__asm__(".section .text.init\n.globl _start\n_start:\n  .option push\n  .option norelax\n  la gp, __global_pointer$\n  .option pop\n  call main\n1: j 1b\n");
