; forth.asm - a compiling Forth for vcomp, written in vcomp assembly.
;
;   vcomp run examples/forth.asm                      # type at it; bye (or end of input) quits
;   vcomp run examples/forth.asm --disk demo.img      # adds INCLUDE name, for source kept on the disk
;
; Words are compiled to machine code (subroutine threading): `: sq dup * ;` becomes
;     call dup ; call * ; ret
; where each `call` is a real vcomp instruction (call rel32), and IF/BEGIN/DO ... compile native
; compare-and-branch instructions with their offsets patched in later. `call` leaves the return
; address in lr, so a definition that calls anything starts with `push lr` and ends with `pop lr` /
; `ret`. The hardware stack is the return stack: >R, R> and the DO ... LOOP counters live on it,
; above the saved lr's, and a word that uses them must leave it as it found it.
;
; This file is only the kernel: the primitives, the compiler and the outer interpreter. The rest of
; the vocabulary is written in Forth, in forth/prelude.fs, which is embedded here with .incbin and
; interpreted at start-up.
;
; Registers
;   r13  data stack pointer; the stack grows down and r13 points at the top item (a cell is 8 bytes)
;   sp   return stack (the hardware stack)
;   r1-r9   scratch in every routine; r10-r12 survive calls to the kernel's own helpers
;
; Dictionary entry (the same for built-in and user words):
;     +0 link (the previous entry)   +8 xt (where the code is)   +16 flags and name length   +17 name
;   flags: IMMEDIATE = 0x80, hidden (being defined) = 0x40; length is the low 6 bits.
;   The built-in words are a table in .data that start-up links together; new definitions are built
;   upward from DICT_START, header first, then code, so the xt of a new word is right after its name.
;
; Memory:  0x100 this program (and the prelude);  0x7000-0x7bff the file-system buffers
;          (lib/fs.asm);  DICT_START and up: the dictionary;  below the top of RAM: the file buffer
;          for INCLUDE (32 KiB), the data stack (16 KiB), then the return stack (16 KiB).

        .equ    F_IMM, 0x80
        .equ    F_HID, 0x40
        .equ    F_LEN, 0x3f
        .equ    NAME_MAX, 31
        .equ    DICT_START, 0x8000
        .equ    TIB_SIZE, 255           ; the longest line you can type
        .equ    TICK_MS, 10             ; the PIT period while waiting for a key
        .equ    RSTACK_SIZE, 0x4000
        .equ    DSTACK_SIZE, 0x4000
        .equ    FILEBUF_SIZE, 0x8000
        .equ    STACK_GUARD, 0x5a5a5a5a5a5a5a5a ; sits just below the bottom of the data stack
        .equ    ORIG_TAG, 0x4000000000000000    ; marks a control item as a forward branch to patch

; The encodings the compiler writes by hand (byte 0 is opcode << 2 | immediate size; 2 = 32 bits).
; tests/forth.rs checks them against the disassembler.
        .equ    OP_RET, 8
        .equ    OP_JMP, 202
        .equ    OP_BEQ, 206
        .equ    OP_BNE, 210
        .equ    OP_CALL, 230
        .equ    OP_LI32, 134
        .equ    OP_LI64, 135

        .include "lib/macros.asm"

; ---- macros for the kernel
        .macro  dpush r                 ; push a register on the data stack
        addi    r13, -8
        st64    [r13 + 0], \r
        .endm
        .macro  dpop r
        ld64    \r, [r13 + 0]
        addi    r13, 8
        .endm
        .macro  emit tpl                ; append a code template (see the end of this file)
        li      r2, \tpl
        li      r3, \tpl\()_end
        call    emit_tpl
        .endm
        .macro  fail msg                ; print a message and go back to the prompt
        li      r2, \msg
        jmp     abort
        .endm
        .macro  lower r, t              ; fold an upper-case letter in r to lower case (t is scratch)
        mov     \t, \r
        addi    \t, -65
        cmpi    \t, 26
        bgeu    lw\@
        addi    \r, 32
lw\@:
        .endm

; A dictionary entry in .data, then its code in .text. The entries must stay together in .data,
; so nothing else may use .data until the last defword (see dict_end).
        .macro  defword name, lab, flags=0
        .data
        .quad   0                       ; link: start-up fills it in
        .quad   \lab                    ; xt
        .byte   \flags + e\@ - s\@
s\@:    .ascii  \name
e\@:
        .text
\lab:
        .endm

        .macro  binop name, lab, insn   ; ( a b -- a insn b )
        defword \name, \lab
        dpop    r1
        ld64    r2, [r13 + 0]
        \insn   r2, r1
        st64    [r13 + 0], r2
        ret
        .endm

        .macro  compare name, lab, a, b, cond   ; ( x y -- flag ): true if the condition holds for a, b
        defword \name, \lab
        dpop    r1                      ; y
        ld64    r2, [r13 + 0]           ; x
        li      r3, -1
        cmp     \a, \b
        \cond   cm\@
        li      r3, 0
cm\@:   st64    [r13 + 0], r3
        ret
        .endm

        .macro  variable name, lab, var ; a word that pushes the address of a kernel variable
        defword \name, \lab
        li      r1, \var
        dpush   r1
        ret
        .endm

        .text
; ---------------------------------------------------------------- start-up
start:
        ramsize r1
        li      r2, v_rs0
        st64    [r2], r1
        mov     sp, r1                  ; return stack: the top of RAM
        mov     r13, r1
        li      r3, RSTACK_SIZE
        sub     r13, r3                 ; data stack: just below it
        li      r2, v_s0
        st64    [r2], r13
        li      r3, STACK_GUARD
        st64    [r13 + 0], r3
        li      r3, DSTACK_SIZE + FILEBUF_SIZE
        mov     r4, r13
        sub     r4, r3                  ; the file buffer lies below the data stack
        li      r2, v_filebase
        st64    [r2], r4
        li      r2, v_filetop
        st64    [r2], r4
        li      r2, v_dictlimit
        st64    [r2], r4
        li      r3, FILEBUF_SIZE
        add     r4, r3
        li      r2, v_filelimit
        st64    [r2], r4

        li      r1, dict_table          ; give every built-in word its link
        li      r2, 0
bl_loop:
        ld8     r3, [r1 + 16]
        cmpi    r3, 0
        beq     bl_done                 ; the table ends with a zero length
        st64    [r1 + 0], r2
        mov     r2, r1
        andi    r3, F_LEN
        addi    r1, 17
        add     r1, r3
        jmp     bl_loop
bl_done:
        li      r1, v_latest
        st64    [r1], r2
        li      r1, v_dp
        li      r2, DICT_START
        st64    [r1], r2
        li      r1, v_base
        li      r2, 10
        st64    [r1], r2

        li      r1, fault_handler
        st64    [r0 + VEC_ILLEGAL], r1
        st64    [r0 + VEC_MEMORY], r1
        st64    [r0 + VEC_DIVIDE], r1
        li      r1, tick_handler
        st64    [r0 + VEC_PIT], r1
        li      r1, TICK_MS
        pit     r1

        li      r2, msg_banner
        call    puts
        li      r1, v_src               ; the prelude is the first thing to interpret
        li      r2, prelude
        st64    [r1 + 0], r2
        li      r2, prelude_end
        li      r3, prelude
        sub     r2, r3
        st64    [r1 + 8], r2
        st64    [r1 + 16], r0
        call    interpret
        jmp     quit_loop

; quit: forget what was going on and read the next line. Never returns.
quit_reset:
        li      r1, v_state
        ld64    r2, [r1]
        cmpi    r2, 0
        beq     qr_clean
        st64    [r1], r0                ; in the middle of a definition: throw it away
        li      r1, v_defprev
        ld64    r2, [r1]
        li      r1, v_latest
        st64    [r1], r2
        li      r1, v_defstart
        ld64    r2, [r1]
        li      r1, v_dp
        st64    [r1], r2
