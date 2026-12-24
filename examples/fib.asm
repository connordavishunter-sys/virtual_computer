; Print the first 20 Fibonacci numbers.
; CON_DEC prints a 64-bit value in decimal; CON_OUT prints a character.
        li      r6, 0           ; a
        li      r7, 1           ; b
        li      r8, 20          ; count
        li      r4, ' '
next:
        st64    [r0 + CON_DEC], r6
        st8     [r0 + CON_OUT], r4

        mov     r9, r6          ; t = a + b
        add     r9, r7
        mov     r6, r7          ; a = b
        mov     r7, r9          ; b = t
        addi    r8, -1
        bne     next            ; addi set the Z flag

        li      r4, '\n'
        st8     [r0 + CON_OUT], r4
        halt
