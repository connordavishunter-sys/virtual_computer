; monitor.asm - a small monitor: a command line for poking at the machine.
;
;   vcomp run examples/monitor.asm --disk demo.img --disk-size 64K
;   vcomp tui examples/monitor.asm --disk demo.img --run
;
; Numbers are hex (0x prefix optional); #n is decimal. Type "help" at the prompt.
;
; It reads the keyboard with a wfi loop driven by the PIT (a tick every few milliseconds), so
; an idle monitor sleeps instead of spinning, and there is no window where a key can arrive
; between "check the keyboard" and "go to sleep".
;
; Faults and bad commands never stop it: a fault handler (VEC_ILLEGAL, VEC_MEMORY, VEC_DIVIDE)
; and the abort routine both print a message, throw away the stack and go back to the prompt.
; That includes faults inside a program started with "go" or "run".
;
; Registers: helper routines use r1-r9 and never touch r10-r13, so command handlers keep
; their working values there. Every routine says what it takes and returns.
;
; Memory: the monitor is at 0x100; "run" loads programs at USER_BASE, which is where programs
; assembled with ".org 0x8000" expect to be (see user_hello.asm); the stack is at the top of RAM.

        .equ    USER_BASE, 0x8000
        .equ    LINE_MAX, 120           ; longest line; the buffer has room for the NUL
        .equ    ARGS_MAX, 16            ; words per line, command included
        .equ    TICK_MS, 10             ; PIT period while waiting for a key
        .equ    MMIO_LO, 0x90           ; the device window, which "dump" does not read
        .equ    MMIO_HI, 0x100

        .include "lib/macros.asm"       ; enter, leave, print_hex ...

; Macros local to the monitor
        .macro  arg n                   ; r1 = the number in word n of the line
        li      r1, \n
        call    arg_num
        .endm
        .macro  arg_or n, default       ; the same, or `default` if the line has no word n
        li      r1, \n
        li      r2, \default
        call    arg_opt
        .endm
        .macro  strarg n                ; r1 = word n of the line, as a string
        li      r1, \n
        call    arg_str
        .endm
        .macro  say msg                 ; print a message (clobbers r2, r3)
        li      r2, \msg
        call    puts
        .endm
        .macro  fail msg                ; print a message and go back to the prompt
        li      r2, \msg
        jmp     abort
        .endm

        .text
start:
        li      r1, saved_sp
        st64    [r1], sp                ; where "recover" puts the stack back
        li      r1, fault_handler
        st64    [r0 + VEC_ILLEGAL], r1
        st64    [r0 + VEC_MEMORY], r1
        st64    [r0 + VEC_DIVIDE], r1
        li      r1, tick_handler
        st64    [r0 + VEC_PIT], r1
        li      r1, TICK_MS
        pit     r1
        say     msg_banner
        call    cmd_info

prompt:
        ei                              ; a fault or abort arrives here with interrupts off
        say     msg_prompt
        call    readline
        cmpi    r1, -1
        beq     leave                   ; end of input
        call    tokenize
        cmpi    r1, -1
        beq     too_many
        cmpi    r1, 0
        beq     prompt                  ; a blank line
        li      r2, argc_var
        st64    [r2], r1
        call    execute
        jmp     prompt
too_many:
        fail    msg_toomany
leave:  halt

; abort: r2 = message. Print it, then back to the prompt with a clean stack. Never returns.
abort:
        call    puts
        call    newline
recover:
        li      r2, saved_sp
        ld64    sp, [r2]
        jmp     prompt

; The handler for illegal instructions, memory faults and division by zero. On entry [sp] is
; the saved flags and [sp+8] the pc of the instruction that faulted.
fault_handler:
        ld64    r10, [sp + 8]
        ld64    r11, [r0 + FAULT_VEC]
        ld64    r12, [r0 + FAULT_ARG]
        say     msg_fault
        shli    r11, 3
        li      r1, fault_names
        add     r1, r11
        ld64    r2, [r1]
        call    puts
        say     msg_at
        print_hex r10
        say     msg_arg
        print_hex r12
        call    newline
        jmp     recover

tick_handler:
        iret

; ---------------------------------------------------------------- input

; getc: wait for a key. Returns it in r1, or -1 once the input has closed. Clobbers r1.
getc:
        ld8     r1, [r0 + KBD_STATUS]
        andi    r1, KBD_READY
        bne     getc_key
        ld8     r1, [r0 + KBD_STATUS]
        andi    r1, KBD_EOF
        bne     getc_eof
        ei
        wfi                             ; wakes on the next PIT tick at the latest
        jmp     getc
getc_key:
        ld8     r1, [r0 + KBD_DATA]
        ret
getc_eof:
        li      r1, -1
        ret

; readline: read a line into `line`, echoing as it goes (the terminal does not), with backspace.
; Returns the length in r1, or -1 if the input ended before anything was typed.
; Clobbers r1-r5.
readline:
        enter
        li      r4, line
        mov     r5, r4                  ; r5 = where the next character goes
rl_loop:
        call    getc
        cmpi    r1, -1
        beq     rl_eof
        cmpi    r1, 10
        beq     rl_done
        cmpi    r1, 13
        beq     rl_done
        cmpi    r1, 127
        beq     rl_back
        cmpi    r1, 8
        beq     rl_back
        cmpi    r1, 32
        blt     rl_loop                 ; ignore other control characters
        mov     r2, r5
        sub     r2, r4
        cmpi    r2, LINE_MAX
        bge     rl_loop                 ; line is full
        st8     [r5], r1
        addi    r5, 1
        st8     [r0 + CON_OUT], r1
        jmp     rl_loop