qr_clean:
        li      r1, v_rs0
        ld64    sp, [r1]
        li      r1, v_s0
        ld64    r13, [r1]
        li      r1, STACK_GUARD
        st64    [r13 + 0], r1
        li      r1, v_leaves
        st64    [r1], r0
        li      r1, v_loops
        st64    [r1], r0
        li      r1, v_filebase
        ld64    r2, [r1]
        li      r1, v_filetop
        st64    [r1], r2
quit_loop:
        ei                              ; a fault or abort arrives here with interrupts off
        li      r1, tib
        li      r2, TIB_SIZE
        call    accept
        cmpi    r1, -1
        beq     bye
        li      r2, v_srclen
        st64    [r2], r1
        li      r2, v_src
        li      r3, tib
        st64    [r2], r3
        li      r2, v_toin
        st64    [r2], r0
        call    interpret
        li      r2, msg_ok
        li      r1, v_state
        ld64    r1, [r1]
        cmpi    r1, 0
        beq     ql_print
        li      r2, msg_compiled
ql_print:
        call    puts
        jmp     quit_loop
bye:
        halt

; abort: r2 = message. Print it, then go back to the prompt with clean stacks. Never returns.
abort:
        call    puts
        call    newline
        jmp     quit_reset

; abort_word: the word at v_wordaddr is unknown.
abort_word:
        li      r1, v_wordaddr
        ld64    r1, [r1 + 0]
        li      r2, v_wordlen
        ld64    r2, [r2]
        call    type_str
        fail    msg_unknown

; The handler for illegal instructions, memory faults and division by zero. On entry [sp] is the
; saved flags and [sp+8] the pc of the instruction that faulted.
fault_handler:
        ld64    r10, [sp + 8]
        ld64    r11, [r0 + FAULT_VEC]
        ld64    r12, [r0 + FAULT_ARG]
        li      r2, msg_fault
        call    puts
        shli    r11, 3
        li      r1, fault_names
        add     r1, r11
        ld64    r2, [r1]
        call    puts
        li      r2, msg_at
        call    puts
        print_hex r10
        li      r2, msg_arg
        call    puts
        print_hex r12
        call    newline
        jmp     quit_reset

tick_handler:
        iret

; ---------------------------------------------------------------- input

; getc: wait for a key. Returns it in r1, or -1 once the input has closed. Clobbers r1. It sleeps
; in wfi between PIT ticks, so an idle Forth uses almost no CPU.
getc:
        ld8     r1, [r0 + KBD_STATUS]
        andi    r1, KBD_READY
        bne     getc_key
        ld8     r1, [r0 + KBD_STATUS]
        andi    r1, KBD_EOF
        bne     getc_eof
        ei
        wfi
        jmp     getc
getc_key:
        ld8     r1, [r0 + KBD_DATA]
        ret
getc_eof:
        li      r1, -1
        ret

; accept: r1 = buffer, r2 = most characters. Read a line, echoing it (a terminal in cbreak mode does
; not), with backspace. Returns the length in r1, or -1 if the input ended before anything was typed.
; Clobbers r1-r6.
accept:
        enter
        mov     r4, r1
        mov     r6, r2
        mov     r5, r4                  ; r5 = where the next character goes
ac_loop:
        call    getc
        cmpi    r1, -1
        beq     ac_eof
        cmpi    r1, 10
        beq     ac_done
        cmpi    r1, 13
        beq     ac_done
        cmpi    r1, 127
        beq     ac_back
        cmpi    r1, 8
        beq     ac_back
        cmpi    r1, 32
        blt     ac_loop                 ; ignore other control characters (a tab is not worth it)
        mov     r2, r5
        sub     r2, r4
        cmp     r2, r6
        bge     ac_loop                 ; the line is full
        st8     [r5], r1
        addi    r5, 1
        st8     [r0 + CON_OUT], r1
        jmp     ac_loop
ac_back:
        cmp     r5, r4
        beq     ac_loop
        addi    r5, -1
        li      r1, 8
        st8     [r0 + CON_OUT], r1      ; back, space, back
        li      r1, 32
        st8     [r0 + CON_OUT], r1
        li      r1, 8
        st8     [r0 + CON_OUT], r1
        jmp     ac_loop
ac_eof:
        cmp     r5, r4
        bne     ac_done                 ; a last line with no newline still counts
        li      r1, -1
        leave
ac_done:
        li      r1, 10
        st8     [r0 + CON_OUT], r1
        mov     r1, r5
        sub     r1, r4
        leave

; parse_name: skip white space, then take the next word of the source. Returns r1 = its address and
; r2 = its length (0 if the source has no more). Advances >IN to just after the word. Clobbers r1-r6.
parse_name:
        li      r6, v_src
        ld64    r5, [r6 + 0]            ; r5 = start of the source
        ld64    r4, [r6 + 8]
        add     r4, r5                  ; r4 = end of the source
        ld64    r1, [r6 + 16]
        add     r1, r5                  ; r1 = where we are
pn_skip:
        cmp     r1, r4
        bgeu    pn_none
        ld8     r3, [r1]
        cmpi    r3, 33
        bgeu    pn_start                ; anything above a space starts a word
        addi    r1, 1
        jmp     pn_skip
pn_start:
        mov     r2, r1                  ; r2 = start of the word
pn_scan:
        addi    r1, 1
        cmp     r1, r4
        bgeu    pn_end
        ld8     r3, [r1]
        cmpi    r3, 33
        bgeu    pn_scan
pn_end:
        mov     r3, r1
        sub     r3, r2                  ; r3 = its length
        sub     r1, r5
        st64    [r6 + 16], r1           ; >IN is just after the word
        mov     r1, r2
        mov     r2, r3
        ret
pn_none:
        sub     r4, r5
        st64    [r6 + 16], r4
        li      r2, 0
        ret

; parse_until: r1 = a delimiter character. Take the text after the one space that follows the word
; just parsed, up to the delimiter (or the end of the source). Returns r1 = address, r2 = length.
; Clobbers r1-r6.
parse_until:
        li      r6, v_src
        ld64    r5, [r6 + 0]
        ld64    r4, [r6 + 8]
        add     r4, r5                  ; r4 = end
        ld64    r3, [r6 + 16]
        add     r3, r5
        cmp     r3, r4
        bgeu    pu_scan                 ; nothing left
        addi    r3, 1                   ; the space after the word
pu_scan:
        mov     r2, r3                  ; r2 = start of the text
pu_loop:
        cmp     r3, r4
        bgeu    pu_end
        ld8     r5, [r3]
        cmp     r5, r1
        beq     pu_end
        addi    r3, 1
        jmp     pu_loop
pu_end:
        mov     r1, r3
        sub     r1, r2                  ; r1 = the length
        cmp     r3, r4
        bgeu    pu_store
        addi    r3, 1                   ; step over the delimiter
pu_store:
        ld64    r5, [r6 + 0]
        sub     r3, r5
        st64    [r6 + 16], r3
        mov     r3, r1
        mov     r1, r2
        mov     r2, r3
        ret

; find: r1 = name, r2 = length. Returns r1 = the dictionary entry, or 0. Case does not matter, and
; a word that is still being defined is skipped. Clobbers r1-r8.
find:
        li      r3, v_latest
        ld64    r3, [r3]
fd_next:
        cmpi    r3, 0
        beq     fd_none
        ld8     r4, [r3 + 16]
        mov     r5, r4
        andi    r5, F_LEN
        cmp     r5, r2
        bne     fd_skip
        andi    r4, F_HID
        bne     fd_skip
        mov     r6, r3
        addi    r6, 17                  ; r6 = the entry's name
        mov     r7, r1
        mov     r8, r2
fd_cmp:
        cmpi    r8, 0
        beq     fd_found
        ld8     r4, [r6]
        ld8     r5, [r7]
        lower   r4, r9
        lower   r5, r9
        cmp     r4, r5
        bne     fd_skip
        addi    r6, 1
        addi    r7, 1
        addi    r8, -1
        jmp     fd_cmp
fd_skip:
        ld64    r3, [r3]
        jmp     fd_next
fd_found:
        mov     r1, r3
        ret
