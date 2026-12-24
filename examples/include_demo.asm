; .include and sections. Try:  vcomp run examples/include_demo.asm
; Strings and variables live in .data, which the assembler places after all of the code.
        li      r2, greeting
        call    puts
        li      r2, counter
        ld64    r4, [r2]
        addi    r4, 1                   ; 41 -> 42
        st64    [r2], r4
        st64    [r0 + CON_DEC], r4
        call    newline
        li      r2, console_version     ; a label from the included file's .data
        call    puts
        call    newline
        halt

        .include "lib/console.asm"

        .data
greeting: .string "hello from .data\n"
counter:  .quad   41