rl_back:
        cmp     r5, r4
        beq     rl_loop                 ; nothing to erase
        addi    r5, -1
        li      r1, 8
        st8     [r0 + CON_OUT], r1      ; back, space, back
        li      r1, 32
        st8     [r0 + CON_OUT], r1
        li      r1, 8
        st8     [r0 + CON_OUT], r1
        jmp     rl_loop
rl_eof:
        cmp     r5, r4
        bne     rl_done                 ; a last line with no newline still counts
        li      r1, -1
        leave
rl_done:
        li      r1, 10
        st8     [r0 + CON_OUT], r1
        st8     [r5], r0
        mov     r1, r5
        sub     r1, r4
        leave

; tokenize: split `line` at spaces, in place, into the pointers in `args`.
; Returns the number of words in r1, or -1 if there are more than ARGS_MAX. Clobbers r1-r4.
tokenize:
        li      r2, line
        li      r3, args
        li      r1, 0
tk_skip:
        ld8     r4, [r2]
        cmpi    r4, 0
        beq     tk_done
        cmpi    r4, 32
        bne     tk_word
        addi    r2, 1
        jmp     tk_skip
tk_word:
        cmpi    r1, ARGS_MAX
        bge     tk_many
        st64    [r3], r2
        addi    r3, 8
        addi    r1, 1
tk_scan:
        ld8     r4, [r2]
        cmpi    r4, 0
        beq     tk_done
        cmpi    r4, 32
        beq     tk_end
        addi    r2, 1
        jmp     tk_scan
tk_end:
        st8     [r2], r0                ; end the word
        addi    r2, 1
        jmp     tk_skip
tk_done:
        ret
tk_many:
        li      r1, -1
        ret

; parse_num: r1 = text. Returns the value in r1 and r2 = 0, or r2 = 1 if it is not a number.
; Hex digits, optionally after 0x; a leading # means decimal. Clobbers r1-r5.
parse_num:
        li      r3, 16
        ld8     r4, [r1]
        cmpi    r4, '#'
        bne     pn_prefix
        li      r3, 10
        addi    r1, 1
        jmp     pn_start
pn_prefix:
        cmpi    r4, '0'
        bne     pn_start
        ld8     r4, [r1 + 1]
        cmpi    r4, 'x'
        bne     pn_start
        addi    r1, 2
pn_start:
        li      r2, 0
        ld8     r4, [r1]
        cmpi    r4, 0
        beq     pn_bad                  ; no digits at all
pn_loop:
        ld8     r4, [r1]
        cmpi    r4, 0
        beq     pn_ok
        mov     r5, r4
        addi    r5, -48                 ; '0'
        cmpi    r5, 10
        bltu    pn_digit
        mov     r5, r4
        ori     r5, 32                  ; fold upper case to lower
        addi    r5, -97                 ; 'a'
        cmpi    r5, 6
        bgeu    pn_bad
        addi    r5, 10
pn_digit:
        cmp     r5, r3
        bgeu    pn_bad                  ; a digit too big for the base
        mul     r2, r3
        add     r2, r5
        addi    r1, 1
        jmp     pn_loop
pn_ok:
        mov     r1, r2
        li      r2, 0
        ret
pn_bad:
        li      r1, 0
        li      r2, 1
        ret

; streq: r1, r2 = two strings. Returns r1 = 1 if they are equal, else 0. Clobbers r1-r4.
streq:
        ld8     r3, [r1]
        ld8     r4, [r2]
        cmp     r3, r4
        bne     se_no
        cmpi    r3, 0
        beq     se_yes
        addi    r1, 1
        addi    r2, 1
        jmp     streq
se_yes:
        li      r1, 1
        ret
se_no:
        li      r1, 0
        ret

; arg_num: r1 = word index (0 is the command). Returns that word as a number in r1.
; Aborts the command if it is missing or not a number. Clobbers r1-r5.
arg_num:
        li      r3, argc_var
        ld64    r3, [r3]
        cmp     r1, r3
        bge     missing_arg
        shli    r1, 3
        li      r2, args
        add     r1, r2
        ld64    r1, [r1]
        push    lr
        call    parse_num
        pop     lr
        cmpi    r2, 0
        bne     bad_number
        ret

; arg_opt: like arg_num, but r2 = the value to return when the word is not there.
arg_opt:
        li      r3, argc_var
        ld64    r3, [r3]
        cmp     r1, r3
        blt     ao_have
        mov     r1, r2
        ret
ao_have:
        enter
        call    arg_num
        leave

; arg_str: r1 = word index. Returns the word itself, a string, in r1. Aborts the command if the
; line is not that long. Clobbers r1-r3.
arg_str:
        li      r3, argc_var
        ld64    r3, [r3]
        cmp     r1, r3
        bge     missing_arg
        shli    r1, 3
        li      r2, args
        add     r1, r2
        ld64    r1, [r1]
        ret

missing_arg:
        fail    msg_missing
bad_number:
        fail    msg_badnum

; ---------------------------------------------------------------- output

; putc: print the character in r1.
putc:
        st8     [r0 + CON_OUT], r1
        ret

put_space:
        li      r1, 32
        st8     [r0 + CON_OUT], r1
        ret

; put_hex: print r1 as exactly r2 hex digits, no prefix. Clobbers r2-r4.
put_hex:
        shli    r2, 2                   ; r2 = bit position just above the next digit
ph_loop:
        cmpi    r2, 0
        beq     ph_done
        addi    r2, -4
        mov     r3, r1
        shr     r3, r2
        andi    r3, 15
        cmpi    r3, 10
        blt     ph_digit
        addi    r3, 39                  ; 'a' - '0' - 10
ph_digit:
        addi    r3, 48
        st8     [r0 + CON_OUT], r3
        jmp     ph_loop
ph_done:
        ret

; peek: r1 = address. Returns the byte in r1 and r2 = 1, or r2 = 0 if the address is in the
; device window (reading a device register has side effects, and most of the window faults).
peek:
        cmpi    r1, MMIO_LO
        bltu    peek_ok
        cmpi    r1, MMIO_HI
        bgeu    peek_ok
        li      r1, 0
        li      r2, 0
        ret
peek_ok:
        ld8     r1, [r1]
        li      r2, 1
        ret

; ---------------------------------------------------------------- commands
; Each handler is entered with lr set to return to `execute`, and reads its words with
; arg_num / arg_opt. A handler that calls anything saves lr first.

; execute: run the command in args[0], argc_var words in all.
execute:
        enter
        li      r1, args
        ld64    r7, [r1]
        li      r8, commands
ex_loop:
        ld64    r2, [r8]
        cmpi    r2, 0
        beq     ex_unknown
        mov     r1, r7
        call    streq
        cmpi    r1, 0
        bne     ex_found
        addi    r8, 16
        jmp     ex_loop
ex_found:
        ld64    r1, [r8 + 8]
        callr   r1
        leave
ex_unknown:
        say     msg_unknown
        mov     r2, r7
        call    puts
        fail    msg_unknown2

cmd_help:
        li      r2, msg_help
        jmp     puts                    ; puts returns straight to execute

cmd_quit:
        enter
        arg_or  1, 0
        st64    [r0 + SYS_EXIT], r1
        leave

cmd_info:
        enter
        say     msg_ram
        ramsize r1
        print_hex r1
        say     msg_bytes
        call    disk_capacity
        cmpi    r1, 0
        beq     info_nodisk
        mov     r10, r1
        say     msg_disk
        print_hex r10
        say     msg_sectors
        jmp     info_user
info_nodisk:
        say     msg_nodisk
info_user:
        say     msg_user
        li      r1, USER_BASE
        print_hex r1
        call    newline
        leave

; dump ADDR [LEN]: 16 bytes a row, as hex and as text. Device registers show as --.
cmd_dump:
        enter
        arg     1
        mov     r10, r1                 ; r10 = address
        arg_or  2, 0x80
        mov     r11, r1                 ; r11 = bytes left
dump_row:
        cmpi    r11, 0
        beq     dump_done
        mov     r1, r10
        li      r2, 8
        call    put_hex
        li      r1, ':'
        call    putc
        mov     r12, r11                ; r12 = bytes in this row, at most 16
        cmpi    r12, 16
        bltu    dump_short
        li      r12, 16
dump_short:
        li      r13, 0                  ; r13 = column
dump_hex:
        cmpi    r13, 16
        bge     dump_text
        call    put_space
        cmp     r13, r12
        bge     dump_pad
        mov     r1, r10
        add     r1, r13
        call    peek
        cmpi    r2, 0
        beq     dump_dash
        li      r2, 2
        call    put_hex
        jmp     dump_hex_next
dump_dash:
        li      r1, '-'
        call    putc
        call    putc
        jmp     dump_hex_next
dump_pad:
        call    put_space
        call    put_space
dump_hex_next:
        addi    r13, 1
        jmp     dump_hex
dump_text:
        call    put_space
        li      r1, '|'
        call    putc
        li      r13, 0
dump_ch:
        cmp     r13, r12
        bge     dump_ch_end
        mov     r1, r10
        add     r1, r13
        call    peek
        cmpi    r2, 0
        beq     dump_dot
        cmpi    r1, 32
        blt     dump_dot
        cmpi    r1, 127
        bge     dump_dot
        jmp     dump_put
dump_dot:
        li      r1, '.'
dump_put:
        call    putc
        addi    r13, 1
        jmp     dump_ch
dump_ch_end:
        li      r1, '|'
        call    putc
        call    newline
        add     r10, r12
        sub     r11, r12
        jmp     dump_row
dump_done:
        leave

; poke ADDR BYTE...: store bytes at consecutive addresses.
cmd_poke:
        enter
        li      r1, argc_var
        ld64    r12, [r1]
        cmpi    r12, 3
        blt     missing_arg
        arg     1
        mov     r10, r1                 ; r10 = where the next byte goes
        li      r11, 2                  ; r11 = index of the next word
poke_loop:
        cmp     r11, r12
        bge     poke_done
        mov     r1, r11
        call    arg_num
        cmpi    r1, 256
        bgeu    bad_byte
        st8     [r10], r1
        addi    r10, 1
        addi    r11, 1
        jmp     poke_loop
poke_done:
        leave
bad_byte:
        fail    msg_badbyte

; read SECTOR ADDR [N] copies disk sectors into RAM; write SECTOR ADDR [N] does the opposite.
cmd_read:
        li      r12, DISK_READ
        jmp     disk_rw
cmd_write:
        li      r12, DISK_WRITE
disk_rw:
        enter
        arg     1
        mov     r10, r1                 ; r10 = sector
        arg     2
        mov     r11, r1                 ; r11 = RAM address
        arg_or  3, 1
        mov     r3, r1                  ; r3 = count
        mov     r1, r10
        mov     r2, r11
        cmpi    r12, DISK_READ
        bne     rw_write
        call    disk_read
        jmp     rw_check
rw_write:
        call    disk_write
rw_check:
        cmpi    r1, DISK_OK
        bne     disk_fail
        say     msg_ok
        leave

; disk_fail: r1 = a nonzero DISK_E_* status. Report it and go back to the prompt.
disk_fail:
        shli    r1, 3
        li      r2, disk_errors
        add     r2, r1
        ld64    r2, [r2]
        jmp     abort

; ---------------------------------------------------------------- the file system
; Every command mounts first (reads the superblock afresh), so none of them ever works on a stale
; copy. The working directory is checked then too: if it has been deleted or moved away from
; underneath us, the monitor says so and goes back to /. fs_fail turns an FSE_* status into a message.

; try_mount: mount and check the working directory. Returns the FSE_* status in r1. When it is
; FSE_OK, r10-r13 are as they were.
try_mount:
        enter
        push2   r10, r11
        push2   r12, r13
        call    fs_mount
        cmpi    r1, FSE_OK
        bne     tm_out                  ; (a failure leaves the stack as it was on entry to fs_mount,
        ldv     r1, fs_cwd              ;  so the pops below still match)
        cmpi    r1, 0
        beq     tm_ok
        call    fs_pwd                  ; walks up from it: damaged if it is not where its .. says
        cmpi    r1, FSE_OK
        beq     tm_ok
        li      r1, fs_cwd
        st64    [r1], r0
        say     msg_cwd_gone
tm_ok:
        li      r1, FSE_OK
tm_out:
        pop2    r12, r13
        pop2    r10, r11
        leave

; do_mount: mount, or report why not and go back to the prompt.
do_mount:
        enter
        call    try_mount
        cmpi    r1, FSE_OK
        bne     fs_fail
        leave

; fs_fail: r1 = a nonzero FSE_* status.
fs_fail:
        shli    r1, 3
        li      r2, fs_errors
        add     r2, r1
        ld64    r2, [r2]
        jmp     abort

; put_dd: print r1 (0-99) as two digits. Clobbers r1-r3.
put_dd:
        mov     r2, r1
        li      r3, 10
        divu    r2, r3
        remu    r1, r3
        addi    r2, 48
        addi    r1, 48
        st8     [r0 + CON_OUT], r2
        st8     [r0 + CON_OUT], r1
        ret

; put_udec_w: print r1 in a field r2 characters wide, right-aligned. Clobbers r1-r5.
put_udec_w:
        enter
        push    r1
        li      r4, 1                   ; r4 = digits
        mov     r3, r1
pw_cnt:
        cmpi    r3, 10
        bltu    pw_counted
        li      r5, 10
        divu    r3, r5
        addi    r4, 1
        jmp     pw_cnt
pw_counted:
        cmp     r2, r4
        bltu    pw_print
        sub     r2, r4                  ; r2 = spaces to add
pw_pad:
        cmpi    r2, 0
        beq     pw_print
        call    put_space
        addi    r2, -1
        jmp     pw_pad
pw_print:
        pop     r1
        print_udec r1
        leave

; put_date: print the Unix time in r1 as YYYY-MM-DD HH:MM (UTC). Clobbers r1-r9.
put_date:
        enter
        push2   r10, r11
        push2   r12, r13
        li      r2, 86400
        mov     r10, r1
        divu    r10, r2                 ; r10 = days since 1970-01-01
        remu    r1, r2
        mov     r11, r1                 ; r11 = seconds into the day
        addi    r10, 719468             ; days from 0000-03-01
        li      r2, 146097
        mov     r12, r10
        divu    r12, r2                 ; r12 = era
        mul     r2, r12
        sub     r10, r2                 ; r10 = day of the era
        mov     r1, r10
        li      r2, 1460
        divu    r1, r2
        mov     r3, r10
        li      r2, 36524
        divu    r3, r2
        mov     r4, r10
        li      r2, 146096
        divu    r4, r2
        mov     r13, r10
        sub     r13, r1
        add     r13, r3
        sub     r13, r4
        li      r2, 365
        divu    r13, r2                 ; r13 = year of the era
        li      r2, 400
        mul     r12, r2
        add     r12, r13                ; r12 = the year (counting from March)
        mov     r1, r13
        li      r2, 365
        mul     r1, r2
        mov     r3, r13
        shri    r3, 2
        add     r1, r3
        mov     r3, r13
        li      r2, 100
        divu    r3, r2
        sub     r1, r3
        sub     r10, r1                 ; r10 = day of the year
        mov     r1, r10
        li      r2, 5
        mul     r1, r2
        addi    r1, 2
        li      r2, 153
        divu    r1, r2                  ; r1 = month, counting from March
        mov     r3, r1
        li      r2, 153
        mul     r3, r2
        addi    r3, 2
        li      r2, 5
        divu    r3, r2
        sub     r10, r3
        addi    r10, 1                  ; r10 = day of the month
        cmpi    r1, 10
        bgeu    pd_late
        addi    r1, 3
        jmp     pd_month
pd_late:
        addi    r1, -9
pd_month:
        mov     r13, r1                 ; r13 = month
        cmpi    r13, 3
        bgeu    pd_year
        addi    r12, 1                  ; January and February belong to the next year
pd_year:
        mov     r1, r12
        li      r2, 100
        divu    r1, r2
        call    put_dd
        mov     r1, r12
        li      r2, 100
        remu    r1, r2
        call    put_dd
        li      r1, '-'
        call    putc
        mov     r1, r13
        call    put_dd
        li      r1, '-'
        call    putc
        mov     r1, r10
        call    put_dd
        call    put_space
        mov     r1, r11
        li      r2, 3600
        divu    r1, r2
        call    put_dd
        li      r1, ':'
        call    putc
        mov     r1, r11
        li      r2, 3600
        remu    r1, r2
        li      r2, 60
        divu    r1, r2
        call    put_dd
        pop2    r12, r13
        pop2    r10, r11
        leave

; put_entry: r1 = a directory entry, r2 = nonzero for a long line. Print it: its name (and / if it is
; a directory), or `dxr size date name` for a long one. Clobbers r1-r9.
put_entry:
        enter
        push2   r10, r11
        mov     r10, r1
        ld8     r11, [r10 + FSX_FLAGS]
        cmpi    r2, 0
        beq     pe_name
        li      r1, '-'
        mov     r2, r11
        andi    r2, FSF_DIR
        beq     pe_x
        li      r1, 'd'
pe_x:
        call    putc
        li      r1, '-'
        mov     r2, r11
        andi    r2, FSF_EXEC
        beq     pe_r
        li      r1, 'x'
pe_r:
        call    putc
        li      r1, '-'
        mov     r2, r11
        andi    r2, FSF_RO
        beq     pe_size
        li      r1, 'r'
pe_size:
        call    putc
        call    put_space
        andi    r11, FSF_DIR
        beq     pe_file
        say     msg_dirsize
        jmp     pe_date
pe_file:
        ld64    r1, [r10 + FSX_SIZE]
        li      r2, 10
        call    put_udec_w
pe_date:
        call    put_space
        ld64    r1, [r10 + FSX_MTIME]
        call    put_date
        call    put_space
pe_name:
        mov     r2, r10
        call    puts
        ld8     r1, [r10 + FSX_FLAGS]
        andi    r1, FSF_DIR
        beq     pe_done
        li      r1, '/'
        call    putc
pe_done:
        call    newline
        pop2    r10, r11
        leave

; ls [-l] [PATH]: the entries of a directory (the working directory by default), or one file.
cmd_ls:
        enter
        li      r10, 0                  ; r10 = long?
        li      r11, 1                  ; r11 = the word the path would be
        li      r1, argc_var
        ld64    r12, [r1]
        cmpi    r12, 2
        blt     ls_nolong
        strarg  1
        li      r2, s_dash_l
        call    streq
        cmpi    r1, 0
        beq     ls_nolong
        li      r10, 1
        li      r11, 2
ls_nolong:
        li      r13, s_empty            ; r13 = the path
        cmp     r11, r12
        bge     ls_go
        mov     r1, r11
        call    arg_str
        mov     r13, r1
ls_go:
        call    do_mount
        mov     r1, r13
        call    fs_stat
        cmpi    r1, FSE_OK
        bne     fs_fail
        li      r1, FS_ENT
        ld8     r2, [r1 + FSX_FLAGS]
        andi    r2, FSF_DIR
        bne     ls_dir
        mov     r2, r10
        call    put_entry               ; a file: only that one
        leave
ls_dir:
        call    fs_ls_start
        cmpi    r1, FSE_OK
        bne     fs_fail
ls_next:
        call    fs_ls_next
        cmpi    r1, FSE_OK
        bne     fs_fail
        cmpi    r2, 0
        beq     ls_done
        mov     r1, r2
        mov     r2, r10
        call    put_entry
        jmp     ls_next
ls_done:
        leave

; load_file: r1 = a path (mounted already). Reads the file to USER_BASE and returns its size in r1.
load_file:
        enter
        call    fs_open
        cmpi    r1, FSE_OK
        bne     fs_fail
        li      r1, FS_ENT
        ld64    r4, [r1 + FSX_SIZE]
        ramsize r5
        li      r6, USER_BASE + 0x4800  ; leave room for the last sector's tail and the stack
        sub     r5, r6
        cmp     r5, r4
        bltu    lf_big
        li      r1, USER_BASE
        call    fs_load
        cmpi    r1, FSE_OK
        bne     fs_fail
        li      r1, FS_ENT
        ld64    r1, [r1 + FSX_SIZE]
        leave
lf_big:
        fail    msg_toobig

; cat PATH: print a file as text (anything unprintable shows as a dot).
cmd_cat:
        enter
        strarg  1
        mov     r10, r1
        call    do_mount
        mov     r1, r10
        call    load_file
        mov     r12, r1                 ; r12 = bytes left
        cmpi    r12, 0
        beq     cat_done
        li      r13, USER_BASE
cat_loop:
        ld8     r1, [r13]
        cmpi    r1, 10
        beq     cat_put
        cmpi    r1, 32
        blt     cat_dot
        cmpi    r1, 127
        blt     cat_put
cat_dot:
        li      r1, '.'
cat_put:
        call    putc
        addi    r13, 1
        addi    r12, -1
        cmpi    r12, 0
        bne     cat_loop
        ld8     r1, [r13 - 1]
        cmpi    r1, 10
        beq     cat_done
        call    newline                 ; the file did not end with one
cat_done:
        leave

; save PATH ADDR LEN: store LEN bytes of RAM as a file, replacing one with that name.
; append PATH ADDR LEN: add them to the end of a file that is there already.
cmd_save:
        li      r13, 0
        jmp     save_go
cmd_append:
        li      r13, 1
save_go:
        enter
        strarg  1
        mov     r10, r1
        arg     2
        mov     r11, r1
        arg     3
        mov     r12, r1
        call    do_mount
        mov     r1, r10
        mov     r2, r11
        mov     r3, r12
        cmpi    r13, 0
        bne     save_append
        li      r4, 0
        call    fs_create
        jmp     save_check
save_append:
        call    fs_append
save_check:
        cmpi    r1, FSE_OK
        bne     fs_fail
        say     msg_ok
        leave

; rm PATH: delete a file.  rmdir PATH: delete an empty directory.  mkdir PATH: make one.
cmd_rm:
        li      r13, fs_remove
        jmp     path_cmd
cmd_rmdir:
        li      r13, fs_rmdir
        jmp     path_cmd
cmd_mkdir:
        li      r13, fs_mkdir
