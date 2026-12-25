// synth.c: real-time sound. Computes a tone as it plays and streams it to the sound device, with a
// note-channel blip on top. It is interrupt driven: the device raises an interrupt when its queue
// runs low, the handler tops it up, and main sleeps in wfi between times. The pitch steps up once
// a second for three seconds.
//
// Build:
//   clang --target=riscv64 -march=rv64imac -mabi=lp64 -mcmodel=medany -ffreestanding -fno-pic -O2 \
//     -nostdlib -static -fuse-ld=lld -Wl,-T,link.ld -Wl,--no-relax synth.c -o synth.elf
// Run it:  pebble run synth.elf --audio       (or --wav out.wav)
typedef unsigned long u64;
typedef unsigned int u32;
typedef short s16;

#define DEV 0x11000000UL
#define REG(off) (*(volatile u64 *)(DEV + (off)))
#define UART 0x10000000UL /* the serial console: write a byte to print it */
#define SYS_EXIT 0xC0
#define AUDIO_CMD 0xF8
#define TIME_MS 0x110
#define PCM_CMD 0x120
#define PCM_CTRL 0x128
#define PCM_WATER 0x130
#define PLIC 0x0C000000UL
#define IRQ_PCM 3

#define RATE 44100
#define CHUNK 512
#define WATER 1500 /* wake when fewer than this many samples (34 ms) are queued */

struct pcm_block {
    u64 op, status, addr, count, written, free, queued, underruns;
};
struct audio_block {
    u64 op, status, addr, count[4], free[4], busy;
};

static struct pcm_block blk __attribute__((aligned(64)));
static struct audio_block ablk __attribute__((aligned(64)));
static s16 buf[CHUNK] __attribute__((aligned(8)));
static u32 notes[2048] __attribute__((aligned(8)));
static u32 phase;
char stack[8192] __attribute__((aligned(16)));

__asm__(".section .text.init\n.globl _start\n_start:\n  la sp, stack+8192\n  call main\n1: j 1b\n");

static void print(const char *s) {
    while (*s) *(volatile char *)UART = *s++;
}

static void print_dec(u64 v) {
    char digits[20];
    int n = 0;
    do digits[n++] = '0' + v % 10; while (v /= 10);
    while (n) *(volatile char *)UART = digits[--n];
}

static u32 pitch_hz(void) {
    u64 s = REG(TIME_MS) / 1000; // 0, 1, 2: A, then up a fourth, then up a fifth
    return s == 0 ? 440 : s == 1 ? 587 : 880;
}

// Fill buf with n samples of a triangle wave at the current pitch (about -15 dB).
static void fill(int n) {
    u32 step = (u32)(((u64)pitch_hz() << 32) / RATE);
    for (int i = 0; i < n; i++) {
        u32 p = phase;
        phase += step;
        int t = (p < 0x80000000u ? p >> 15 : ~p >> 15) - 32768; // -32768 .. 32767
        buf[i] = (s16)(t / 5);
    }
}

static u64 stream(u64 op, int n) {
    blk.op = op;
    blk.addr = (u64)buf;
    blk.count = n;
    REG(PCM_CMD) = (u64)&blk;
    return blk.written;
}

// Keep the queue near full.
static void top_up(void) {
    stream(0, 0); // INFO: how much room is there?
    while (blk.free >= CHUNK) {
        fill(CHUNK);
        stream(1, CHUNK); // WRITE
    }
}

__attribute__((interrupt("machine"), aligned(4))) void trap(void) {
    volatile u32 *claim = (volatile u32 *)(PLIC + 0x200004);
    u32 src = *claim;
    top_up();
    *claim = src;
}

int main(void) {
    // a blip on note channel 0: 1760 Hz square, 80 ms (the top two tone bits pick the instrument)
    notes[0] = (u32)(1760 | 0x4000) | ((u32)(RATE * 80 / 1000) << 16);
    ablk.op = 1; // AUDIO_PLAY
    ablk.addr = (u64)notes;
    ablk.count[0] = 1;
    REG(AUDIO_CMD) = (u64)&ablk;

    __asm__ volatile("csrw mtvec, %0" ::"r"(trap));
    *(volatile u32 *)(PLIC + 4 * IRQ_PCM) = 1;      // priority
    *(volatile u32 *)(PLIC + 0x2000) = 1u << IRQ_PCM; // enable, hart 0 machine context
    __asm__ volatile("csrs mie, %0" ::"r"(1UL << 11));  // external interrupts
    __asm__ volatile("csrs mstatus, %0" ::"r"(8UL));    // global enable

    top_up();
    REG(PCM_WATER) = WATER;
    REG(PCM_CTRL) = 1; // raise the interrupt when the queue runs low

    while (REG(TIME_MS) < 3000) __asm__ volatile("wfi");

    REG(PCM_CTRL) = 0;
    stream(0, 0);
    while (blk.queued > 0) stream(0, 0); // let the rest play out
    print("underruns: ");
    print_dec(blk.underruns); // 0 when the handler kept up
    print("\n");
    REG(SYS_EXIT) = 0;
    for (;;) {}
}
