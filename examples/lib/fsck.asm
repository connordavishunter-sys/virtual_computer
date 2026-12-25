; fsck.asm - check a VCFS v2 disk. Include it after lib/fs.asm (whose macros and routines it uses);
; only the monitor does, since Forth has no use for it.
;
; fs_fsck: r1 = a report routine, r2 = where the bitmap goes, r3 = the end of the RAM it may use.
; It reads the whole tree and calls the report routine once for each problem:
;       r1 = FSK_* code, r2 = a sector (the directory, or what the code names), r3 = the directory
;       entry concerned (in FS_DIR, so it is good until the routine returns) or 0, r4 = a number
; The report routine may use r1-r9 and must keep r10-r13. It finds the same problems as the host's
; `vcomp fs check` (src/fs.rs, fsck) except that nothing is repaired: use the host for that.
; Returns r1 = status, r2 = files, r3 = directories, r4 = problems found.
;
; The bitmap is one bit per sector, so it needs total/8 bytes; the queue of directories still to read
; follows it, 16 bytes each. If they do not fit below r3 the status is FSE_NORAM.

        .equ    FSE_NORAM, 17           ; not enough RAM for the bitmap and the queue

        .equ    FSK_FAT, 1              ; r2 = a FAT entry that should be reserved but is not
        .equ    FSK_STALE, 2            ; r2 = a directory whose .. names the wrong parent (a crash)
        .equ    FSK_NODOT, 3            ; r2 = a directory with no ..
        .equ    FSK_NAME, 4             ; a bad name in directory r2: entry r3
        .equ    FSK_TWICE, 5            ; a name twice in directory r2
        .equ    FSK_FLAGS, 6            ; bad flags
        .equ    FSK_CHAIN, 7            ; a chain that loops, leaves the disk or crosses a free or reserved sector
        .equ    FSK_SHORT, 8            ; a chain shorter than its size
        .equ    FSK_SHARED, 9           ; sectors that another entry owns (a crash)
        .equ    FSK_SLACK, 10           ; r4 sectors more than the size needs (a crash)
        .equ    FSK_LEAK, 11            ; r4 sectors in use that nothing reaches, the first being r2 (a crash)
        .equ    FSK_DEEP, 12            ; directory r2 is nested too deep

        .text

; fk_test: r1 = a sector. r1 = 1 if its bit is set. Clobbers r1-r4.
fk_test:
        ldv     r2, fk_bm
        mov     r3, r1
        shri    r3, 3
        add     r2, r3
        ld8     r2, [r2]
        andi    r1, 7
        shr     r2, r1
        andi    r2, 1
        mov     r1, r2
        ret

; fk_mark: r1 = a sector. Set its bit. Clobbers r1-r4.
fk_mark:
        ldv     r2, fk_bm
        mov     r3, r1
        shri    r3, 3
        add     r2, r3
        ld8     r3, [r2]
        andi    r1, 7
        li      r4, 1
        shl     r4, r1
        or      r3, r4
        st8     [r2], r3
        ret

; fk_step: r1 = a sector of a chain. r1 = the next one, 0 at the end of the chain, -1 if the chain is bad.
fk_step:
        enter
        call    fs_fat_get
        cmpi    r1, FAT_END
        beq     fk_step_end
        cmpi    r1, FAT_FREE
        beq     fk_step_bad
        cmpi    r1, FAT_RESERVED
        beq     fk_step_bad
        ldv     r2, fs_f
        cmp     r2, r1
        bgeu    fk_step_bad
        ldv     r2, fs_total
        cmp     r1, r2
        bgeu    fk_step_bad
        leave
fk_step_end:
        li      r1, 0
        leave
fk_step_bad:
        li      r1, -1
        leave

; fk_len: r1 = the first sector of a chain. r1 = its length, or -1 if it is not a good chain.
fk_len:
        enter
        push2   r10, r11
        push    r12
        mov     r10, r1
        li      r11, 0
        ldv     r12, fs_total
fk_len_loop:
        ldv     r2, fs_f
        cmp     r2, r10
        bgeu    fk_len_bad              ; in the FAT or before it
        cmp     r10, r12
        bgeu    fk_len_bad              ; off the disk
        addi    r11, 1
        cmp     r12, r11
        bltu    fk_len_bad              ; longer than the disk: it loops
        mov     r1, r10
        call    fk_step
        cmpi    r1, -1
        beq     fk_len_bad
        cmpi    r1, 0
        beq     fk_len_done
        mov     r10, r1
        jmp     fk_len_loop
fk_len_done:
        mov     r1, r11
        jmp     fk_len_out
fk_len_bad:
        li      r1, -1
fk_len_out:
        pop     r12
        pop2    r10, r11
        leave

; fk_any: r1 = the first sector of a (good) chain, r2 = n. r1 = 1 if any of its first n sectors is marked.
fk_any:
        enter
        push2   r10, r11
        push    r12
        mov     r10, r1
        mov     r11, r2
        li      r12, 0
fk_any_loop:
        cmpi    r11, 0
        beq     fk_any_done
        mov     r1, r10
        call    fk_test
        cmpi    r1, 0
        beq     fk_any_next
        li      r12, 1
fk_any_next:
        mov     r1, r10
        call    fk_step
        mov     r10, r1
        addi    r11, -1
        jmp     fk_any_loop
fk_any_done:
        mov     r1, r12
        pop     r12
        pop2    r10, r11
        leave

; fk_markn: r1 = the first sector of a (good) chain, r2 = n. Mark its first n sectors.
fk_markn:
        enter
        push2   r10, r11
        mov     r10, r1
        mov     r11, r2
fk_markn_loop:
        cmpi    r11, 0
        beq     fk_markn_done
        mov     r1, r10
        call    fk_mark
        mov     r1, r10
        call    fk_step
        mov     r10, r1
        addi    r11, -1
        jmp     fk_markn_loop
fk_markn_done:
        pop2    r10, r11
        leave

; fk_report: r1-r4 as the report routine takes them. Count the problem and report it.
fk_report:
        enter
        ldv     r5, fk_found
        addi    r5, 1
        stv     fk_found, r5
        ldv     r5, fk_hook
        callr   r5
        leave

; fk_enqueue: r1 = a directory's first sector, r2 = its parent, r3 = its depth. Read it later.
fk_enqueue:
        ldv     r4, fk_qn
        mov     r5, r4
        shli    r5, 4
        ldv     r6, fk_q
        add     r5, r6
        mov     r6, r5
        addi    r6, 16
        ldv     r7, fk_limit
        cmp     r7, r6
        bltu    fk_enq_full
        st32    [r5], r1
        st32    [r5 + 4], r2
        st64    [r5 + 8], r3
        addi    r4, 1
        stv     fk_qn, r4
        ret
fk_enq_full:
        fs_raise FSE_NORAM

; fk_dup: r1 = a directory's first sector, r2 = the sector and r3 = the slot of an entry in it, r4 = its
; name. r1 = 1 if an entry before it has the same name. Uses FS_IO.
fk_dup:
        enter
        push2   r10, r11
        push2   r12, r13
        mov     r10, r1
        mov     r11, r2
        mov     r12, r3
        mov     r13, r4
fk_dup_sec:
        mov     r1, r10
        li      r2, FS_IO
        call    fs_rd
        li      r6, 8                   ; the slots to look at in this sector
        cmp     r10, r11
        bne     fk_dup_all
        mov     r6, r12                 ; in the entry's own sector, only those before it
fk_dup_all:
        li      r7, 0
fk_dup_slot:
        cmp     r7, r6
        bgeu    fk_dup_nextsec
        mov     r8, r7
        shli    r8, 6
        addi    r8, FS_IO
        ld8     r1, [r8]
        cmpi    r1, 0
        beq     fk_dup_skip
        mov     r1, r8
        mov     r2, r13
        call    fs_streq
        cmpi    r1, 0
        bne     fk_dup_yes
fk_dup_skip:
        addi    r7, 1
        jmp     fk_dup_slot
fk_dup_nextsec:
        cmp     r10, r11
        beq     fk_dup_no
        mov     r1, r10
        call    fs_next
        mov     r10, r1
        cmpi    r10, 0
        beq     fk_dup_no
        jmp     fk_dup_sec
fk_dup_yes:
        li      r1, 1
        jmp     fk_dup_out
fk_dup_no:
        li      r1, 0
fk_dup_out:
        pop2    r12, r13
        pop2    r10, r11
        leave

; fk_dir: r1 = a directory's first sector, r2 = its parent, r3 = its depth. Check its .. and every entry,
; marking what the entries own and queueing the directories among them.
fk_dir:
        enter
        push2   r10, r11
        push2   r12, r13
        mov     r10, r1
        mov     r11, r2
        mov     r12, r3
        li      r5, FS_WALK_MAX
        cmp     r5, r12
        bgeu    fk_dir_depth_ok
        li      r1, FSK_DEEP
        mov     r2, r10
        li      r3, 0
        li      r4, 0
        call    fk_report
        jmp     fk_dir_out
fk_dir_depth_ok:
        mov     r1, r10
        li      r2, FS_IO
        call    fs_rd
        li      r1, FS_IO
        ld8     r2, [r1]
        cmpi    r2, '.'
        bne     fk_dir_nodot
        ld8     r2, [r1 + 1]
        cmpi    r2, '.'
        bne     fk_dir_nodot
        ld8     r2, [r1 + 2]
        cmpi    r2, 0
        bne     fk_dir_nodot
        ld8     r2, [r1 + FSX_FLAGS]
        andi    r2, FSF_DIR
        beq     fk_dir_nodot
        ld32    r2, [r1 + FSX_FIRST]
        cmp     r2, r11
        beq     fk_dir_dotted
        li      r1, FSK_STALE
        jmp     fk_dir_dotreport
fk_dir_nodot:
        li      r1, FSK_NODOT
fk_dir_dotreport:
        mov     r2, r10
        li      r3, 0
        li      r4, 0
        call    fk_report
fk_dir_dotted:
        mov     r1, r10
        call    fs_dir_open
fk_dir_loop:
        call    fs_dir_next
        cmpi    r1, 0
        beq     fk_dir_out
        mov     r13, r1                 ; r13 = the entry, in FS_DIR
        ld8     r2, [r13]
        cmpi    r2, 0
        beq     fk_dir_loop
        mov     r1, r13
        call    fs_valid_name
        cmpi    r1, 0
        bne     fk_dir_named
        li      r1, FSK_NAME
        jmp     fk_dir_bad
fk_dir_named:
        mov     r1, r10
        ldv     r2, fs_it_sec
        ldv     r3, fs_it_idx
        addi    r3, -1
        mov     r4, r13
        call    fk_dup
        cmpi    r1, 0
        beq     fk_dir_unique
        li      r1, FSK_TWICE
        jmp     fk_dir_bad
fk_dir_unique:
        ld8     r2, [r13 + FSX_FLAGS]
        andi    r2, -8
        beq     fk_dir_flagsok
        li      r1, FSK_FLAGS
        jmp     fk_dir_bad
fk_dir_flagsok:
        ld32    r1, [r13 + FSX_FIRST]
        stv     fk_first, r1
        ld8     r2, [r13 + FSX_FLAGS]
        andi    r2, FSF_DIR
        bne     fk_dir_isdir
        ld64    r5, [r13 + FSX_SIZE]    ; a file: it needs ceil(size / 512) sectors
        addi    r5, 511
        shri    r5, 9
        stv     fk_need, r5
        cmpi    r5, 0
        bne     fk_dir_chain
        cmpi    r1, 0
        bne     fk_dir_badchain         ; an empty file with a chain
        li      r6, 0                   ; an empty file with none: nothing to own
        stv     fk_len_v, r6
        jmp     fk_dir_good
fk_dir_isdir:
        cmpi    r1, 0
        beq     fk_dir_badchain         ; a directory with no sectors
fk_dir_chain:
        ldv     r1, fk_first
        call    fk_len
        cmpi    r1, -1
        beq     fk_dir_badchain
        stv     fk_len_v, r1
        ld8     r2, [r13 + FSX_FLAGS]
        andi    r2, FSF_DIR
        beq     fk_dir_sized
        stv     fk_need, r1             ; a directory owns its whole chain
fk_dir_sized:
        ldv     r2, fk_need
        cmp     r1, r2
        bltu    fk_dir_short
        ldv     r1, fk_first
        ldv     r2, fk_need
        call    fk_any
        cmpi    r1, 0
        beq     fk_dir_good
        li      r1, FSK_SHARED
        jmp     fk_dir_bad
fk_dir_short:
        li      r1, FSK_SHORT
        jmp     fk_dir_bad
fk_dir_badchain:
        li      r1, FSK_CHAIN
fk_dir_bad:
        mov     r2, r10
        mov     r3, r13
        li      r4, 0
        call    fk_report
        jmp     fk_dir_loop
fk_dir_good:
        ldv     r1, fk_first
        ldv     r2, fk_need
        call    fk_markn
        ld8     r2, [r13 + FSX_FLAGS]
        andi    r2, FSF_DIR
        bne     fk_dir_adddir
        ldv     r1, fk_files
        addi    r1, 1
        stv     fk_files, r1
        jmp     fk_dir_slack
fk_dir_adddir:
        ldv     r1, fk_dirs
        addi    r1, 1
        stv     fk_dirs, r1
fk_dir_slack:
        ldv     r4, fk_len_v
        ldv     r5, fk_need
        sub     r4, r5
        beq     fk_dir_nextone
        li      r1, FSK_SLACK
        mov     r2, r10
        mov     r3, r13
        call    fk_report
