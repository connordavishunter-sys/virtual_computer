# Startup, trap entry points and `enter` for the test programs.
    .section .text.init
    .globl _start
_start:
    la   sp, stack_top
    la   t0, mstack_top
    csrw mscratch, t0
    la   t0, m_trap_entry
    csrw mtvec, t0
    # let S and U mode reach everything (QEMU, like the spec, denies them otherwise)
    li   t0, -1
    csrw pmpaddr0, t0
    li   t0, 0x1f
    csrw pmpcfg0, t0
    call main
    call halt

    .macro SAVE_ALL
    addi sp, sp, -272
    sd   x1, 8(sp)
    sd   x3, 24(sp)
    sd   x4, 32(sp)
    sd   x5, 40(sp)
    sd   x6, 48(sp)
    sd   x7, 56(sp)
    sd   x8, 64(sp)
    sd   x9, 72(sp)
    sd   x10, 80(sp)
    sd   x11, 88(sp)
    sd   x12, 96(sp)
    sd   x13, 104(sp)
    sd   x14, 112(sp)
    sd   x15, 120(sp)
    sd   x16, 128(sp)
    sd   x17, 136(sp)
    sd   x18, 144(sp)
    sd   x19, 152(sp)
    sd   x20, 160(sp)
    sd   x21, 168(sp)
    sd   x22, 176(sp)
    sd   x23, 184(sp)
    sd   x24, 192(sp)
    sd   x25, 200(sp)
    sd   x26, 208(sp)
    sd   x27, 216(sp)
    sd   x28, 224(sp)
    sd   x29, 232(sp)
    sd   x30, 240(sp)
    sd   x31, 248(sp)
    .endm
    .macro LOAD_ALL
    ld   x1, 8(sp)
    ld   x3, 24(sp)
    ld   x4, 32(sp)
    ld   x5, 40(sp)
    ld   x6, 48(sp)
    ld   x7, 56(sp)
    ld   x8, 64(sp)
    ld   x9, 72(sp)
    ld   x10, 80(sp)
    ld   x11, 88(sp)
    ld   x12, 96(sp)
    ld   x13, 104(sp)
    ld   x14, 112(sp)
    ld   x15, 120(sp)
    ld   x16, 128(sp)
    ld   x17, 136(sp)
    ld   x18, 144(sp)
    ld   x19, 152(sp)
    ld   x20, 160(sp)
    ld   x21, 168(sp)
    ld   x22, 176(sp)
    ld   x23, 184(sp)
    ld   x24, 192(sp)
    ld   x25, 200(sp)
    ld   x26, 208(sp)
    ld   x27, 216(sp)
    ld   x28, 224(sp)
    ld   x29, 232(sp)
    ld   x30, 240(sp)
    ld   x31, 248(sp)
    .endm

    .align 2
    .globl m_trap_entry
m_trap_entry:
    csrrw sp, mscratch, sp          # sp = handler stack, mscratch = interrupted sp
    SAVE_ALL
    csrr t0, mscratch
    sd   t0, 16(sp)
    mv   a0, sp
    call c_mtrap
    addi t0, sp, 272
    csrw mscratch, t0               # the handler stack for next time
    LOAD_ALL
    ld   sp, 16(sp)
    mret

    .align 2
    .globl s_trap_entry
s_trap_entry:
    csrrw sp, sscratch, sp
    SAVE_ALL
    csrr t0, sscratch
    sd   t0, 16(sp)
    mv   a0, sp
    call c_strap
    addi t0, sp, 272
    csrw sscratch, t0
    LOAD_ALL
    ld   sp, 16(sp)
    sret

# u64 enter(u64 mode, u64 (*fn)(u64), u64 arg)
    .globl enter
enter:
    addi sp, sp, -112
    sd   ra, 0(sp)
    sd   s0, 8(sp)
    sd   s1, 16(sp)
    sd   s2, 24(sp)
    sd   s3, 32(sp)
    sd   s4, 40(sp)
    sd   s5, 48(sp)
    sd   s6, 56(sp)
    sd   s7, 64(sp)
    sd   s8, 72(sp)
    sd   s9, 80(sp)
    sd   s10, 88(sp)
    sd   s11, 96(sp)
    la   t0, saved_sp
    sd   sp, 0(t0)
    csrr t1, mstatus
    li   t2, 0x1800
    not  t2, t2
    and  t1, t1, t2
    slli t3, a0, 11
    or   t1, t1, t3
    csrw mstatus, t1
    csrw mepc, a1
    mv   a0, a2
    la   sp, lower_stack_top
    mret

    .globl leave_point
leave_point:
    la   t0, saved_sp
    ld   sp, 0(t0)
    ld   ra, 0(sp)
    ld   s0, 8(sp)
    ld   s1, 16(sp)
    ld   s2, 24(sp)
    ld   s3, 32(sp)
    ld   s4, 40(sp)
    ld   s5, 48(sp)
    ld   s6, 56(sp)
    ld   s7, 64(sp)
    ld   s8, 72(sp)
    ld   s9, 80(sp)
    ld   s10, 88(sp)
    ld   s11, 96(sp)
    addi sp, sp, 112
    ret

    .globl set_stack_for_s
set_stack_for_s:
    la   t0, sstack_top
    csrw sscratch, t0
    ret

    .section .bss
    .align 4
    .globl saved_sp
saved_sp: .space 8
    .space 8192
stack_top:
    .space 8192
mstack_top:
    .space 8192
sstack_top:
    .space 8192
    .globl lower_stack_top
lower_stack_top:
