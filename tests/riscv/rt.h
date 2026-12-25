// Runtime for the bare-metal test programs. They run on pebble and on QEMU's virt machine, and
// print the same transcript on both (build.sh builds each twice, with and without -DQEMU).
#ifndef RT_H
#define RT_H

typedef unsigned long u64;
typedef unsigned int u32;
typedef unsigned char u8;
typedef unsigned short u16;

// Where the console and the "stop the machine" register are differs between the two machines. They
// are variables, not constants, so that the code (and so every address) is the same in both builds.
extern volatile u64 con_addr;
extern volatile u64 halt_addr;
extern volatile u32 halt_value;
#define CLINT_BASE 0x2000000UL
#define CLINT_MSIP (*(volatile u32 *)(CLINT_BASE + 0x0))
#define CLINT_MTIMECMP (*(volatile u64 *)(CLINT_BASE + 0x4000))
#define CLINT_MTIME (*(volatile u64 *)(CLINT_BASE + 0xBFF8))

static inline void putc(char c) { *(volatile u8 *)con_addr = (u8)c; }
void puts(const char *s);
void puthex(u64 v);
void putdec(long v);
// "name: 0xvalue\n"
void show(const char *name, u64 v);
void halt(void) __attribute__((noreturn));

#define csrr(name) ({ u64 _v; __asm__ volatile("csrr %0, " #name : "=r"(_v)); _v; })
#define csrw(name, v) __asm__ volatile("csrw " #name ", %0" ::"r"((u64)(v)))
#define csrs(name, v) __asm__ volatile("csrs " #name ", %0" ::"r"((u64)(v)))
#define csrc(name, v) __asm__ volatile("csrc " #name ", %0" ::"r"((u64)(v)))
#define csrrw_(name, v) ({ u64 _v; __asm__ volatile("csrrw %0, " #name ", %1" : "=r"(_v) : "r"((u64)(v))); _v; })

#define MSTATUS_SIE (1UL << 1)
#define MSTATUS_MIE (1UL << 3)
#define MSTATUS_SPIE (1UL << 5)
#define MSTATUS_MPIE (1UL << 7)
#define MSTATUS_SPP (1UL << 8)
#define MSTATUS_MPP (3UL << 11)
#define MSTATUS_MPRV (1UL << 17)
#define MSTATUS_SUM (1UL << 18)
#define MSTATUS_MXR (1UL << 19)
#define MSTATUS_TVM (1UL << 20)
#define MSTATUS_TW (1UL << 21)
#define MSTATUS_TSR (1UL << 22)

// A trap frame, as the entry code saves it: x[i] is register i (x[2] is the interrupted sp).
struct frame {
    u64 x[32];
};
#define A0 10
#define A1 11
#define A7 17

// What the last trap into M-mode / S-mode looked like.
struct trapinfo {
    u64 count, cause, epc, tval, status;
};
extern struct trapinfo mtrap, strap;
// Optional hooks. Return 1 if the hook dealt with the trap (it may edit the frame and the epc);
// 0 to get the default (advance past the instruction).
extern int (*m_hook)(struct frame *);
extern int (*s_hook)(struct frame *);

extern char leave_point[];
static inline u64 leave_point_addr(void) { return (u64)leave_point; }
#define EXIT_TO_M 0x7F
// Run fn(arg) in mode (0 = U, 1 = S) and return the value it passes to `ecall` with a7 = EXIT_TO_M.
u64 enter(u64 mode, u64 (*fn)(u64), u64 arg);
static inline void leave(u64 v) __attribute__((noreturn));
static inline void leave(u64 v) {
    register u64 a0_ __asm__("a0") = v;
    __asm__ volatile("li a7, 0x7f\n ecall" : "+r"(a0_)::"a7");
    for (;;) {}
}
// Leave through a store fault at a magic address: for when ecall is delegated to S-mode.
#define EXIT_FAULT_ADDR 0x7F7F7F7F00UL
static inline void leave_by_fault(u64 v) __attribute__((noreturn));
static inline void leave_by_fault(u64 v) {
    register u64 a0_ __asm__("a0") = v;
    register u64 a1_ __asm__("a1") = EXIT_FAULT_ADDR;
    __asm__ volatile("sd zero, 0(a1)" : "+r"(a0_), "+r"(a1_));
    for (;;) {}
}
// Same, but the S-mode handler path: lets S-mode code install stvec = s_trap_entry.
extern char s_trap_entry[];
extern char m_trap_entry[];
void set_stack_for_s(void);

void show_trap(const char *what, struct trapinfo *t);

// Run `stmt`, then say whether it trapped into M-mode and how.
#define EXPECT(label, ...) do { mtrap.count = 0; __VA_ARGS__; puts(label); if (!mtrap.count) puts(": no trap\n"); else show_trap("", &mtrap); } while (0)
#define EXPECT_S(label, ...) do { strap.count = 0; mtrap.count = 0; __VA_ARGS__; puts(label); if (strap.count) show_trap(" (S)", &strap); else if (mtrap.count) show_trap(" (M)", &mtrap); else puts(": no trap\n"); } while (0)
#endif