fk_dir_nextone:
        ld8     r2, [r13 + FSX_FLAGS]
        andi    r2, FSF_DIR
        beq     fk_dir_loop
        ld32    r1, [r13 + FSX_FIRST]
        mov     r2, r10
        mov     r3, r12
        addi    r3, 1
        call    fk_enqueue
        jmp     fk_dir_loop
fk_dir_out:
        pop2    r12, r13
        pop2    r10, r11
        leave

fs_fsck:
        fs_pro
        stv     fk_hook, r1
        stv     fk_bm, r2
        stv     fk_limit, r3
        stv     fk_found, r0
        stv     fk_files, r0
        stv     fk_qn, r0
        stv     fk_qi, r0
        li      r1, 1
        stv     fk_dirs, r1             ; the root
        ldv     r4, fs_total
        addi    r4, 63
        shri    r4, 6
        shli    r4, 3                   ; the bitmap's size: whole 8-byte words
        stv     fk_bm8, r4
        ldv     r2, fk_bm
        add     r4, r2
        stv     fk_q, r4
        addi    r4, 16
        ldv     r3, fk_limit
        cmp     r3, r4
        bltu    fk_noram
        ldv     r1, fk_bm
        ldv     r2, fk_bm8
        call    fs_zero
        li      r10, 0
fk_res:
        ldv     r1, fs_f
        cmp     r1, r10
        bltu    fk_res_done
        mov     r1, r10
        call    fk_mark
        mov     r1, r10
        call    fs_fat_get
        cmpi    r1, FAT_RESERVED
        beq     fk_res_next
        li      r1, FSK_FAT
        mov     r2, r10
        li      r3, 0
        li      r4, 0
        call    fk_report
fk_res_next:
        addi    r10, 1
        jmp     fk_res
fk_res_done:
        ldv     r1, fs_root
        call    fk_len
        cmpi    r1, -1
        beq     fk_rootbad
        mov     r2, r1
        ldv     r1, fs_root
        call    fk_markn
        ldv     r1, fs_root
        ldv     r2, fs_root
        li      r3, 0
        call    fk_enqueue
fk_queue:
        ldv     r1, fk_qi
        ldv     r2, fk_qn
        cmp     r1, r2
        bgeu    fk_queue_done
        shli    r1, 4
        ldv     r2, fk_q
        add     r1, r2
        ld32    r10, [r1]
        ld32    r11, [r1 + 4]
        ld64    r12, [r1 + 8]
        ldv     r1, fk_qi
        addi    r1, 1
        stv     fk_qi, r1
        mov     r1, r10
        mov     r2, r11
        mov     r3, r12
        call    fk_dir
        jmp     fk_queue
fk_queue_done:
        li      r10, 0                  ; r10 = leaked sectors, r11 = the first of them
        li      r11, 0
        ldv     r12, fs_f
        addi    r12, 1
fk_leak:
        ldv     r1, fs_total
        cmp     r12, r1
        bgeu    fk_leak_done
        mov     r1, r12
        call    fs_fat_get
        cmpi    r1, 0
        beq     fk_leak_next            ; free
        mov     r1, r12
        call    fk_test
        cmpi    r1, 0
        bne     fk_leak_next            ; reached
        cmpi    r10, 0
        bne     fk_leak_count
        mov     r11, r12
fk_leak_count:
        addi    r10, 1
fk_leak_next:
        addi    r12, 1
        jmp     fk_leak
fk_leak_done:
        cmpi    r10, 0
        beq     fk_end
        li      r1, FSK_LEAK
        mov     r2, r11
        li      r3, 0
        mov     r4, r10
        call    fk_report
fk_end:
        ldv     r2, fk_files
        ldv     r3, fk_dirs
        ldv     r4, fk_found
        li      r1, FSE_OK
        pop2    r12, r13
        pop2    r10, r11
        leave
fk_noram:
        fs_raise FSE_NORAM
fk_rootbad:
        fs_raise FSE_DAMAGED

        .data
fk_hook:        .quad 0
fk_bm:          .quad 0                 ; the bitmap
fk_bm8:         .quad 0                 ; its size in bytes
fk_q:           .quad 0                 ; the queue of directories to read
fk_qn:          .quad 0                 ; entries in it
fk_qi:          .quad 0                 ; entries read so far
fk_limit:       .quad 0
fk_found:       .quad 0                 ; problems, files, directories
fk_files:       .quad 0
fk_dirs:        .quad 0
fk_first:       .quad 0                 ; the entry being examined: its first sector, the sectors it owns, its chain's length
fk_need:        .quad 0
fk_len_v:       .quad 0