fd_none:
        li      r1, 0
        ret

; find_word: take the next word and look it up; abort if there is none or it is unknown.
; Returns the entry in r1.
find_word:
        enter
        call    parse_name
        cmpi    r2, 0
        beq     fw_noname
        li      r3, v_wordaddr
        st64    [r3 + 0], r1
        st64    [r3 + 8], r2
        call    find
        cmpi    r1, 0
        beq     abort_word
        leave
fw_noname:
        fail    msg_noname

; number: r1 = text, r2 = length. Returns the value in r1 and r2 = 0, or r2 = 1 if it is not a
; number. A number is an optional '-', an optional $ (hex), # (decimal) or % (binary) prefix and
; digits in BASE, or a character in quotes ('a'). Clobbers r1-r8.
number:
        li      r3, v_base
        ld64    r3, [r3]                ; r3 = base
        mov     r6, r1                  ; r6 = next character
        mov     r7, r1
        add     r7, r2                  ; r7 = end
        cmpi    r2, 3
        bne     nm_plain
        ld8     r4, [r6]
        cmpi    r4, 39                  ; '
        bne     nm_plain
        ld8     r4, [r6 + 2]
        cmpi    r4, 39
        bne     nm_plain
        ld8     r1, [r6 + 1]
        li      r2, 0
        ret
nm_plain:
        li      r8, 0                   ; r8 = 1 for a negative number
        ld8     r4, [r6]
        cmpi    r4, '-'
        bne     nm_prefix
        li      r8, 1
        addi    r6, 1
        ld8     r4, [r6]
nm_prefix:
        cmpi    r4, '$'
        bne     nm_dec
        li      r3, 16
        jmp     nm_skip
nm_dec:
        cmpi    r4, '#'
        bne     nm_bin
        li      r3, 10
        jmp     nm_skip
nm_bin:
        cmpi    r4, '%'
        bne     nm_digits
        li      r3, 2
nm_skip:
        addi    r6, 1
nm_digits:
        cmp     r6, r7
        bgeu    nm_bad                  ; no digits
        li      r1, 0
nm_loop:
        cmp     r6, r7
        bgeu    nm_ok
        ld8     r4, [r6]
        mov     r5, r4
        addi    r5, -48
        cmpi    r5, 10
        bltu    nm_digit
        mov     r5, r4
        ori     r5, 32                  ; fold to lower case
        addi    r5, -97
        cmpi    r5, 26
        bgeu    nm_bad
        addi    r5, 10
nm_digit:
        cmp     r5, r3
        bgeu    nm_bad                  ; a digit too big for the base
        mul     r1, r3
        add     r1, r5
        addi    r6, 1
        jmp     nm_loop
nm_ok:
        cmpi    r8, 0
        beq     nm_pos
        not     r1
        addi    r1, 1
nm_pos:
        li      r2, 0
        ret
nm_bad:
        li      r1, 0
        li      r2, 1
        ret

; ---------------------------------------------------------------- output

; type_str: r1 = address, r2 = length. Print the characters. Clobbers r1-r3.
type_str:
        cmpi    r2, 0
        beq     ts_done
        ld8     r3, [r1]
        st8     [r0 + CON_OUT], r3
        addi    r1, 1
        addi    r2, -1
        jmp     type_str
ts_done:
        ret

; format_u: r1 = an unsigned number, r2 = the base. Write its digits at the end of pad. Returns r5 =
; the first digit (the digits end at pad_end). Clobbers r1-r5.
format_u:
        cmpi    r2, 2
        bgeu    pu_base_ok
        li      r2, 10                  ; a nonsense base would never end
pu_base_ok:
        li      r5, pad_end
pu_digit:
        mov     r3, r1
        remu    r3, r2
        divu    r1, r2
        cmpi    r3, 10
        blt     pu_numeral
        addi    r3, 39                  ; 'a' - '0' - 10
pu_numeral:
        addi    r3, 48
        addi    r5, -1
        st8     [r5], r3
        cmpi    r1, 0
        bne     pu_digit
        ret

; print_pad: r5 = the first digit format_u left. Print the digits. Clobbers r3, r5, r6.
print_pad:
        li      r6, pad_end
pu_out:
        cmp     r5, r6
        bgeu    pu_finished
        ld8     r3, [r5]
        st8     [r0 + CON_OUT], r3
        addi    r5, 1
        jmp     pu_out
pu_finished:
        ret

; print_u: r1 = an unsigned number, r2 = the base. Print the digits. Clobbers r1-r6.
print_u:
        enter
        call    format_u
        call    print_pad
        leave

; ---------------------------------------------------------------- the compiler's helpers
; Code is appended at v_dp. These clobber r1-r5 unless they say otherwise.

; emit_byte: r1 = a byte.
emit_byte:
        li      r2, v_dp
        ld64    r3, [r2]
        st8     [r3], r1
        addi    r3, 1
        st64    [r2], r3
        ret

; emit_tpl: r2 = the start of a code template, r3 = its end. Append a copy.
emit_tpl:
        li      r4, v_dp
        ld64    r5, [r4]
et_loop:
        cmp     r2, r3
        bgeu    et_done
        ld8     r1, [r2]
        st8     [r5], r1
        addi    r2, 1
        addi    r5, 1
        jmp     et_loop
et_done:
        st64    [r4], r5
        ret

; compile_call: r1 = an address. Append a call to it (call rel32: 5 bytes).
compile_call:
        li      r2, v_dp
        ld64    r3, [r2]
        li      r4, OP_CALL
        st8     [r3 + 0], r4
        sub     r1, r3
        addi    r1, -5                  ; relative to the end of the instruction
        st32    [r3 + 1], r1
        addi    r3, 5
        st64    [r2], r3
        ret

; compile_lit: r1 = a value. Append code that pushes it: li r1, value, then the push template.
compile_lit:
        li      r2, v_dp
        ld64    r3, [r2]
        mov     r4, r1
        shli    r4, 32
        sari    r4, 32
        cmp     r4, r1
        bne     cl_big
        li      r5, OP_LI32
        st8     [r3 + 0], r5
        li      r5, 0x10                ; the register byte: rd = r1
        st8     [r3 + 1], r5
        st32    [r3 + 2], r1
        addi    r3, 6
        jmp     cl_tail
cl_big:
        li      r5, OP_LI64
        st8     [r3 + 0], r5
        li      r5, 0x10
        st8     [r3 + 1], r5
        st64    [r3 + 2], r1
        addi    r3, 10
cl_tail:
        st64    [r2], r3
        li      r2, tpl_push
        li      r3, tpl_push_end
        jmp     emit_tpl

; emit_branch: r1 = a branch opcode byte, r2 = its target, or 0 to leave the offset blank. Appends
; the instruction (opcode and a 32-bit offset). Returns the address of the offset in r1.
emit_branch:
        li      r3, v_dp
        ld64    r4, [r3]
        st8     [r4], r1
        addi    r4, 1                   ; r4 = the offset field
        cmpi    r2, 0
        beq     eb_blank
        sub     r2, r4
        addi    r2, -4                  ; relative to the end of the instruction
        st32    [r4 + 0], r2
        jmp     eb_done
eb_blank:
        st32    [r4 + 0], r0
eb_done:
        mov     r1, r4
        addi    r4, 4
        st64    [r3], r4
        ret

; resolve: r1 = the offset field of an earlier branch. Make it branch to here. Uses r1-r3 only.
resolve:
        li      r2, v_dp
        ld64    r3, [r2]
        sub     r3, r1
        addi    r3, -4
        st32    [r1 + 0], r3
        ret

; The control-flow words keep their items on the data stack: an address to branch back to (BEGIN, the
; start of a DO body) or a forward branch waiting to be patched (IF, ELSE, WHILE), which carries
; ORIG_TAG so that THEN cannot be fooled into patching code that is already finished.
; ctl_orig: r1 = a control item that must be a forward branch; returns its address.
ctl_orig:
        li      r3, ORIG_TAG
        and     r3, r1
        beq     cc_bad
        xor     r1, r3
        ret
; ctl_dest: r1 = a control item that must be an address to branch back to.
ctl_dest:
        li      r3, ORIG_TAG
        and     r3, r1
        bne     cc_bad
        ret
; loops_enter / loops_leave / loops_check keep count of the DO loops being compiled, so that LEAVE
; outside one is an error rather than a jump nobody patches.
loops_enter:
        li      r2, v_loops
        ld64    r1, [r2]
        addi    r1, 1
        st64    [r2], r1
        ret
loops_leave:
        li      r2, v_loops
        ld64    r1, [r2]
        cmpi    r1, 0
        beq     cc_bad
        addi    r1, -1
        st64    [r2], r1
        ret
loops_check:
        li      r2, v_loops
        ld64    r1, [r2]
        cmpi    r1, 0
        beq     lc_bad
        ret
lc_bad:
        fail    msg_leave

; chain_leave: r1 = the offset field of a jump out of the loop being compiled. Add it to the list
; of jumps that LOOP will resolve (each field holds the one before it).
chain_leave:
        li      r2, v_leaves
        ld64    r3, [r2]
        st32    [r1 + 0], r3
        st64    [r2], r1
        ret

; resolve_leaves: make every jump on that list branch to here. Uses r1-r5.
resolve_leaves:
        enter
        li      r2, v_leaves
        ld64    r1, [r2]
rv_loop:
        cmpi    r1, 0
        beq     rv_done
        ld32    r5, [r1 + 0]            ; the next one
        call    resolve                 ; (leaves r5 alone)
        mov     r1, r5
        jmp     rv_loop
rv_done:
        leave

; need_compile: abort unless a definition is being compiled.
need_compile:
        li      r1, v_state
        ld64    r1, [r1]
        cmpi    r1, 0
        beq     nc_no
        ret
nc_no:
        fail    msg_compile_only

; chk_ctl: r1 = how many items the data stack must hold; abort if it holds fewer. (The control-flow
; words keep their addresses on the data stack, and an unbalanced IF would patch a random cell.)
chk_ctl:
        shli    r1, 3
        add     r1, r13
        li      r2, v_s0
        ld64    r2, [r2]
        cmp     r2, r1
        bltu    cc_bad
        ret
cc_bad:
        fail    msg_mismatch

; make_header: r1 = a name, r2 = its length. Start an entry at v_dp, hidden, and make it the
; latest. v_dp ends up at the xt. Returns the entry in r1.
make_header:
        li      r5, v_dp
        ld64    r4, [r5]                ; r4 = the entry
        li      r6, v_latest
        ld64    r7, [r6]
        st64    [r4 + 0], r7            ; link
        mov     r7, r4
        addi    r7, 17
        add     r7, r2                  ; r7 = xt
        st64    [r4 + 8], r7
        mov     r8, r2
        ori     r8, F_HID
        st8     [r4 + 16], r8
        mov     r8, r4
        addi    r8, 17
        mov     r9, r2
mh_copy:
        cmpi    r9, 0
        beq     mh_done
        ld8     r3, [r1]
        st8     [r8], r3
        addi    r1, 1
        addi    r8, 1
        addi    r9, -1
        jmp     mh_copy
mh_done:
        st64    [r6], r4
        st64    [r5], r7
        mov     r1, r4
        ret

; name_for_define: take the next word as the name of a new definition; abort if there is none or it
; is too long. Returns r1 = address, r2 = length.
name_for_define:
        enter
        call    parse_name
        cmpi    r2, 0
        beq     nd_none
        cmpi    r2, NAME_MAX + 1
        bgeu    nd_long
        leave
nd_none:
        fail    msg_noname
nd_long:
        fail    msg_toolong

; interpret: interpret the source (v_src, v_srclen, v_toin) until it runs out.
interpret:
        enter
in_loop:
        call    parse_name
        cmpi    r2, 0
        beq     in_done
        li      r3, v_wordaddr
        st64    [r3 + 0], r1
        st64    [r3 + 8], r2
        call    find
        cmpi    r1, 0
        beq     in_number
        ld64    r2, [r1 + 8]            ; the xt
        ld8     r3, [r1 + 16]
        li      r4, v_state
        ld64    r4, [r4]
        cmpi    r4, 0
        beq     in_exec                 ; interpreting: run it
        andi    r3, F_IMM
        beq     in_compile              ; compiling a word that is not immediate: compile a call
in_exec:
        callr   r2
        li      r1, v_s0
        ld64    r1, [r1]
        cmp     r1, r13
        bltu    in_underflow            ; the stack has gone below its bottom
        ld64    r2, [r1 + 0]
        li      r3, STACK_GUARD
        cmp     r2, r3
        bne     in_underflow            ; or a word read below it and wrote its answer there
        jmp     in_loop
in_compile:
        mov     r1, r2
        call    compile_call
        jmp     in_loop
in_number:
        li      r3, v_wordaddr
        ld64    r1, [r3 + 0]
        ld64    r2, [r3 + 8]
        call    number
        cmpi    r2, 0
        bne     abort_word
        li      r4, v_state
        ld64    r4, [r4]
        cmpi    r4, 0
        beq     in_push
        call    compile_lit
        jmp     in_loop
in_push:
        dpush   r1
        jmp     in_loop
in_underflow:
        fail    msg_underflow
in_done:
        leave

; ---------------------------------------------------------------- the words
; Stack comments are the usual ( before -- after ). Primitives take and leave their values on the
; data stack at r13 and return with ret.

        .data
dict_table:                             ; the built-in entries follow, one per defword
        .text

; ---- stack
        defword "DUP", w_dup
        ld64    r1, [r13 + 0]
        dpush   r1
        ret
        defword "DROP", w_drop
        addi    r13, 8
        ret
        defword "SWAP", w_swap
        ld64    r1, [r13 + 0]
        ld64    r2, [r13 + 8]
        st64    [r13 + 0], r2
        st64    [r13 + 8], r1
        ret
        defword "OVER", w_over
        ld64    r1, [r13 + 8]
        dpush   r1
        ret
        defword "ROT", w_rot            ; ( a b c -- b c a )
        ld64    r1, [r13 + 0]
        ld64    r2, [r13 + 8]
        ld64    r3, [r13 + 16]
        st64    [r13 + 16], r2
        st64    [r13 + 8], r1
        st64    [r13 + 0], r3
        ret
        defword "-ROT", w_mrot          ; ( a b c -- c a b )
        ld64    r1, [r13 + 0]
        ld64    r2, [r13 + 8]
        ld64    r3, [r13 + 16]
        st64    [r13 + 16], r1
        st64    [r13 + 8], r3
        st64    [r13 + 0], r2
        ret
        defword "?DUP", w_qdup
        ld64    r1, [r13 + 0]
        cmpi    r1, 0
        beq     qdup_done
        dpush   r1
qdup_done:
        ret
        defword "DEPTH", w_depth
        li      r1, v_s0
        ld64    r1, [r1]
        sub     r1, r13
        sari    r1, 3
        dpush   r1
        ret
        defword "PICK", w_pick          ; ( xn ... x0 n -- xn ... x0 xn )
        ld64    r1, [r13 + 0]
        shli    r1, 3
        add     r1, r13
        ld64    r1, [r1 + 8]
        st64    [r13 + 0], r1
        ret

; ---- the return stack. The return address of these calls is in lr, not on the stack, so the
; return stack's top really is the last thing pushed.
        defword ">R", w_tor
        dpop    r1
        push    r1
        ret
        defword "R>", w_rfrom
        pop     r1
        dpush   r1
        ret
        defword "R@", w_rfetch
        ld64    r1, [sp + 0]
        dpush   r1
        ret
        defword "I", w_i                ; the loop index; see p_do for how it is kept
        ld64    r1, [sp + 0]
        ld64    r2, [sp + 8]
        add     r1, r2
        li      r3, 1
        shli    r3, 63
        add     r1, r3
        dpush   r1
        ret
        defword "J", w_j                ; the index of the loop around this one
        ld64    r1, [sp + 16]
        ld64    r2, [sp + 24]
        add     r1, r2
        li      r3, 1
        shli    r3, 63
        add     r1, r3
        dpush   r1
        ret
        defword "UNLOOP", w_unloop
        addi    sp, 16
        ret

; ---- arithmetic and logic
        binop   "+", w_plus, add
        binop   "-", w_minus, sub
        binop   "*", w_star, mul
        binop   "AND", w_and, and
        binop   "OR", w_or, or
        binop   "XOR", w_xor, xor
        binop   "LSHIFT", w_lshift, shl
        binop   "RSHIFT", w_rshift, shr
        binop   "/", w_slash, divs
        binop   "MOD", w_mod, rems
        defword "/MOD", w_slashmod      ; ( n d -- rem quot ), rounding toward zero
        ld64    r1, [r13 + 0]           ; the divisor
        ld64    r2, [r13 + 8]
        mov     r3, r2
        rems    r3, r1
        divs    r2, r1
        st64    [r13 + 8], r3
        st64    [r13 + 0], r2
        ret
        defword "NEGATE", w_negate
        ld64    r1, [r13 + 0]
        not     r1
        addi    r1, 1
        st64    [r13 + 0], r1
        ret
        defword "INVERT", w_invert
        ld64    r1, [r13 + 0]
        not     r1
        st64    [r13 + 0], r1
        ret
        defword "1+", w_oneplus
        ld64    r1, [r13 + 0]
        addi    r1, 1
        st64    [r13 + 0], r1
        ret
        defword "1-", w_oneminus
        ld64    r1, [r13 + 0]
        addi    r1, -1
        st64    [r13 + 0], r1
        ret
        defword "2*", w_twostar
        ld64    r1, [r13 + 0]
        shli    r1, 1
        st64    [r13 + 0], r1
        ret
        defword "2/", w_twoslash
        ld64    r1, [r13 + 0]
        sari    r1, 1
        st64    [r13 + 0], r1
        ret
        defword "CELLS", w_cells
        ld64    r1, [r13 + 0]
        shli    r1, 3
        st64    [r13 + 0], r1
        ret
        defword "CELL+", w_cellplus
        ld64    r1, [r13 + 0]
        addi    r1, 8
        st64    [r13 + 0], r1
        ret

; ---- comparison: a flag is -1 (true) or 0
        compare "=", w_equal, r2, r1, beq
        compare "<>", w_notequal, r2, r1, bne
        compare "<", w_less, r2, r1, blt
        compare ">", w_greater, r1, r2, blt
        compare "<=", w_lesseq, r1, r2, bge
        compare ">=", w_greatereq, r2, r1, bge
        compare "U<", w_uless, r2, r1, bltu
        compare "U>", w_ugreater, r1, r2, bltu
        defword "0=", w_zeroequal
        ld64    r1, [r13 + 0]
        li      r2, -1
        cmpi    r1, 0
        beq     zeq_done
        li      r2, 0
zeq_done:
        st64    [r13 + 0], r2
        ret
        defword "0<", w_zeroless
        ld64    r1, [r13 + 0]
        li      r2, -1
        cmpi    r1, 0
        blt     zlt_done
        li      r2, 0
zlt_done:
        st64    [r13 + 0], r2
        ret

; ---- memory
        defword "@", w_fetch
        ld64    r1, [r13 + 0]
        ld64    r1, [r1]
        st64    [r13 + 0], r1
        ret
        defword "!", w_store            ; ( x addr -- )
        dpop    r1
        dpop    r2
        st64    [r1], r2
        ret
        defword "C@", w_cfetch
        ld64    r1, [r13 + 0]
        ld8     r1, [r1]
        st64    [r13 + 0], r1
        ret
        defword "C!", w_cstore
        dpop    r1
        dpop    r2
        st8     [r1], r2
        ret
        defword "+!", w_plusstore       ; ( n addr -- )
        dpop    r1
        dpop    r2
        ld64    r3, [r1]
        add     r3, r2
        st64    [r1], r3
        ret
        defword "MOVE", w_move          ; ( from to n -- ) copies correctly even when they overlap
        dpop    r3
        dpop    r2
        dpop    r1
        cmp     r2, r1
        bltu    mv_forward
        add     r1, r3                  ; the destination is higher: copy from the end
        add     r2, r3
mv_back:
        cmpi    r3, 0
        beq     mv_done
        addi    r1, -1
        addi    r2, -1
        ld8     r4, [r1]
        st8     [r2], r4
        addi    r3, -1
        jmp     mv_back
mv_forward:
        cmpi    r3, 0
        beq     mv_done
        ld8     r4, [r1]
        st8     [r2], r4
        addi    r1, 1
        addi    r2, 1
        addi    r3, -1
        jmp     mv_forward
mv_done:
        ret
        defword "FILL", w_fill          ; ( addr n char -- )
        dpop    r3
        dpop    r2
        dpop    r1
fl_loop:
        cmpi    r2, 0
        beq     fl_done
        st8     [r1], r3
        addi    r1, 1
        addi    r2, -1
        jmp     fl_loop
fl_done:
        ret
        defword "COUNT", w_count        ; ( addr -- addr+1 len ) for a counted string
        ld64    r1, [r13 + 0]
        ld8     r2, [r1]
        addi    r1, 1
        st64    [r13 + 0], r1
        dpush   r2
        ret

; ---- the dictionary and the compiler's state
        defword "HERE", w_here
        li      r1, v_dp
        ld64    r1, [r1]
        dpush   r1
        ret
        defword "ALLOT", w_allot
        dpop    r1
        li      r2, v_dp
        ld64    r3, [r2]
        add     r3, r1
        st64    [r2], r3
        ret
        defword ",", w_comma
        dpop    r1
        li      r2, v_dp
        ld64    r3, [r2]
        st64    [r3 + 0], r1
        addi    r3, 8
        st64    [r2], r3
        ret
        defword "C,", w_ccomma
        dpop    r1
        jmp     emit_byte
        defword "COMPILE,", w_compilecomma ; ( xt -- ) append a call to it
        dpop    r1
        jmp     compile_call
        variable "STATE", w_state, v_state
        variable "BASE", w_base, v_base
        variable "LATEST", w_latest, v_latest
        variable ">IN", w_toin, v_toin
        variable "PAD", w_pad, pad
        defword "[", w_lbracket, F_IMM
        li      r1, v_state
        st64    [r1], r0
        ret
        defword "]", w_rbracket
        li      r1, v_state
        li      r2, 1
        st64    [r1], r2
        ret
        defword "IMMEDIATE", w_immediate
        li      r1, v_latest
        ld64    r1, [r1]
        ld8     r2, [r1 + 16]
        ori     r2, F_IMM
        st8     [r1 + 16], r2
        ret
        defword "EXECUTE", w_execute
        dpop    r1
        jr      r1                      ; the word returns to our caller
        defword "'", w_tick             ; ( "name" -- xt )
        enter
        call    find_word
        ld64    r1, [r1 + 8]
        dpush   r1
        leave
        defword "[']", w_bracket_tick, F_IMM
        enter
        call    need_compile
        call    find_word
        ld64    r1, [r1 + 8]
        call    compile_lit
        leave
        defword "LITERAL", w_literal, F_IMM
        enter
        call    need_compile
        dpop    r1
        call    compile_lit
        leave
        defword "POSTPONE", w_postpone, F_IMM
        enter
        call    need_compile
        call    find_word
        ld8     r2, [r1 + 16]
        ld64    r1, [r1 + 8]
        andi    r2, F_IMM
        bne     pp_call                 ; an immediate word is called when the definition runs...
        call    compile_lit             ; ...any other is compiled by it (with COMPILE,)
        li      r1, w_compilecomma
pp_call:
        call    compile_call
        leave
        defword "RECURSE", w_recurse, F_IMM
        enter
        call    need_compile
        li      r1, v_latest
        ld64    r1, [r1]
        ld64    r1, [r1 + 8]
        call    compile_call
        leave
        defword "EXIT", w_exit, F_IMM
        enter
        call    need_compile
        emit    tpl_epilogue
        leave

