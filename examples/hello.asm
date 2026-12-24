; Hello, world. Console output is a device register: storing a byte to CON_OUT prints it.
        li      r2, msg
        call    puts
        halt

; puts: print the NUL-terminated string at r2 (clobbers r2, r3)
puts:   ld8     r3, [r2]
        cmpi    r3, 0
        beq     done
        st8     [r0 + CON_OUT], r3
        addi    r2, 1
        jmp     puts
done:   ret

msg:    .string "Hello, world!\n"
