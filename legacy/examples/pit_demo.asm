; PIT demo: the timer fires every 500 ms; the handler counts ticks and prints them.
; The main loop sleeps with wfi until 5 ticks have happened.
        li      r1, on_timer
        st64    [r0 + VEC_PIT], r1   ; vector table entry 0 (the table lives at address 0)
        li      r1, 500
        pit     r1              ; period in milliseconds (0 disables)
        ei                      ; interrupts are off at reset

wait:   wfi                     ; sleep until the next interrupt is pending
        li      r2, ticks
        ld64    r3, [r2]
        cmpi    r3, 5
        blt     wait

        di
        pit     r0              ; r0 is always 0: turn the PIT off
        li      r2, s_done
        call    puts
        halt

; Interrupt handler for vector 0 (the PIT). Interrupts are disabled on entry;
; iret restores the flags (and so re-enables them). Save every register we touch.
on_timer:
        push    lr
        push    r2
        push    r3
        push    r4
        li      r2, ticks
        ld64    r4, [r2]
        addi    r4, 1
        st64    [r2], r4
        li      r2, s_tick
        call    puts
        st64    [r0 + CON_DEC], r4
        li      r3, 10
        st8     [r0 + CON_OUT], r3
        pop     r4
        pop     r3
        pop     r2
        pop     lr
        iret

puts:   ld8     r3, [r2]
        cmpi    r3, 0
        beq     puts_done
        st8     [r0 + CON_OUT], r3
        addi    r2, 1
        jmp     puts
puts_done:
        ret

ticks:  .quad   0
s_tick: .string "tick "
s_done: .string "done\n"