path_cmd:
        enter
        strarg  1
        mov     r10, r1
        call    do_mount
        mov     r1, r10
        callr   r13
        cmpi    r1, FSE_OK
        bne     fs_fail
        say     msg_ok
        leave

; mv FROM TO: rename a file or directory, or move it (into TO, if that is a directory).
cmd_mv:
        enter
        strarg  1
        mov     r10, r1
        strarg  2
        mov     r11, r1
        call    do_mount
        mov     r1, r10
        mov     r2, r11
        call    fs_rename
        cmpi    r1, FSE_OK
        bne     fs_fail
        say     msg_ok
        leave

; chmod PATH +x | -x | +w | -w: make a file executable (or not) or writable (or read-only).
cmd_chmod:
        enter
        strarg  1
        mov     r10, r1
        strarg  2
        mov     r11, r1
        li      r12, chmod_modes
chm_loop:
        ld64    r2, [r12]
        cmpi    r2, 0
        beq     chm_bad
        mov     r1, r11
        call    streq
        cmpi    r1, 0
        bne     chm_found
        addi    r12, 24
        jmp     chm_loop
chm_found:
        call    do_mount
        mov     r1, r10
        ld64    r2, [r12 + 8]
        ld64    r3, [r12 + 16]
        call    fs_chmod
        cmpi    r1, FSE_OK
        bne     fs_fail
        say     msg_ok
        leave
chm_bad:
        fail    msg_chmod

; cd [PATH]: change the working directory (to / with no path).  pwd: print it.
cmd_cd:
        enter
        li      r10, s_slash
        li      r1, argc_var
        ld64    r1, [r1]
        cmpi    r1, 2
        blt     cd_go
        strarg  1
        mov     r10, r1
cd_go:
        call    do_mount
        mov     r1, r10
        call    fs_chdir
        cmpi    r1, FSE_OK
        bne     fs_fail
        leave

cmd_pwd:
        enter
        call    do_mount
        ldv     r1, fs_cwd
        call    fs_pwd
        cmpi    r1, FSE_OK
        bne     fs_fail
        call    puts
        call    newline
        leave

; df: the free space.
cmd_df:
        enter
        call    do_mount
        call    fs_df
        cmpi    r1, FSE_OK
        bne     fs_fail
        print_udec r2
        say     msg_df_of
        ldv     r1, fs_total
        print_udec r1
        say     msg_df_free
        leave

; fsck: check the whole file system and say what is wrong with it. It does not repair anything; the host
; does that (vcomp fs check IMAGE --fix). The bitmap goes at USER_BASE, so a program loaded there is lost.
cmd_fsck:
        enter
        call    do_mount
        li      r1, fsck_report
        li      r2, USER_BASE
        ramsize r3
        li      r4, 0x4800
        sub     r3, r4
        call    fs_fsck
        cmpi    r1, FSE_OK
        bne     fs_fail
        mov     r10, r2
        mov     r11, r3
        mov     r12, r4
        print_udec r10
        say     msg_fk_files
        print_udec r11
        say     msg_fk_dirs
        cmpi    r12, 0
        bne     fsck_bad
        say     msg_fk_clean
        leave
fsck_bad:
        print_udec r12
        say     msg_fk_problems
        leave

; fsck_report: fs_fsck's report routine (see lib/fsck.asm): r1 = FSK_* code, r2 = a sector, r3 = the entry or 0,
; r4 = a number. Prints one line.
fsck_report:
        enter
        push2   r10, r11
        push2   r12, r13
        mov     r10, r1
        mov     r11, r2
        mov     r12, r3
        mov     r13, r4
        cmpi    r10, FSK_FAT
        bne     fkr_notfat
        say     msg_fk_fat
        print_udec r11
        jmp     fkr_tail
fkr_notfat:
        cmpi    r10, FSK_LEAK
        bne     fkr_dir
        print_udec r13
        say     msg_fk_leak
        print_udec r11
        jmp     fkr_tail
fkr_dir:
        say     msg_fk_dir
        print_udec r11
        say     msg_fk_colon
        cmpi    r12, 0
        beq     fkr_tail
        li      r1, 39                  ; '
        call    putc
        li      r5, 32
fkr_name:
        ld8     r1, [r12]
        cmpi    r1, 0
        beq     fkr_named
        cmpi    r1, 32
        blt     fkr_dot
        cmpi    r1, 127
        blt     fkr_put
fkr_dot:
        li      r1, '.'
fkr_put:
        call    putc
        addi    r12, 1
        addi    r5, -1
        bne     fkr_name
fkr_named:
        li      r1, 39
        call    putc
        call    put_space
fkr_tail:
        shli    r10, 3
        li      r1, fsck_tails
        add     r1, r10
        ld64    r2, [r1]
        call    puts
        cmpi    r10, 80                 ; FSK_SLACK * 8
        bne     fkr_nl
        say     msg_fk_by
        print_udec r13
fkr_nl:
        call    newline
        pop2    r12, r13
        pop2    r10, r11
        leave

; clock [SECONDS]: make every file time SECONDS (Unix time) from now on; no argument or 0 goes back
; to the machine's clock. (For tests: two disks built the same way are then identical.)
cmd_clock:
        enter
        arg_or  1, 0
        stv     fs_fixed_time, r1
        say     msg_ok
        leave

; mkfs: format the disk. Erases every file.
cmd_mkfs:
        enter
        call    fs_mkfs
        cmpi    r1, FSE_OK
        bne     fs_fail
        li      r1, fs_cwd
        st64    [r1], r0
        say     msg_ok
        leave

