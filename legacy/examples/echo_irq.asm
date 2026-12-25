; Interrupt-driven keyboard. The main program sleeps in wfi; every key raises VEC_KBD and the
; handler echoes it in upper case. 'q' (or the end of the input) quits.
;
; The keyboard interrupt is level-triggered: it stays asserted while a key is waiting (or the
; input has closed), so the handler must take the key with a read of KBD_DATA. Because it is
; enabled in KBD_CTRL, wfi also wakes when a key arrives.
;   try:  vcomp run examples/echo_irq.asm        (type; q quits)
        li      r1, on_key
        st64    [r0 + VEC_KBD], r1
        li      r1, KBD_IRQ_EN
        st64    [r0 + KBD_CTRL], r1
        ei

idle:   wfi
        li      r2, quit
        ld64    r3, [r2]
        cmpi    r3, 0
        beq     idle
        li      r2, s_bye
        call    puts
        halt

on_key:
        push    r2
        push    r3
        ld8     r2, [r0 + KBD_STATUS]
        andi    r2, KBD_READY
        beq     closed                  ; raised by the end of the input, not a key
        ld8     r3, [r0 + KBD_DATA]     ; taking the key clears the interrupt
        cmpi    r3, 'q'
        beq     closed
        cmpi    r3, 'a'
        blt     show
        cmpi    r3, 'z' + 1
        bge     show
        addi    r3, -32
show:   st8     [r0 + CON_OUT], r3
        jmp     leave
closed: st64    [r0 + KBD_CTRL], r0     ; switch the interrupt off (EOF would keep it asserted)
        li      r2, quit
        li      r3, 1
        st64    [r2], r3
leave:  pop     r3
        pop     r2
        iret

puts:   ld8     r3, [r2]
        cmpi    r3, 0
        beq     puts_done
        st8     [r0 + CON_OUT], r3
        addi    r2, 1
        jmp     puts
puts_done:
        ret

quit:   .quad   0
s_bye:  .string "\nbye\n"