; ---- defining words
        defword ":", w_colon
        enter
        li      r1, v_state
        ld64    r1, [r1]
        cmpi    r1, 0
        bne     colon_nested
        call    name_for_define
        li      r5, v_latest
        ld64    r5, [r5]
        li      r6, v_defprev
        st64    [r6], r5                ; where to go back to if the definition fails
        call    make_header
        li      r2, v_defstart
        st64    [r2], r1
        li      r2, v_defdepth
        st64    [r2], r13               ; the stack must be as deep at ; as it is now
        li      r2, v_state
        li      r3, 1
        st64    [r2], r3
        emit    tpl_prologue
        leave
colon_nested:
        fail    msg_nested
        defword ";", w_semicolon, F_IMM
        enter
        call    need_compile
        li      r1, v_defdepth
        ld64    r1, [r1]
        cmp     r1, r13
        bne     semi_bad
        emit    tpl_epilogue
        li      r1, v_latest
        ld64    r1, [r1]
        ld8     r2, [r1 + 16]
        andi    r2, 0xbf                ; no longer hidden
        st8     [r1 + 16], r2
        li      r1, v_state
        st64    [r1], r0
        leave
semi_bad:
        fail    msg_unbalanced
; CREATE makes a word that pushes the address of the data after it. Its code is
;     li r1, body ; (push r1) ; ret ; 6 nops
; and DOES> later overwrites the ret and the nops with `push lr` and a jump to the code that
; follows DOES>, which ends with the epilogue that pops it again.
        defword "CREATE", w_create
        enter
        call    name_for_define
        call    make_header
        mov     r10, r1
        ld8     r2, [r10 + 16]
        andi    r2, 0xbf
        st8     [r10 + 16], r2          ; visible at once
        li      r2, v_dp
        ld64    r3, [r2]                ; the xt
        li      r4, tpl_push_end
        li      r5, tpl_push
        sub     r4, r5                  ; the push template's length
        mov     r6, r3
        addi    r6, 17
        add     r6, r4                  ; the body: after 10 + template + 7 bytes
        li      r5, OP_LI64
        st8     [r3 + 0], r5
        li      r5, 0x10
        st8     [r3 + 1], r5
        st64    [r3 + 2], r6
        addi    r3, 10
        st64    [r2], r3
        emit    tpl_push
        li      r1, OP_RET
        call    emit_byte
        li      r10, 6
cr_nops:
        li      r1, 0
        call    emit_byte
        addi    r10, -1
        bne     cr_nops
        leave
        defword ">BODY", w_tobody       ; ( xt -- addr ) of a CREATEd word
        ld64    r1, [r13 + 0]
        li      r4, tpl_push_end
        li      r5, tpl_push
        sub     r4, r5
        addi    r1, 17
        add     r1, r4
        st64    [r13 + 0], r1
        ret
        defword "DOES>", w_does, F_IMM
        enter
        call    need_compile
        li      r1, p_does
        call    compile_call
        leave
