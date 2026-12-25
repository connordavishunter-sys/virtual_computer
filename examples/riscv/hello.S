# hello.S: print a line on the serial console (the 16550 UART) and power the machine off.
# Build: see "Writing programs" in the README.
    .section .text.init
    .globl _start
_start:
    li   t0, 0x10000000          # UART_BASE: write a byte to print it
    la   t1, msg
1:  lbu  t2, 0(t1)
    beqz t2, 2f
    sb   t2, 0(t0)
    addi t1, t1, 1
    j    1b
2:  li   t0, 0x100000            # the power-off device: 0x5555 means "done, success"
    li   t1, 0x5555
    sw   t1, 0(t0)
3:  j    3b
    .section .rodata
msg: .asciz "hello from RISC-V\n"