; run PATH | SECTOR [N]: load an executable file, or N sectors (default 1) from SECTOR, at USER_BASE
; and call it. A name wins over a number that happens to look like it (use 0x or # for the number).
; A program that ends with ret comes back here; one that halts ends the machine.
cmd_run:
        enter
        strarg  1
        mov     r10, r1
        call    try_mount               ; no file system, or no such file: it can only be a sector
        cmpi    r1, FSE_OK
        bne     run_sector
        mov     r1, r10
        call    fs_stat
        cmpi    r1, FSE_OK
        bne     run_sector
        li      r1, FS_ENT
        ld8     r2, [r1 + FSX_FLAGS]
        andi    r2, FSF_DIR
        bne     run_isdir
        ld8     r2, [r1 + FSX_FLAGS]
        andi    r2, FSF_EXEC
        beq     run_noexec
        strarg  1
        call    load_file
        jmp     run_go
run_isdir:
        li      r1, FSE_ISDIR
        jmp     fs_fail
run_noexec:
        li      r1, FSE_NOEXEC
        jmp     fs_fail
run_sector:
        arg     1
        mov     r10, r1
        arg_or  2, 1
        mov     r3, r1
        mov     r1, r10
        li      r2, USER_BASE
        call    disk_read
        cmpi    r1, DISK_OK
        bne     disk_fail
run_go:
        li      r1, USER_BASE
        callr   r1
        leave

; go ADDR: call the code at ADDR.
cmd_go:
        enter
        arg     1
        callr   r1
        leave

        .include "lib/console.asm"
        .include "lib/disk.asm"
        .include "lib/fs.asm"
        .include "lib/fsck.asm"

        .data
msg_banner:   .string "vcomp monitor - numbers are hex (#n for decimal), 'help' lists commands\n"
msg_prompt:   .string "> "
msg_ok:       .string "ok\n"
msg_fk_files: .string " files, "
msg_fk_dirs:  .string " directories, "
msg_fk_clean: .string "no problems\n"
msg_fk_problems: .string " problem(s); repair on the host: vcomp fs check IMAGE --fix\n"
msg_fk_fat:   .string "FAT entry "
msg_fk_dir:   .string "directory at sector "
msg_fk_colon: .string ": "
msg_fk_leak:  .string " sector(s) are in use but nothing reaches them (a crash can leave this); the first is "
msg_fk_by:    .string " sector(s)"
fsck_tails:   .quad   s_empty, ft_fat, ft_stale, ft_nodot, ft_name, ft_twice, ft_flags, ft_chain, ft_short, ft_shared, ft_slack, s_empty, ft_deep
ft_fat:       .string " should be reserved"
ft_stale:     .string "'..' names the wrong parent (a crash can leave this)"
ft_nodot:     .string "has no '..'"
ft_name:      .string "has a bad name"
ft_twice:     .string "appears twice in its directory"
ft_flags:     .string "has bad flags"
ft_chain:     .string "has a damaged chain of sectors"
ft_short:     .string "has fewer sectors than its size needs"
ft_shared:    .string "uses sectors that another name owns (a crash can leave this)"
ft_slack:     .string "has more sectors than its size needs (a crash can leave this), by"
ft_deep:      .string "is nested too deep"
msg_dirsize:  .string "         -"
msg_df_of:    .string " of "
msg_df_free:  .string " sectors free\n"
msg_cwd_gone: .string "the working directory is gone; back at /\n"
msg_toobig:   .string "that file is too big to load"
msg_chmod:    .string "chmod PATH +x, -x, +w or -w"
s_dash_l:     .string "-l"
s_empty:      .string ""
s_slash:      .string "/"
s_px:         .string "+x"
s_mx:         .string "-x"
s_pw:         .string "+w"
s_mw:         .string "-w"
msg_ram:      .string "ram:  "
msg_bytes:    .string " bytes\n"
msg_disk:     .string "disk: "
msg_sectors:  .string " sectors of 512 bytes\n"
msg_nodisk:   .string "disk: none (start vcomp with --disk FILE)\n"
msg_user:     .string "run:  programs load at "
msg_fault:    .string "\n*** "
msg_at:       .string " at pc "
msg_arg:      .string ", arg "
msg_toomany:  .string "too many words on the line"
msg_unknown:  .string "unknown command '"
msg_unknown2: .string "' (try help)"
msg_missing:  .string "missing argument (try help)"
msg_badnum:   .string "not a number (hex, or #decimal)"
msg_badbyte:  .string "a byte is 0..ff"
msg_help:     .ascii  "commands (numbers are hex; #n is decimal):\n"
              .ascii  "  dump ADDR [LEN]        hex dump of memory, 16 bytes a row (d)\n"
              .ascii  "  poke ADDR BYTE...      store up to 14 bytes at consecutive addresses (p)\n"
              .ascii  "  read SECTOR ADDR [N]   disk -> RAM, N sectors, default 1 (r)\n"
              .ascii  "  write SECTOR ADDR [N]  RAM -> disk (w)\n"
              .ascii  "  run PATH | SECTOR [N]  load an executable file (or N sectors) at 0x8000 and call it\n"
              .ascii  "  ls [-l] [PATH]         list a directory (-l: flags, size, date); / ends a directory\n"
              .ascii  "  cat PATH               show a file as text\n"
              .ascii  "  save PATH ADDR LEN     store LEN bytes of RAM as a file\n"
              .ascii  "  append PATH ADDR LEN   add LEN bytes of RAM to the end of a file\n"
              .ascii  "  rm PATH                delete a file\n"
              .ascii  "  mkdir PATH, rmdir PATH make, or delete an empty, directory\n"
              .ascii  "  mv FROM TO             rename or move a file or directory\n"
              .ascii  "  chmod PATH +x|-x|+w|-w executable or not; writable or read-only\n"
              .ascii  "  cd [PATH], pwd         change, or show, the working directory\n"
              .ascii  "  df                     free sectors\n"
              .ascii  "  clock [SECONDS]        fix the time files get (0: use the real clock)\n"
              .ascii  "  fsck                   check the file system (repairs: vcomp fs check IMAGE --fix)\n"
              .ascii  "  mkfs                   format the disk (erases every file)\n"
              .ascii  "  go ADDR                call the code at ADDR (g)\n"
              .ascii  "  info                   RAM and disk sizes (i)\n"
              .ascii  "  help                   this list (?)\n"
              .string "  quit [CODE]            leave the monitor (q)\n"

; FSE_* status -> message
fs_errors:    .quad   fe_ok, fe_disk, fe_nofs, fe_damaged, fe_nofile, fe_full, fe_name, fe_size
              .quad   fe_old, fe_exists, fe_notdir, fe_isdir, fe_notempty, fe_ro, fe_path, fe_self, fe_noexec, fe_noram
fe_ok:        .string "ok"
fe_disk:      .string "disk: no disk, or the host could not read or write the image"
fe_nofs:      .string "no file system on this disk (try mkfs)"
fe_damaged:   .string "the file system is damaged (mkfs starts over, and erases it)"
fe_nofile:    .string "no such file or directory"
fe_full:      .string "the disk is full"
fe_name:      .string "bad name (up to 31 of letters, digits and . _ -, not starting with a digit)"
fe_size:      .string "the disk is too small to format"
fe_old:       .string "this disk has the old version 1 file system (convert it with: vcomp fs upgrade OLD NEW)"
fe_exists:    .string "that name is already taken"
fe_notdir:    .string "not a directory"
fe_isdir:     .string "that is a directory"
fe_notempty:  .string "the directory is not empty"
fe_ro:        .string "read-only (chmod PATH +w to change that)"
fe_path:      .string "bad path"
fe_self:      .string "a directory cannot move into itself"
fe_noexec:    .string "not executable (chmod PATH +x first)"
fe_noram:     .string "not enough RAM for that"

; fault vector -> name, for the fault handler
fault_names:  .quad   n_fault_pit, n_fault_illegal, n_fault_memory, n_fault_divide
n_fault_pit:     .string "interrupt"
n_fault_illegal: .string "illegal instruction"
n_fault_memory:  .string "memory fault"
n_fault_divide:  .string "divide by zero"

; DISK_E_* status -> message
disk_errors:  .quad   e_ok, e_nodisk, e_range, e_ram, e_op, e_io
e_ok:         .string "disk: ok"
e_nodisk:     .string "disk: no disk attached (start vcomp with --disk FILE)"
e_range:      .string "disk: those sectors are not on the disk"
e_ram:        .string "disk: that address range is not inside RAM"
e_op:         .string "disk: bad operation"
e_io:         .string "disk: the host could not read or write the image"

; the commands: name, handler. Several names may share a handler. Ends with a zero.
commands:
        .quad   n_help, cmd_help
        .quad   n_q, cmd_help
        .quad   n_dump, cmd_dump
        .quad   n_d, cmd_dump
        .quad   n_poke, cmd_poke
        .quad   n_p, cmd_poke
        .quad   n_read, cmd_read
        .quad   n_r, cmd_read
        .quad   n_write, cmd_write
        .quad   n_w, cmd_write
        .quad   n_run, cmd_run
        .quad   n_go, cmd_go
        .quad   n_g, cmd_go
        .quad   n_ls, cmd_ls
        .quad   n_cat, cmd_cat
        .quad   n_save, cmd_save
        .quad   n_append, cmd_append
        .quad   n_rm, cmd_rm
        .quad   n_rmdir, cmd_rmdir
        .quad   n_mkdir, cmd_mkdir
        .quad   n_mv, cmd_mv
        .quad   n_chmod, cmd_chmod
        .quad   n_cd, cmd_cd
        .quad   n_pwd, cmd_pwd
        .quad   n_df, cmd_df
        .quad   n_clock, cmd_clock
        .quad   n_fsck, cmd_fsck
        .quad   n_mkfs, cmd_mkfs
        .quad   n_info, cmd_info
        .quad   n_i, cmd_info
        .quad   n_quit, cmd_quit
        .quad   n_qq, cmd_quit
        .quad   0
n_help: .string "help"
n_q:    .string "?"
n_dump: .string "dump"
n_d:    .string "d"
n_poke: .string "poke"
n_p:    .string "p"
n_read: .string "read"
n_r:    .string "r"
n_write: .string "write"
n_w:    .string "w"
n_run:  .string "run"
n_go:   .string "go"
n_g:    .string "g"
n_ls:   .string "ls"
n_cat:  .string "cat"
n_save: .string "save"
n_append: .string "append"
n_rm:   .string "rm"
n_rmdir: .string "rmdir"
n_mkdir: .string "mkdir"
n_mv:   .string "mv"
n_chmod: .string "chmod"
n_cd:   .string "cd"
n_pwd:  .string "pwd"
n_df:   .string "df"
n_fsck: .string "fsck"
n_clock: .string "clock"
n_mkfs: .string "mkfs"
n_info: .string "info"
n_i:    .string "i"
n_quit: .string "quit"
n_qq:   .string "q"

chmod_modes:                            ; text, flags to set, flags to clear
        .quad   s_px, FSF_EXEC, 0
        .quad   s_mx, 0, FSF_EXEC
        .quad   s_pw, 0, FSF_RO
        .quad   s_mw, FSF_RO, 0
        .quad   0

saved_sp: .quad 0
argc_var: .quad 0
args:     .space 128                    ; ARGS_MAX pointers
line:     .space 128                    ; LINE_MAX characters and the NUL
