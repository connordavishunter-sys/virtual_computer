; A program for the monitor to run from disk (see monitor.asm). It is assembled to load at
; 0x8000 and ends with ret, which hands control back to the monitor's prompt.
;
;   vcomp asm examples/user_hello.asm --strip -o hello.bin      ; prints "loaded at 0x8000"
;   truncate -s 64K demo.img
;   dd if=hello.bin of=demo.img bs=512 seek=1 conv=notrunc     ; put it in sector 1
;   vcomp run examples/monitor.asm --disk demo.img
;   > run 1
        .org    0x8000
        li      r2, msg
again:  ld8     r3, [r2]
        cmpi    r3, 0
        beq     done
        st8     [r0 + CON_OUT], r3
        addi    r2, 1
        jmp     again
done:   ret

        .data
msg:    .string "hello from the disk!\n"
