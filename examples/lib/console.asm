; A tiny console library, pulled in with .include. Code goes in .text and its data in .data;
; the assembler puts every .text item before every .data item, so including this file in the
; middle of a program is fine. (The program starts at the first .text item, so include libraries
; *after* your main code, or begin with a jmp.)
        .text
; puts: print the NUL-terminated string at r2 (clobbers r2, r3)
puts:   ld8     r3, [r2]
        cmpi    r3, 0
        beq     puts_done
        st8     [r0 + CON_OUT], r3
        addi    r2, 1
        jmp     puts
puts_done:
        ret

; newline: print '\n' (clobbers r3)
newline:
        li      r3, 10
        st8     [r0 + CON_OUT], r3
        ret

        .data
console_version: .string "console 1.0"
