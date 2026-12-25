; macros.asm - a handful of general-purpose macros. This file emits nothing by itself.
;
; Macros must be defined before they are used, so include it at the top of a program:
;       .include "lib/macros.asm"
; `print` and `println` call `puts` and `newline` from lib/console.asm; include that too (anywhere,
; typically after the main code). Registers a macro clobbers are listed after its name.

; ---- registers
; inc r [, n] / dec r [, n]: add or subtract n (default 1)
        .macro  inc r, by=1
        addi    \r, \by
        .endm
        .macro  dec r, by=1
        addi    \r, -\by
        .endm
; clr r: r = 0.  neg r: r = -r
        .macro  clr r
        li      \r, 0
        .endm
        .macro  neg r
        not     \r
        addi    \r, 1
        .endm

; ---- the stack. pop2 undoes push2 with the same arguments.
        .macro  push2 a, b
        push    \a
        push    \b
        .endm
        .macro  pop2 a, b
        pop     \b
        pop     \a
        .endm
; enter / leave: a subroutine that calls others saves lr on entry and returns with leave
        .macro  enter
        push    lr
        .endm
        .macro  leave
        pop     lr
        ret
        .endm

; ---- compare with a constant and branch: beqi r, 5, label
        .macro  beqi r, imm, target
        cmpi    \r, \imm
        beq     \target
        .endm
        .macro  bnei r, imm, target
        cmpi    \r, \imm
        bne     \target
        .endm
; signed
        .macro  blti r, imm, target
        cmpi    \r, \imm
        blt     \target
        .endm
        .macro  bgei r, imm, target
        cmpi    \r, \imm
        bge     \target
        .endm
; unsigned
        .macro  bltui r, imm, target
        cmpi    \r, \imm
        bltu    \target
        .endm
        .macro  bgeui r, imm, target
        cmpi    \r, \imm
        bgeu    \target
        .endm
        .macro  bz r, target
        cmpi    \r, 0
        beq     \target
        .endm
        .macro  bnz r, target
        cmpi    \r, 0
        bne     \target
        .endm
; bdiv r, n, label: branch if r is divisible by the constant n (clobbers r12, r13)
        .macro  bdiv r, n, target
        mov     r12, \r
        li      r13, \n
        remu    r12, r13
        beq     \target
        .endm

; ---- the console
; putc ch: print one character, e.g. putc 'x' or putc 10 (clobbers r1)
        .macro  putc ch
        li      r1, \ch
        st8     [r0 + CON_OUT], r1
        .endm
; print "text" / println "text": the string goes in .data (clobbers r2, r3)
        .macro  print text
        .data
str\@:  .string \text
        .text
        li      r2, str\@
        call    puts
        .endm
        .macro  println text
        print   \text
        call    newline
        .endm
; print_dec r (signed), print_udec r, print_hex r: print a register's value
        .macro  print_dec r
        st64    [r0 + CON_DEC], \r
        .endm
        .macro  print_udec r
        st64    [r0 + CON_UDEC], \r
        .endm
        .macro  print_hex r
        st64    [r0 + CON_HEX], \r
        .endm

; ---- the machine
; exit [code]: stop with an exit code (default 0; clobbers r1)
        .macro  exit code=0
        li      r1, \code
        st64    [r0 + SYS_EXIT], r1
        .endm

; ---- variables in memory
; ldv r, var: r = the 64-bit variable `var`.  stv var, r: var = r (clobbers r9)
        .macro  ldv r, var
        li      \r, \var
        ld64    \r, [\r]
        .endm
        .macro  stv var, r
        li      r9, \var
        st64    [r9], \r
        .endm