; p_does runs inside a defining word, at the DOES> : lr is the code after the call, which becomes the
; behaviour of the word just CREATEd (the stub's tail becomes `push lr ; jmp that code`). Then it
; does what the defining word's epilogue does, so the defining word returns to its caller.
p_does:
        li      r1, v_latest
        ld64    r1, [r1]
        ld64    r1, [r1 + 8]            ; the xt of the new word
        li      r4, tpl_push_end
        li      r5, tpl_push
        sub     r4, r5
        add     r1, r4
        addi    r1, 10                  ; where the stub's ret is
        li      r2, 0x20                ; push lr: byte 0 is push (8) << 2, byte 1 is lr << 4
        st8     [r1 + 0], r2
        li      r2, 0xf0
        st8     [r1 + 1], r2
        li      r2, OP_JMP
        st8     [r1 + 2], r2
        mov     r3, lr
        sub     r3, r1
        addi    r3, -7
        st32    [r1 + 3], r3
        pop     lr
        ret

; ---- control flow. Each word compiles code, keeping the addresses it will need to patch later on the
; data stack. All of them compile native instructions: IF is "pop, compare with 0, beq ?" and so on.
        defword "IF", w_if, F_IMM
        enter
        call    need_compile
        emit    tpl_cond
        li      r1, OP_BEQ
        li      r2, 0
        call    emit_branch
        li      r2, ORIG_TAG
        or      r1, r2
        dpush   r1
        leave
        defword "THEN", w_then, F_IMM
        enter
        call    need_compile
        li      r1, 1
        call    chk_ctl
        dpop    r1
        call    ctl_orig
        call    resolve
        leave
        defword "ELSE", w_else, F_IMM
        enter
        call    need_compile
        li      r1, 1
        call    chk_ctl
        dpop    r1                      ; the IF's branch
        call    ctl_orig
        mov     r10, r1
        li      r1, OP_JMP
        li      r2, 0
        call    emit_branch
        li      r2, ORIG_TAG
        mov     r11, r1
        or      r11, r2
        mov     r1, r10
        call    resolve
        dpush   r11
        leave
        defword "BEGIN", w_begin, F_IMM
        enter
        call    need_compile
        li      r1, v_dp
        ld64    r1, [r1]
        dpush   r1
        leave
        defword "UNTIL", w_until, F_IMM
        enter
        call    need_compile
        li      r1, 1
        call    chk_ctl
        emit    tpl_cond
        dpop    r2
        mov     r1, r2
        call    ctl_dest
        li      r1, OP_BEQ
        call    emit_branch
        leave
        defword "AGAIN", w_again, F_IMM
        enter
        call    need_compile
        li      r1, 1
        call    chk_ctl
        dpop    r2
        mov     r1, r2
        call    ctl_dest
        li      r1, OP_JMP
        call    emit_branch
        leave
        defword "WHILE", w_while, F_IMM ; BEGIN ... WHILE ... REPEAT: ( dest -- orig dest )
        enter
        call    need_compile
        li      r1, 1
        call    chk_ctl
        call    w_if
        ld64    r1, [r13 + 0]
        ld64    r2, [r13 + 8]
        st64    [r13 + 0], r2
        st64    [r13 + 8], r1
        leave
        defword "REPEAT", w_repeat, F_IMM
        enter
        call    w_again
        call    w_then
        leave

; DO ... LOOP keeps two cells on the return stack: the limit, then the index biased so that the
; loop ends exactly when adding the step overflows (see p_loop): index - limit + 0x8000000000000000.
; I adds the limit back. (do) is called, so it takes its return address off the stack and puts it back.
p_do:                                   ; ( limit index -- ) runtime of DO
        dpop    r1
        dpop    r2
        sub     r1, r2
        li      r4, 1
        shli    r4, 63
        add     r1, r4
        push    r2
        push    r1
        ret
p_qdo:                                  ; ( limit index -- ) runtime of ?DO; a jump follows the call
        dpop    r1
        dpop    r2
        cmp     r1, r2
        bne     qdo_enter
        ret                             ; equal: return to the jump that skips the loop
qdo_enter:
        sub     r1, r2
        li      r4, 1
        shli    r4, 63
        add     r1, r4
        push    r2
        push    r1
        addi    lr, 5                   ; step over the jump
        ret
; p_loop and p_ploop leave Z set when the loop is over, so that a bne after the call goes round again.
p_loop:
        ld64    r1, [sp + 0]
        addi    r1, 1
        st64    [sp + 0], r1
        li      r3, 1
        shli    r3, 63
        cmp     r1, r3                  ; wrapped round to the bias: the index reached the limit
        ret
p_ploop:                                ; ( n -- ): finished if adding n to the biased index overflowed
        dpop    r4
        ld64    r1, [sp + 0]
        mov     r2, r1
        add     r2, r4
        st64    [sp + 0], r2
        xor     r1, r2
        xor     r4, r2
        and     r1, r4                  ; negative exactly when the sign changed unexpectedly
        li      r7, 1
        cmpi    r1, 0
        bge     pl_go
        li      r7, 0
pl_go:
        cmpi    r7, 0
        ret
        defword "DO", w_do, F_IMM
        enter
        call    need_compile
        call    loops_enter
        li      r1, p_do
        call    compile_call
        li      r2, v_leaves
        ld64    r1, [r2]
        dpush   r1                      ; the enclosing loop's list of LEAVEs
        st64    [r2], r0
        li      r1, v_dp
        ld64    r1, [r1]
        dpush   r1                      ; where the loop body starts
        leave
        defword "?DO", w_qdo, F_IMM
        enter
        call    need_compile
        call    loops_enter
        li      r1, p_qdo
        call    compile_call
        li      r2, v_leaves
        ld64    r1, [r2]
        dpush   r1
        st64    [r2], r0
        li      r1, OP_JMP
        li      r2, 0
        call    emit_branch
        call    chain_leave             ; the jump that skips the loop is a LEAVE too
        li      r1, v_dp
        ld64    r1, [r1]
        dpush   r1
        leave
        defword "LEAVE", w_leave, F_IMM
        enter
        call    need_compile
        call    loops_check
        emit    tpl_unloop
        li      r1, OP_JMP
        li      r2, 0
        call    emit_branch
        call    chain_leave
        leave
        defword "LOOP", w_loop, F_IMM
        enter
        call    need_compile
        li      r1, 2
        call    chk_ctl
        li      r1, p_loop
        call    compile_call
        jmp     loop_end
        defword "+LOOP", w_ploop, F_IMM
        enter
        call    need_compile
        li      r1, 2
        call    chk_ctl
        li      r1, p_ploop
        call    compile_call
loop_end:
        call    loops_leave
        dpop    r2                      ; the start of the body
        mov     r1, r2
        call    ctl_dest
        li      r1, OP_BNE
        call    emit_branch
        emit    tpl_unloop              ; drop the two loop cells
        call    resolve_leaves
        dpop    r1
        li      r2, v_leaves
        st64    [r2], r1                ; back to the enclosing loop's list
        leave

; ---- strings
; ." and S" compile a call to a runtime word followed by a length byte and the characters; the runtime
; word returns past them. Interpreting, they act at once.
p_dotq:                                 ; lr points at the length byte
        ld8     r2, [lr + 0]
        mov     r1, lr
        addi    r1, 1                   ; the text
        mov     r3, r1
        add     r3, r2                  ; where the code goes on
        push    r3
        call    type_str
        pop     r3
        jr      r3
p_squote:
        ld8     r2, [lr + 0]
        mov     r3, lr
        addi    r3, 1
        dpush   r3
        dpush   r2
        add     r3, r2
        jr      r3
; compile_string: r1 = the call target, r10 = text, r11 = length. Appends call, length byte, text.
compile_string:
        enter
        cmpi    r11, 256
        bgeu    cs_long
        call    compile_call
        mov     r1, r11
        call    emit_byte
        li      r2, v_dp
        ld64    r3, [r2]
        mov     r1, r10
        mov     r4, r11
cs_copy:
        cmpi    r4, 0
        beq     cs_done
        ld8     r5, [r1]
        st8     [r3], r5
        addi    r1, 1
        addi    r3, 1
        addi    r4, -1
        jmp     cs_copy
cs_done:
        st64    [r2], r3
        leave
cs_long:
        fail    msg_toolong
        defword ".\"", w_dotquote, F_IMM
        enter
        li      r1, 34
        call    parse_until
        mov     r10, r1
        mov     r11, r2
        li      r3, v_state
        ld64    r3, [r3]
        cmpi    r3, 0
        beq     dq_now
        li      r1, p_dotq
        call    compile_string
        leave
dq_now:
        mov     r1, r10
        mov     r2, r11
        call    type_str
        leave
        defword "S\"", w_squote, F_IMM
        enter
        li      r1, 34
        call    parse_until
        mov     r10, r1
        mov     r11, r2
        li      r3, v_state
        ld64    r3, [r3]
        cmpi    r3, 0
        beq     sq_now
        li      r1, p_squote
        call    compile_string
        leave
sq_now:
        dpush   r10                     ; interpreting: the text stays where it is in the source
        dpush   r11
        leave
        defword "CHAR", w_char          ; ( "c" -- c )
        enter
        call    parse_name
        cmpi    r2, 0
        beq     char_none
        ld8     r1, [r1]
        dpush   r1
        leave
char_none:
        fail    msg_noname
        defword "[CHAR]", w_bracket_char, F_IMM
        enter
        call    need_compile
        call    w_char
        dpop    r1
        call    compile_lit
        leave

; ---- comments
        defword "(", w_paren, F_IMM
        li      r1, 41
        jmp     skip_to
        defword "\\", w_backslash, F_IMM
        li      r1, 10
; skip_to: r1 = a character. Skip the source up to and including it (or to its end).
skip_to:
        li      r6, v_src
        ld64    r5, [r6 + 0]
        ld64    r4, [r6 + 8]
        add     r4, r5
        ld64    r3, [r6 + 16]
        add     r3, r5
st_loop:
        cmp     r3, r4
        bgeu    st_done
        ld8     r2, [r3]
        addi    r3, 1
        cmp     r2, r1
        bne     st_loop
st_done:
        sub     r3, r5
        st64    [r6 + 16], r3
        ret

; ---- input and output
        defword "EMIT", w_emit
        dpop    r1
        st8     [r0 + CON_OUT], r1
        ret
        defword "CR", w_cr
        jmp     newline
        defword "TYPE", w_type          ; ( addr len -- )
        dpop    r2
        dpop    r1
        jmp     type_str
        defword "KEY", w_key            ; -1 at the end of the input
        enter
        call    getc
        dpush   r1
        leave
        defword "ACCEPT", w_accept      ; ( addr n -- n ) read a line; 0 at the end of the input
        enter
        dpop    r2
        dpop    r1
        call    accept
        cmpi    r1, 0
        bge     ac_ok
        li      r1, 0
ac_ok:
        dpush   r1
        leave
        defword ".", w_dot              ; ( n -- ) signed, in BASE, then a space
        enter
        dpop    r1
        cmpi    r1, 0
        bge     dot_pos
        li      r2, '-'
        st8     [r0 + CON_OUT], r2
        not     r1
        addi    r1, 1
dot_pos:
        li      r2, v_base
        ld64    r2, [r2]
        call    print_u
        li      r2, 32
        st8     [r0 + CON_OUT], r2
        leave
        defword "U.", w_udot
        enter
        dpop    r1
        li      r2, v_base
        ld64    r2, [r2]
        call    print_u
        li      r2, 32
        st8     [r0 + CON_OUT], r2
        leave
        defword ".R", w_dotr            ; ( n width -- ) signed, right-justified in width columns
        enter
        dpop    r10                     ; width
        dpop    r11                     ; the number
        li      r12, 0                  ; 1 if there is a minus sign to print
        cmpi    r11, 0
        bge     dr_common
        li      r12, 1
        not     r11
        addi    r11, 1
        jmp     dr_common
        defword "U.R", w_udotr          ; ( u width -- )
        enter
        dpop    r10
        dpop    r11
        li      r12, 0
dr_common:
        mov     r1, r11
        li      r2, v_base
        ld64    r2, [r2]
        call    format_u
        mov     r11, r5                 ; the first digit
        li      r3, pad_end
        sub     r3, r5
        add     r3, r12                 ; the width the number needs
        sub     r10, r3                 ; the spaces to put in front
dr_pad:
        cmpi    r10, 0
        blt     dr_sign
        beq     dr_sign
        li      r1, 32
        st8     [r0 + CON_OUT], r1
        addi    r10, -1
        jmp     dr_pad
dr_sign:
        cmpi    r12, 0
        beq     dr_digits
        li      r1, '-'
        st8     [r0 + CON_OUT], r1
dr_digits:
        mov     r5, r11
        call    print_pad
        leave
        defword "PARSE-NAME", w_parsename ; ( "name" -- addr len ) len is 0 at the end of the line
        enter
        call    parse_name
        dpush   r1
        dpush   r2
        leave
        defword "WORDS", w_words
        enter
        li      r10, v_latest
        ld64    r10, [r10]
wd_loop:
        cmpi    r10, 0
        beq     wd_done
        ld8     r2, [r10 + 16]
        mov     r3, r2
        andi    r3, F_HID
        bne     wd_next                 ; not a name anyone can use yet
        andi    r2, F_LEN
        mov     r1, r10
        addi    r1, 17
        call    type_str
        li      r1, 32
        st8     [r0 + CON_OUT], r1
wd_next:
        ld64    r10, [r10]
        jmp     wd_loop
wd_done:
        call    newline
        leave
        defword "BYE", w_bye
        halt
        defword "TIMEMS", w_timems      ; ( -- ms ) milliseconds since 1970, for timing things
        timems  r1
        dpush   r1
        ret
        defword "ABORT", w_abort
        jmp     quit_reset

; ---- source
        defword "EVALUATE", w_evaluate  ; ( addr len -- ) interpret a string
        enter
        dpop    r2
        dpop    r1
        call    run_text
        leave
; run_text: r1 = text, r2 = length. Interpret it as the source, then go back to the old source.
run_text:
        enter
        li      r3, v_src
        ld64    r4, [r3 + 0]
        ld64    r5, [r3 + 8]
        ld64    r6, [r3 + 16]
        push    r4
        push    r5
        push    r6
        st64    [r3 + 0], r1
        st64    [r3 + 8], r2
        st64    [r3 + 16], r0
        call    interpret
        li      r3, v_src
        pop     r6
        pop     r5
        pop     r4
        st64    [r3 + 0], r4
        st64    [r3 + 8], r5
        st64    [r3 + 16], r6
        leave
        defword "INCLUDE", w_include    ; INCLUDE name: interpret a file from the disk
        enter
        call    parse_name
        cmpi    r2, 0
        beq     inc_noname
        cmpi    r2, 64
        bgeu    inc_nofile              ; too long to be a path
        li      r3, namebuf
        mov     r4, r2
inc_copy:
        cmpi    r4, 0
        beq     inc_copied
        ld8     r5, [r1]
        st8     [r3], r5
        addi    r1, 1
        addi    r3, 1
        addi    r4, -1
        jmp     inc_copy
inc_copied:
        st8     [r3], r0
        call    fs_mount
        cmpi    r1, FSE_OK
        bne     fs_fail
        li      r1, namebuf
        call    fs_open
        cmpi    r1, FSE_OK
        bne     fs_fail
        li      r10, FS_ENT
        ld64    r11, [r10 + FSX_SIZE]   ; the size
        li      r2, v_filetop
        ld64    r12, [r2]               ; where the text goes
        mov     r3, r11
        addi    r3, 511
        shri    r3, 9
        shli    r3, 9
        add     r3, r12                 ; the end of the sectors read
        li      r4, v_filelimit
        ld64    r4, [r4]
        cmp     r4, r3
        bltu    inc_big
        li      r2, v_filetop
        st64    [r2], r3                ; includes inside this one load after it
        push    r3
        mov     r1, r12
        call    fs_load
        cmpi    r1, FSE_OK
        bne     fs_fail
        mov     r1, r12
        mov     r2, r11
        call    run_text
        pop     r3
        li      r2, v_filetop
        st64    [r2], r12               ; ...and the space is free again afterwards
        leave
inc_noname:
        fail    msg_noname
inc_nofile:
        fail    msg_nofile
inc_big:
        fail    msg_filebig
; fs_fail: r1 = a nonzero FSE_* status. Report it and go back to the prompt.
fs_fail:
        shli    r1, 3
        li      r2, fs_errors
        add     r2, r1
        ld64    r2, [r2]
        jmp     abort

        .include "lib/console.asm"
        .include "lib/disk.asm"
        .include "lib/fs.asm"

; ---------------------------------------------------------------- code templates
; Machine code that the compiler copies into definitions. They are assembled here, so their
; encodings are the assembler's, and they are never run in place.
        halt
tpl_push:                               ; push r1 on the data stack
        addi    r13, -8
        st64    [r13 + 0], r1
tpl_push_end:
tpl_cond:                               ; pop a flag and compare it with 0 (Z set if false)
        ld64    r1, [r13 + 0]
        addi    r13, 8
        cmpi    r1, 0
tpl_cond_end:
tpl_prologue:                           ; the start of a definition: keep the caller's return address
        push    lr
tpl_prologue_end:
tpl_epilogue:                           ; the end of one
        pop     lr
        ret
tpl_epilogue_end:
tpl_unloop:                             ; drop a loop's two cells from the return stack
        addi    sp, 16
tpl_unloop_end:

; The end of the table of built-in words: a zero length ends the start-up loop.
        .data
dict_end:
        .quad   0, 0
        .byte   0

        .data
v_state:        .quad 0
v_base:         .quad 10
v_latest:       .quad 0
v_dp:           .quad 0
; the source being interpreted: its text, its length and the offset of the next character.
; Keep these three, and v_filetop after them, together in this order: INCLUDE saves them as a group
v_src:          .quad 0
v_srclen:       .quad 0
v_toin:         .quad 0
v_filetop:      .quad 0
v_s0:           .quad 0
v_rs0:          .quad 0
v_dictlimit:    .quad 0
v_filebase:     .quad 0
v_filelimit:    .quad 0
v_defstart:     .quad 0
v_defprev:      .quad 0
v_defdepth:     .quad 0
v_leaves:       .quad 0
v_loops:        .quad 0
v_wordaddr:     .quad 0
v_wordlen:      .quad 0
namebuf:        .space 64
pad:            .space 80
pad_end:
tib:            .space TIB_SIZE + 1

msg_banner:     .string "vcomp forth - WORDS lists the vocabulary, BYE quits\n"
msg_ok:         .string " ok\n"
msg_compiled:   .string " compiled\n"
msg_unknown:    .string " ?"
msg_underflow:  .string "stack underflow"
msg_compile_only: .string "compile-only word"
msg_mismatch:   .string "control structure mismatch"
msg_leave:      .string "leave outside a loop"
msg_nested:     .string "already compiling a definition"
msg_unbalanced: .string "unbalanced control structure (or stack changed) before ;"
msg_noname:     .string "name expected"
msg_toolong:    .string "name or string too long"
msg_nofile:     .string "no such file"
msg_filebig:    .string "file too big"
msg_fault:      .string "\n*** "
msg_at:         .string " at pc "
msg_arg:        .string ", arg "
fault_names:    .quad   n_fault_pit, n_fault_illegal, n_fault_memory, n_fault_divide
n_fault_pit:     .string "interrupt"
n_fault_illegal: .string "illegal instruction"
n_fault_memory:  .string "memory fault"
n_fault_divide:  .string "divide by zero"

; FSE_* status -> message
fs_errors:      .quad   fe_ok, fe_disk, fe_nofs, fe_damaged, fe_nofile, fe_full, fe_name, fe_size
                .quad   fe_old, fe_exists, fe_notdir, fe_isdir, fe_notempty, fe_ro, fe_path, fe_self, fe_noexec, fe_noram
fe_ok:          .string "ok"
fe_disk:        .string "no disk, or the host could not read the image (start vcomp with --disk FILE)"
fe_nofs:        .string "no file system on this disk"
fe_damaged:     .string "the file system is damaged"
fe_nofile:      .string "no such file"
fe_full:        .string "the disk is full"
fe_name:        .string "bad file name"
fe_size:        .string "bad size"
fe_old:         .string "this is an old version 1 disk"
fe_exists:      .string "name taken"
fe_notdir:      .string "not a directory"
fe_isdir:       .string "that is a directory"
fe_notempty:    .string "not empty"
fe_ro:          .string "read-only"
fe_path:        .string "bad path"
fe_self:        .string "bad move"
fe_noexec:      .string "not executable"
fe_noram:       .string "not enough RAM"

; the library of words written in Forth, interpreted at start-up
prelude:        .incbin "forth/prelude.fs"
prelude_end:
