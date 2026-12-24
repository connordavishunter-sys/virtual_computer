; Echo the keyboard to the console in upper case until the input ends.
; KBD_STATUS has KBD_READY set while a key is waiting and KBD_EOF once input is closed.
; Reading KBD_DATA takes the next key. Try:  echo "hello" | vcomp run examples/echo.asm
poll:   ld8     r2, [r0 + KBD_STATUS]
        andi    r2, KBD_EOF
        bne     done
        ld8     r2, [r0 + KBD_STATUS]
        andi    r2, KBD_READY
        beq     poll            ; nothing yet: keep polling

        ld8     r3, [r0 + KBD_DATA]
        cmpi    r3, 'a'
        blt     out
        cmpi    r3, 'z' + 1
        bge     out
        addi    r3, -32
out:    st8     [r0 + CON_OUT], r3
        jmp     poll
done:   halt
