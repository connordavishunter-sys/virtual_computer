# hello.S: print a line on the console and exit. Build: see build.sh
    .section .text.init
    .globl _start
_start:
    li   t0, 0x11000000          # DEV_BASE
    la   t1, msg
1:  lbu  t2, 0(t1)
    beqz t2, 2f
    sb   t2, 0x90(t0)            # CON_OUT
    addi t1, t1, 1
    j    1b
2:  sd   zero, 0xC0(t0)          # SYS_EXIT 0
3:  j    3b
    .section .rodata
msg: .asciz "hello from RISC-V\n"
