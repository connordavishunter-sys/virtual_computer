; fs.asm - the guest side of VCFS v2, the file system described in src/fs.rs and docs/vcfs2.md.
; It must agree with the host byte for byte: tests/fs.rs runs the same operations on both and
; requires identical disks.
;
; Needs lib/macros.asm (enter, leave, push2, pop2, ldv, stv) included before it, and lib/disk.asm somewhere.
;
; Every PUBLIC routine (fs_mount ... fs_df below) takes its arguments in r1.., returns a status in r1
; (FSE_OK = 0) and may use r1-r9. It keeps r10-r13 when it succeeds; after a nonzero status they are
; lost, and so is anything else it was doing: the caller reports the error and starts over. They never
; print. Errors are thrown straight back to the caller of the public routine (fs_throw), so the code
; underneath never has to pass statuses around. Call fs_mount before the others, and again before each
; command so that none works on stale data. The file system has no working copy of anything in RAM
; besides one sector of the FAT, one directory sector and some scratch, all in the buffers below.
;
; Paths use / and may contain . and ..; a path that does not start with / begins at fs_cwd (a
; directory's first sector; 0 means the root). A directory entry is 64 bytes: see FSX_* below.

; Buffers live at fixed RAM addresses below the programs' load address (0x8000), not in the image.
        .equ    FS_SB, 0x7000           ; the superblock, while mounting and formatting (512 bytes)
        .equ    FS_FAT, 0x7200          ; one sector of the FAT (512 bytes)
        .equ    FS_DIR, 0x7400          ; the directory sector being read (512 bytes)
        .equ    FS_IO, 0x7600           ; scratch sector (512 bytes)
        .equ    FS_ENT, 0x7800          ; the entry fs_stat / fs_open found (64 bytes)
        .equ    FS_ENT2, 0x7840         ; the entry being moved (64 bytes)
        .equ    FS_NAME, 0x7880         ; the last component of the path just resolved (32 bytes)
        .equ    FS_PATH, 0x78c0         ; where fs_pwd builds a path: 256 bytes, then a NUL at FS_PATH_END
        .equ    FS_PATH_END, 0x79c0

        .equ    FS_MAGIC, 0x0200000053464356    ; "VCFS", 0, 0, 0, 2
        .equ    FS_MAGIC1, 0x0100000053464356   ; the old version 1
        .equ    FS_MAX_SECTORS, 0xFFFFFFFD
        .equ    FS_WALK_MAX, 64         ; longest walk up or down the tree
        .equ    FS_PATH_MAX, 256

; FAT entries
        .equ    FAT_FREE, 0
        .equ    FAT_RESERVED, 0xFFFFFFFE
        .equ    FAT_END, 0xFFFFFFFF

; a directory entry: name (32 bytes, NUL-terminated) at 0
        .equ    FSX_FIRST, 32           ; u32
        .equ    FSX_FLAGS, 36           ; u8
        .equ    FSX_SIZE, 40            ; u64
        .equ    FSX_MTIME, 48           ; u64
        .equ    FSX_CTIME, 56           ; u64
        .equ    FSF_DIR, 1
        .equ    FSF_EXEC, 2
        .equ    FSF_RO, 4

        .equ    FSE_OK, 0
        .equ    FSE_DISK, 1             ; no disk, or the disk failed
        .equ    FSE_NOFS, 2             ; no file system (never formatted)
        .equ    FSE_DAMAGED, 3          ; something on the disk makes no sense
        .equ    FSE_NOFILE, 4           ; no such file or directory
        .equ    FSE_FULL, 5             ; not enough free sectors
        .equ    FSE_NAME, 6             ; not a valid file name
        .equ    FSE_SIZE, 7             ; the disk is too small
        .equ    FSE_OLD, 8              ; a version 1 disk
        .equ    FSE_EXISTS, 9
        .equ    FSE_NOTDIR, 10
        .equ    FSE_ISDIR, 11
        .equ    FSE_NOTEMPTY, 12
        .equ    FSE_RO, 13              ; read-only
        .equ    FSE_PATH, 14            ; a bad path (too long, no name, ...)
        .equ    FSE_SELF, 15            ; moving a directory into itself
        .equ    FSE_NOEXEC, 16          ; not executable (for the caller to use: nothing here raises it)

; ---- macros (ldv and stv are in lib/macros.asm; r9 is the scratch register of stv and fs_begin)
; fs_begin: the first thing in every public routine; remembers where fs_throw returns to
        .macro  fs_begin
        li      r9, fs_jmp
        st64    [r9], sp
        st64    [r9 + 8], lr
        .endm
; fs_raise code: return FSE_* from the public routine that is running
        .macro  fs_raise code
        li      r1, \code
        jmp     fs_throw
        .endm
; fs_pro / fs_epi: save and restore r10-r13 in a public routine; fs_epi returns FSE_OK
        .macro  fs_pro
        fs_begin
        enter
        push2   r10, r11
        push2   r12, r13
        .endm
        .macro  fs_epi
        li      r1, FSE_OK
        pop2    r12, r13
        pop2    r10, r11
        leave
        .endm

        .text

; ================================================================ errors and sectors

; fs_throw: r1 = FSE_*. Return it from the public routine that is running.
fs_throw:
        li      r2, fs_jmp
        ld64    sp, [r2]
        ld64    lr, [r2 + 8]
        ret

fs_diskerr:
        li      r1, FSE_DISK
        jmp     fs_throw

; fs_rd: r1 = sector, r2 = RAM address. Read it. Clobbers r1-r5.  fs_wr: the same, writing.
fs_rd:
        enter
        li      r3, 1
        call    disk_read
        cmpi    r1, DISK_OK
        bne     fs_diskerr
        leave
fs_wr:
        enter
        li      r3, 1
        call    disk_write
        cmpi    r1, DISK_OK
        bne     fs_diskerr
        leave

; fs_now: the time in r1 (Unix seconds), or fs_fixed_time if that is not 0 (tests set it).
fs_now:
        li      r1, fs_fixed_time
        ld64    r1, [r1]
        cmpi    r1, 0
        bne     fs_fnow_done
        time    r1
fs_fnow_done:
        ret

; ================================================================ small string and memory helpers

; fs_streq: r1, r2 = two strings. r1 = 1 if equal, else 0. Clobbers r1-r4.
fs_streq:
        ld8     r3, [r1]
        ld8     r4, [r2]
        cmp     r3, r4
        bne     fs_sq_no
        cmpi    r3, 0
        beq     fs_sq_yes
        addi    r1, 1
        addi    r2, 1
        jmp     fs_streq
fs_sq_yes:
        li      r1, 1
        ret
fs_sq_no:
        li      r1, 0
        ret

; fs_copy64: r1 = destination, r2 = source: copy one 64-byte entry. Clobbers r3.
fs_copy64:
        ld64    r3, [r2]
        st64    [r1], r3
        ld64    r3, [r2 + 8]
        st64    [r1 + 8], r3
        ld64    r3, [r2 + 16]
        st64    [r1 + 16], r3
        ld64    r3, [r2 + 24]
        st64    [r1 + 24], r3
        ld64    r3, [r2 + 32]
        st64    [r1 + 32], r3
        ld64    r3, [r2 + 40]
        st64    [r1 + 40], r3
        ld64    r3, [r2 + 48]
        st64    [r1 + 48], r3
        ld64    r3, [r2 + 56]
        st64    [r1 + 56], r3
        ret

; fs_copy: r1 = destination, r2 = source, r3 = byte count. Clobbers r1-r4.
fs_copy:
        cmpi    r3, 0
        beq     fs_cp_done
        ld8     r4, [r2]
        st8     [r1], r4
        addi    r1, 1
        addi    r2, 1
        addi    r3, -1
        jmp     fs_copy
fs_cp_done:
        ret

; fs_zero: zero r2 bytes (a multiple of 8) at r1.  fs_zerob: any number of bytes. Clobber r1, r2.
fs_zero:
        cmpi    r2, 0
        beq     fs_fz_done
        st64    [r1], r0
        addi    r1, 8
        addi    r2, -8
        jmp     fs_zero
fs_fz_done:
        ret
fs_zerob:
        cmpi    r2, 0
        beq     fs_fzb_done
        st8     [r1], r0
        addi    r1, 1
        addi    r2, -1
        jmp     fs_zerob
fs_fzb_done:
        ret

; fs_valid_name: r1 = name. Returns 1 in r1 if it is a valid file name, else 0.
fs_valid_name:
        ld8     r2, [r1]
        mov     r3, r2
        ori     r3, 32                  ; fold to lower case
        addi    r3, -97
        cmpi    r3, 26
        bltu    fs_fvn_start               ; starts with a letter
        cmpi    r2, '_'
        bne     fs_fvn_bad
fs_fvn_start:
        li      r4, 0                   ; length so far
fs_fvn_loop:
        ld8     r2, [r1]
        cmpi    r2, 0
        beq     fs_fvn_end
        mov     r3, r2
        ori     r3, 32
        addi    r3, -97
        cmpi    r3, 26
        bltu    fs_fvn_ok                  ; a letter
        mov     r3, r2
        addi    r3, -48
        cmpi    r3, 10
        bltu    fs_fvn_ok                  ; a digit
        cmpi    r2, '.'
        beq     fs_fvn_ok
        cmpi    r2, '_'
        beq     fs_fvn_ok
        cmpi    r2, '-'
        bne     fs_fvn_bad
fs_fvn_ok:
        addi    r1, 1
        addi    r4, 1
        jmp     fs_fvn_loop
fs_fvn_end:
        cmpi    r4, 32
        bgeu    fs_fvn_bad                 ; longer than 31
        li      r1, 1
        ret
fs_fvn_bad:
        li      r1, 0
        ret

; fs_check_leaf: throw FSE_NAME unless the last component of the path just resolved is a valid name.
fs_check_leaf:
        enter
        ldv     r1, fs_fr_long
        cmpi    r1, 0
        bne     fs_fcl_bad
        li      r1, FS_NAME
        call    fs_valid_name
        cmpi    r1, 0
        beq     fs_fcl_bad
        leave
fs_fcl_bad:
        fs_raise FSE_NAME

; ================================================================ the FAT

; fs_fatsec: r1 = a FAT sector (1..f): make FS_FAT hold it. Clobbers r1-r6.
fs_fatsec:
        ldv     r2, fs_fv_fatcur
        cmp     r1, r2
        bne     fs_ffs_load
        ret
fs_ffs_load:
        enter
        mov     r6, r1
        li      r2, FS_FAT
        call    fs_rd
        stv     fs_fv_fatcur, r6
        leave

; fs_fat_get: r1 = a sector number. Returns its FAT entry in r1. Clobbers r1-r7.
fs_fat_get:
        enter
        mov     r7, r1
        shri    r1, 7
        addi    r1, 1
        call    fs_fatsec
        mov     r1, r7
        andi    r1, 127
        shli    r1, 2
        addi    r1, FS_FAT
        ld32    r1, [r1]
        leave

; fs_fat_set: r1 = a sector number, r2 = the new entry. Written through to the disk at once.
fs_fat_set:
        enter
        mov     r7, r1
        mov     r8, r2
        shri    r1, 7
        addi    r1, 1
        call    fs_fatsec
        mov     r1, r7
        andi    r1, 127
        shli    r1, 2
        addi    r1, FS_FAT
        st32    [r1], r8
        ldv     r1, fs_fv_fatcur
        li      r2, FS_FAT
        call    fs_wr
        leave

; fs_ok_sector: r1 = a sector number. Throws FSE_DAMAGED unless it is in the data area.
fs_ok_sector:
        ldv     r2, fs_f
        cmp     r2, r1
        bgeu    fs_fos_bad                 ; r1 <= f
        ldv     r2, fs_total
        cmp     r1, r2
        bgeu    fs_fos_bad
        ret
fs_fos_bad:
        fs_raise FSE_DAMAGED

; fs_next: r1 = a sector of a chain. Returns the next one in r1, or 0 at the end.
fs_next:
        enter
        call    fs_fat_get
        cmpi    r1, FAT_END
        beq     fs_fn_end
        cmpi    r1, FAT_FREE
        beq     fs_fn_bad
        cmpi    r1, FAT_RESERVED
        beq     fs_fn_bad
        call    fs_ok_sector
        leave
fs_fn_end:
        li      r1, 0
        leave
fs_fn_bad:
        fs_raise FSE_DAMAGED

; fs_free_count: r1 = n. The number of free sectors, counting no further than n unless n is 0.
fs_free_count:
        enter
        push2   r10, r11
        push2   r12, r13
        mov     r10, r1                 ; r10 = stop at this many (0 = count them all)
        li      r11, 0                  ; r11 = count
        li      r12, 1                  ; r12 = FAT sector
        ldv     r13, fs_f
fs_fc_sec:
        cmp     r13, r12
        bltu    fs_fc_done                 ; past the last FAT sector
        mov     r1, r12
        call    fs_fatsec
        li      r2, FS_FAT
        li      r3, 128
fs_fc_ent:
        ld32    r4, [r2]
        cmpi    r4, 0
        bne     fs_fc_used
        addi    r11, 1
fs_fc_used:
        addi    r2, 4
        addi    r3, -1
        bne     fs_fc_ent
        cmpi    r10, 0
        beq     fs_fc_next
        cmp     r11, r10
        bgeu    fs_fc_done
fs_fc_next:
        addi    r12, 1
        jmp     fs_fc_sec
fs_fc_done:
        mov     r1, r11
        pop2    r12, r13
        pop2    r10, r11
        leave

; fs_free_atleast: r1 = n. Returns 1 in r1 if at least n sectors are free, else 0.
fs_free_atleast:
        enter
        cmpi    r1, 0
        beq     fs_fal_yes
        push    r1
        call    fs_free_count
        pop     r2
        cmp     r1, r2
        bltu    fs_fal_no
fs_fal_yes:
        li      r1, 1
        leave
fs_fal_no:
        li      r1, 0
        leave

; fs_alloc: r1 = a sector to start at. Returns the lowest free sector at or after it, or throws FSE_FULL.
fs_alloc:
        enter
        push2   r10, r11
        mov     r10, r1
        ldv     r11, fs_total
fs_fal2_loop:
        cmp     r10, r11
        bgeu    fs_fal2_full
        mov     r1, r10
        shri    r1, 7
        addi    r1, 1
        call    fs_fatsec
        mov     r2, r10
        andi    r2, 127
        shli    r2, 2
        addi    r2, FS_FAT
        ld32    r3, [r2]
        cmpi    r3, 0
        beq     fs_fal2_found
        addi    r10, 1
        jmp     fs_fal2_loop
fs_fal2_found:
        mov     r1, r10
        pop2    r10, r11
        leave
fs_fal2_full:
        fs_raise FSE_FULL

; fs_free_chain: r1 = the first sector of a chain (0 = none). Mark all its sectors free.
fs_free_chain:
        enter
        push2   r10, r11
        mov     r10, r1
        ldv     r11, fs_total           ; no chain is longer than the disk
fs_ffc_loop:
        cmpi    r10, 0
        beq     fs_ffc_done
        cmpi    r11, 0
        beq     fs_ffc_bad
        addi    r11, -1
        mov     r1, r10
        call    fs_ok_sector
        mov     r1, r10
        call    fs_next
        push    r1
        mov     r1, r10
        li      r2, FAT_FREE
        call    fs_fat_set
        pop     r10
        jmp     fs_ffc_loop
fs_ffc_done:
        pop2    r10, r11
        leave
fs_ffc_bad:
        fs_raise FSE_DAMAGED

; fs_chain_len: r1 = the first sector of a chain (0 = none). Returns its length in r1 and sets fs_fa_last
; to its last sector (0 if none).
fs_chain_len:
        enter
        push2   r10, r11
        mov     r10, r1
        li      r11, 0
        stv     fs_fa_last, r0
fs_fcl2_loop:
        cmpi    r10, 0
        beq     fs_fcl2_done
        addi    r11, 1
        ldv     r2, fs_total
        cmp     r2, r11
        bltu    fs_fcl2_bad                ; longer than the disk: a loop
        mov     r1, r10
        call    fs_ok_sector
        stv     fs_fa_last, r10
        mov     r1, r10
        call    fs_next
        mov     r10, r1
        jmp     fs_fcl2_loop
fs_fcl2_done:
        mov     r1, r11
        pop2    r10, r11
        leave
fs_fcl2_bad:
        fs_raise FSE_DAMAGED

; ================================================================ directories

; fs_dir_open: r1 = a directory's first sector. Start reading its slots (not the .. entry).
fs_dir_open:
        enter
        call    fs_ok_sector
        stv     fs_it_first, r1
        stv     fs_it_sec, r1
        stv     fs_it_n, r0
        li      r2, 1
        stv     fs_it_idx, r2
        li      r2, FS_DIR
        call    fs_rd
        leave

; fs_dir_next: returns the address in FS_DIR of the next slot (free or not), or 0 at the end. The slot
; is at (fs_it_sec, fs_it_idx - 1) on the disk.
fs_dir_next:
        enter
        ldv     r2, fs_it_idx
        cmpi    r2, 8
        bltu    fs_fdn_have
        ldv     r1, fs_it_sec
        call    fs_next
        cmpi    r1, 0
        beq     fs_fdn_end
        stv     fs_it_sec, r1
        mov     r6, r1
        ldv     r2, fs_it_n
        addi    r2, 1
        stv     fs_it_n, r2
        ldv     r3, fs_total
        cmp     r3, r2
        bltu    fs_fdn_loop                ; more sectors than the disk has: a loop
        mov     r1, r6
        li      r2, FS_DIR
        call    fs_rd
        li      r2, 0
fs_fdn_have:
        mov     r1, r2
        addi    r1, 1
        stv     fs_it_idx, r1
        shli    r2, 6
        addi    r2, FS_DIR
        mov     r1, r2
        leave
fs_fdn_end:
        li      r1, 0
        leave
fs_fdn_loop:
        fs_raise FSE_DAMAGED

; fs_put_entry: r1 = a directory sector, r2 = the slot in it, r3 = a 64-byte entry to put there (0 = clear it).
fs_put_entry:
        enter
        push2   r10, r11
        push    r12
        mov     r10, r2
        mov     r11, r3
        mov     r12, r1
        li      r2, FS_IO
        call    fs_rd
        shli    r10, 6
        addi    r10, FS_IO
        mov     r1, r10
        cmpi    r11, 0
        beq     fs_fpe_zero
        mov     r2, r11
        call    fs_copy64
        jmp     fs_fpe_write
fs_fpe_zero:
        li      r2, 64
        call    fs_zero
fs_fpe_write:
        mov     r1, r12
        li      r2, FS_IO
        call    fs_wr
        pop     r12
        pop2    r10, r11
        leave

; fs_lookup: r1 = a directory's first sector, r2 = a name. Returns r1 = 1 and the entry in FS_ENT (its
; place in fs_fe_sec / fs_fe_idx), or r1 = 0.
fs_lookup:
        enter
        push2   r10, r11
        mov     r10, r2
        call    fs_dir_open
fs_fl_loop:
        call    fs_dir_next
        cmpi    r1, 0
        beq     fs_fl_none
        mov     r11, r1
        ld8     r2, [r11]
        cmpi    r2, 0
        beq     fs_fl_loop                 ; a free slot
        mov     r1, r11
        mov     r2, r10
        call    fs_streq
        cmpi    r1, 0
        beq     fs_fl_loop
        li      r1, FS_ENT
        mov     r2, r11
        call    fs_copy64
        ldv     r1, fs_it_sec
        stv     fs_fe_sec, r1
        ldv     r1, fs_it_idx
        addi    r1, -1
        stv     fs_fe_idx, r1
        li      r1, 1
        jmp     fs_fl_out
fs_fl_none:
        li      r1, 0
fs_fl_out:
        pop2    r10, r11
        leave

; fs_dotdot: r1 = a directory's first sector. Returns the directory its .. entry names.
fs_dotdot:
        enter
        call    fs_ok_sector
        li      r2, FS_IO
        call    fs_rd
        li      r1, FS_IO
        ld8     r2, [r1]
        cmpi    r2, '.'
        bne     fs_fdd_bad
        ld8     r2, [r1 + 1]
        cmpi    r2, '.'
        bne     fs_fdd_bad
        ld8     r2, [r1 + 2]
        cmpi    r2, 0
        bne     fs_fdd_bad
        ld8     r2, [r1 + FSX_FLAGS]
        andi    r2, FSF_DIR
        beq     fs_fdd_bad
        ld32    r1, [r1 + FSX_FIRST]
        call    fs_ok_sector
        leave
fs_fdd_bad:
        fs_raise FSE_DAMAGED

; fs_dir_found: r1 = a directory's first sector. Puts its entry in FS_ENT (the root's is made up), where
; it is in fs_fe_sec / fs_fe_idx (0 for the root), and the directory it is in in fs_fr_parent.
fs_dir_found:
        enter
        push2   r10, r11
        mov     r10, r1
        ldv     r2, fs_root
        cmp     r1, r2
        bne     fs_fdf_sub
        li      r1, FS_ENT
        li      r2, 64
        call    fs_zero
        li      r1, FS_ENT
        li      r2, '/'
        st8     [r1], r2
        ldv     r2, fs_root
        st32    [r1 + FSX_FIRST], r2
        li      r2, FSF_DIR
        st8     [r1 + FSX_FLAGS], r2
        stv     fs_fe_sec, r0
        stv     fs_fe_idx, r0
        ldv     r2, fs_root
        stv     fs_fr_parent, r2
        jmp     fs_fdf_out
fs_fdf_sub:
        call    fs_dotdot
        mov     r11, r1                 ; r11 = the parent
        stv     fs_fr_parent, r11
        mov     r1, r11
        call    fs_dir_open
fs_fdf_loop:
        call    fs_dir_next
        cmpi    r1, 0
        beq     fs_fdf_bad                 ; not in the directory its .. names
        ld8     r2, [r1]
        cmpi    r2, 0
        beq     fs_fdf_loop
        ld8     r2, [r1 + FSX_FLAGS]
        andi    r2, FSF_DIR
        beq     fs_fdf_loop
        ld32    r2, [r1 + FSX_FIRST]
        cmp     r2, r10
        bne     fs_fdf_loop
        mov     r2, r1
        li      r1, FS_ENT
        call    fs_copy64
        ldv     r1, fs_it_sec
        stv     fs_fe_sec, r1
        ldv     r1, fs_it_idx
        addi    r1, -1
        stv     fs_fe_idx, r1
fs_fdf_out:
        pop2    r10, r11
        leave
fs_fdf_bad:
        fs_raise FSE_DAMAGED

; fs_slot_new: r1 = a directory's first sector, r2 = the data sectors the new file will need.
; Chooses where its entry goes (fs_fn_sec, fs_fn_idx): the first free slot, or a new directory sector. Throws
; FSE_FULL unless the data and the new sector, if any, fit.
fs_slot_new:
        enter
        push2   r10, r11
        mov     r10, r2
        call    fs_dir_open
fs_fsn_loop:
        call    fs_dir_next
        cmpi    r1, 0
        beq     fs_fsn_grow
        ld8     r2, [r1]
        cmpi    r2, 0
        bne     fs_fsn_loop
        ldv     r2, fs_it_sec
        stv     fs_fn_sec, r2
        ldv     r2, fs_it_idx
        addi    r2, -1
        stv     fs_fn_idx, r2
        mov     r1, r10
        call    fs_free_atleast
        cmpi    r1, 0
        beq     fs_fsn_full
        jmp     fs_fsn_out
fs_fsn_grow:
        mov     r1, r10
        addi    r1, 1
        call    fs_free_atleast
        cmpi    r1, 0
        beq     fs_fsn_full
        ; fs_it_sec is the last sector of the directory. The new one is marked end-of-chain before it is
        ; linked in, so a stop in between leaks it and nothing worse.
        ldv     r1, fs_f
        addi    r1, 1
        call    fs_alloc
        mov     r11, r1
        li      r1, FS_IO
        li      r2, 512
        call    fs_zero
        mov     r1, r11
        li      r2, FS_IO
        call    fs_wr
        mov     r1, r11
        li      r2, FAT_END
        call    fs_fat_set
        ldv     r1, fs_it_sec
        mov     r2, r11
        call    fs_fat_set
        stv     fs_fn_sec, r11
        stv     fs_fn_idx, r0
fs_fsn_out:
        pop2    r10, r11
        leave
fs_fsn_full:
        fs_raise FSE_FULL

; ================================================================ paths

; fs_resolve: r1 = a path. Walks it the way the host does, and leaves:
;   fs_fr_found = 1: it exists; FS_ENT is its entry, fs_fe_sec / fs_fe_idx say where it is (fs_fe_sec = 0: the root)
;   fs_fr_found = 0: it does not exist; fs_fr_parent and FS_NAME are the directory and the name it would have
;   fs_fr_dot = 1: the path ended in ., .. or nothing, so it names a directory (and fs_fr_found = 1)
;   fs_fr_parent: the directory it is in
;   fs_fr_long = 1: the last name is longer than 31 characters (it is then never found)
; Throws FSE_NOFILE for a missing directory on the way, FSE_NOTDIR, FSE_PATH for a path over 256 characters.
fs_resolve:
        enter
        push2   r10, r11
        push    r12
        mov     r10, r1                 ; r10 = where we are in the path
        li      r2, 0
        mov     r3, r1
fs_fr_len:
        ld8     r4, [r3]
        cmpi    r4, 0
        beq     fs_fr_lenok
        addi    r3, 1
        addi    r2, 1
        cmpi    r2, FS_PATH_MAX + 1
        bltu    fs_fr_len
        fs_raise FSE_PATH
fs_fr_lenok:
        stv     fs_fr_long, r0
        ld8     r2, [r10]
        cmpi    r2, '/'
        bne     fs_fr_rel
        ldv     r11, fs_root
        jmp     fs_fr_comp
fs_fr_rel:
        ldv     r11, fs_cwd
        cmpi    r11, 0
        bne     fs_fr_comp
        ldv     r11, fs_root
fs_fr_comp:                                ; r11 = the directory we are in
        ld8     r2, [r10]
        cmpi    r2, '/'
        bne     fs_fr_scan
        addi    r10, 1
        jmp     fs_fr_comp
fs_fr_scan:
        cmpi    r2, 0
        beq     fs_fr_end
        li      r1, FS_NAME             ; clear the name buffer, so that what is copied from it is NUL-padded
        li      r2, 32
        call    fs_zero
        li      r3, FS_NAME             ; copy the component, keeping at most 31 characters
        li      r4, 0
        stv     fs_fr_long, r0
fs_fr_cp:
        ld8     r2, [r10]
        cmpi    r2, 0
        beq     fs_fr_cpdone
        cmpi    r2, '/'
        beq     fs_fr_cpdone
        addi    r10, 1
        cmpi    r4, 31
        bgeu    fs_fr_toolong
        st8     [r3], r2
        addi    r3, 1
        addi    r4, 1
        jmp     fs_fr_cp
fs_fr_toolong:
        li      r5, 1
        stv     fs_fr_long, r5
        jmp     fs_fr_cp
fs_fr_cpdone:
        st8     [r3], r0
        mov     r5, r10                 ; what follows the component, past any slashes? (r12 = 0: nothing)
fs_fr_peek:
        ld8     r12, [r5]
        cmpi    r12, '/'
        bne     fs_fr_peeked
        addi    r5, 1
        jmp     fs_fr_peek
fs_fr_peeked:
        ldv     r2, fs_fr_long
        cmpi    r2, 0
        bne     fs_fr_plain                ; too long to be . or ..
        li      r1, FS_NAME
        ld8     r2, [r1]
        cmpi    r2, '.'
        bne     fs_fr_plain
        ld8     r2, [r1 + 1]
        cmpi    r2, 0
        beq     fs_fr_comp                 ; "." changes nothing
        cmpi    r2, '.'
        bne     fs_fr_plain
        ld8     r2, [r1 + 2]
        cmpi    r2, 0
        bne     fs_fr_plain
        mov     r1, r11                 ; ".."
        call    fs_dotdot
        mov     r11, r1
        jmp     fs_fr_comp
fs_fr_plain:
        ldv     r2, fs_fr_long
        cmpi    r2, 0
        bne     fs_fr_nolook
        mov     r1, r11
        li      r2, FS_NAME
        call    fs_lookup
        jmp     fs_fr_looked
fs_fr_nolook:
        li      r1, 0
fs_fr_looked:
        cmpi    r12, 0
        beq     fs_fr_last
        cmpi    r1, 0
        beq     fs_fr_nofile
        li      r2, FS_ENT
        ld8     r3, [r2 + FSX_FLAGS]
        andi    r3, FSF_DIR
        beq     fs_fr_notdir
        ld32    r11, [r2 + FSX_FIRST]
        jmp     fs_fr_comp
fs_fr_last:
        stv     fs_fr_found, r1
        stv     fs_fr_parent, r11
        li      r2, 0
        stv     fs_fr_dot, r2
        jmp     fs_fr_out
fs_fr_end:                                 ; no components left: the path names directory r11
        mov     r1, r11
        call    fs_dir_found
        li      r2, 1
        stv     fs_fr_dot, r2
        stv     fs_fr_found, r2
        stv     fs_fr_long, r0
fs_fr_out:
        pop     r12
        pop2    r10, r11
        leave
fs_fr_nofile:
        fs_raise FSE_NOFILE
fs_fr_notdir:
        fs_raise FSE_NOTDIR

; ================================================================ public routines

; fs_mount: read and check the superblock.
fs_mount:
        fs_pro
        stv     fs_fv_fatcur, r0
        li      r1, 0
        li      r2, FS_SB
        call    fs_rd
        li      r2, FS_SB
        ld64    r3, [r2]
        li      r4, FS_MAGIC
        cmp     r3, r4
        beq     fs_fsm_v2
        li      r4, FS_MAGIC1
        cmp     r3, r4
        beq     fs_fsm_old
        fs_raise FSE_NOFS
fs_fsm_old:
        fs_raise FSE_OLD
fs_fsm_v2:
        ld64    r6, [r2 + 8]            ; r6 = total sectors
        ld64    r7, [r2 + 16]           ; r7 = FAT sectors
        ld64    r8, [r2 + 24]           ; r8 = root
        call    disk_capacity           ; clobbers r1, r4, r5 only
        cmp     r1, r6
        bltu    fs_fsm_bad                 ; more than the disk has
        li      r1, FS_MAX_SECTORS
        cmp     r1, r6
        bltu    fs_fsm_bad
        mov     r1, r6
        addi    r1, 127
        shri    r1, 7
        cmp     r1, r7
        bne     fs_fsm_bad                 ; the FAT is not the size the disk needs
        mov     r1, r7
        addi    r1, 1
        cmp     r1, r8
        bne     fs_fsm_bad                 ; the root does not follow the FAT
        mov     r1, r7
        addi    r1, 3
        cmp     r6, r1
        bltu    fs_fsm_bad                 ; no room for a file
        stv     fs_total, r6
        stv     fs_f, r7
        stv     fs_root, r8
        mov     r1, r8
        call    fs_fat_get
        cmpi    r1, FAT_FREE
        beq     fs_fsm_bad                 ; the root is not allocated
        fs_epi
fs_fsm_bad:
        fs_raise FSE_DAMAGED

; fs_mkfs: format the disk, using all of it (up to 0xFFFFFFFD sectors). Whatever was there is gone, though
; only the superblock, the FAT and the root directory are written. Call fs_mount afterwards.
fs_mkfs:
        fs_pro
        stv     fs_fv_fatcur, r0
        call    disk_capacity
        li      r2, FS_MAX_SECTORS
        cmp     r1, r2
        bltu    fs_fmk_cap
        mov     r1, r2
fs_fmk_cap:
        mov     r10, r1                 ; r10 = total
        mov     r11, r1
        addi    r11, 127
        shri    r11, 7                  ; r11 = FAT sectors
        mov     r2, r11
        addi    r2, 3
        cmp     r10, r2
        bltu    fs_fmk_size
        mov     r12, r11
        addi    r12, 1                  ; r12 = root
        li      r1, FS_SB
        li      r2, 512
        call    fs_zero
        li      r2, FS_SB
        li      r3, FS_MAGIC
        st64    [r2], r3
        st64    [r2 + 8], r10
        st64    [r2 + 16], r11
        st64    [r2 + 24], r12
        li      r1, 0
        li      r2, FS_SB
        call    fs_wr
        li      r13, 1                  ; r13 = the FAT sector being written
fs_fmk_fat:
        cmp     r11, r13
        bltu    fs_fmk_root
        mov     r6, r13
        addi    r6, -1
        shli    r6, 7                   ; r6 = the first sector number it covers
        li      r7, FS_FAT
        li      r8, 128
fs_fmk_ent:
        li      r2, FAT_FREE
        cmp     r11, r6
        bgeu    fs_fmk_resv                ; sector <= f: reserved
        cmp     r6, r10
        bltu    fs_fmk_chkroot             ; sector < total: free, unless it is the root
fs_fmk_resv:
        li      r2, FAT_RESERVED
        jmp     fs_fmk_put
fs_fmk_chkroot:
        cmp     r6, r12
        bne     fs_fmk_put
        li      r2, FAT_END
fs_fmk_put:
        st32    [r7], r2
        addi    r7, 4
        addi    r6, 1
        addi    r8, -1
        bne     fs_fmk_ent
        mov     r1, r13
        li      r2, FS_FAT
        call    fs_wr
        addi    r13, 1
        jmp     fs_fmk_fat
fs_fmk_root:
        li      r1, FS_IO
        li      r2, 512
        call    fs_zero
        li      r1, FS_IO
        li      r2, '.'
        st8     [r1], r2
        st8     [r1 + 1], r2
        st32    [r1 + FSX_FIRST], r12
        li      r2, FSF_DIR
        st8     [r1 + FSX_FLAGS], r2
        mov     r1, r12
        li      r2, FS_IO
        call    fs_wr
        stv     fs_fv_fatcur, r0
        fs_epi
fs_fmk_size:
        fs_raise FSE_SIZE

; fs_stat: r1 = a path. FS_ENT gets its entry (fs_fe_sec = 0 means the root). Throws FSE_NOFILE if there is none.
fs_stat:
        fs_pro
        call    fs_resolve
        ldv     r1, fs_fr_found
        cmpi    r1, 0
        beq     fs_fst_none
        fs_epi
fs_fst_none:
        fs_raise FSE_NOFILE

; fs_open: like fs_stat, but it must be a file (FSE_ISDIR otherwise).
fs_open:
        fs_pro
        call    fs_resolve
        ldv     r1, fs_fr_found
        cmpi    r1, 0
        beq     fs_fo_none
        li      r2, FS_ENT
        ld8     r3, [r2 + FSX_FLAGS]
        andi    r3, FSF_DIR
        bne     fs_fo_dir
        fs_epi
fs_fo_none:
        fs_raise FSE_NOFILE
fs_fo_dir:
        fs_raise FSE_ISDIR

; fs_load: r1 = a RAM address. Read the file fs_open found (FS_ENT) there: a whole number of sectors, so
; up to 511 bytes past its end are overwritten too.
fs_load:
        fs_pro
        mov     r10, r1
        li      r2, FS_ENT
        ld64    r11, [r2 + FSX_SIZE]
        addi    r11, 511
        shri    r11, 9                  ; r11 = sectors
        ld32    r12, [r2 + FSX_FIRST]
fs_fld_loop:
        cmpi    r11, 0
        beq     fs_fld_done
        cmpi    r12, 0
        beq     fs_fld_bad                 ; the chain ended early
        mov     r1, r12
        call    fs_ok_sector
        mov     r1, r12
        mov     r2, r10
        call    fs_rd
        addi    r10, 512
        addi    r11, -1
        cmpi    r11, 0
        beq     fs_fld_done
        mov     r1, r12
        call    fs_next
        mov     r12, r1
        jmp     fs_fld_loop
fs_fld_done:
        fs_epi
fs_fld_bad:
        fs_raise FSE_DAMAGED

; fs_ls_start: start listing the directory fs_stat found (FS_ENT); fs_ls_next then gives its entries.
fs_ls_start:
        fs_pro
        li      r2, FS_ENT
        ld8     r3, [r2 + FSX_FLAGS]
        andi    r3, FSF_DIR
        beq     fs_fls_notdir
        ld32    r1, [r2 + FSX_FIRST]
        call    fs_dir_open
        fs_epi
fs_fls_notdir:
        fs_raise FSE_NOTDIR

; fs_ls_next: r1 = status, r2 = the address of the next entry (in FS_DIR, good until the next call), or 0.
fs_ls_next:
        fs_pro
fs_fln_loop:
        call    fs_dir_next
        cmpi    r1, 0
        beq     fs_fln_end
        ld8     r2, [r1]
        cmpi    r2, 0
        beq     fs_fln_loop
        mov     r2, r1
        jmp     fs_fln_out
fs_fln_end:
        li      r2, 0
fs_fln_out:
        li      r1, FSE_OK
        pop2    r12, r13
        pop2    r10, r11
        leave

; fs_create: r1 = path, r2 = RAM address of the data, r3 = size, r4 = flags to add (FSF_EXEC). Create the
; file, or replace one of that name (keeping its created time and flags). The new data goes in new sectors,
; the entry is rewritten in one sector write, and only then are the old sectors freed.
fs_create:
        fs_pro
        mov     r10, r2                 ; r10 = where the next data comes from
        mov     r11, r3                 ; r11 = bytes left
        stv     fs_fw_size, r3
        stv     fs_fw_add, r4
        call    fs_resolve
        ldv     r1, fs_fr_dot
        cmpi    r1, 0
        bne     fs_fcr_path
        call    fs_check_leaf
        mov     r13, r11
        addi    r13, 511
        shri    r13, 9                  ; r13 = sectors to write
        ldv     r1, fs_fr_found
        stv     fs_fw_found, r1
        cmpi    r1, 0
        beq     fs_fcr_new
        li      r2, FS_ENT
        ld8     r3, [r2 + FSX_FLAGS]
        mov     r4, r3
        andi    r4, FSF_DIR
        bne     fs_fcr_isdir
        mov     r4, r3
        andi    r4, FSF_RO
        bne     fs_fcr_ro
        stv     fs_fw_oldflags, r3
        ld32    r3, [r2 + FSX_FIRST]
        stv     fs_fw_oldfirst, r3
        ld64    r3, [r2 + FSX_CTIME]
        stv     fs_fw_oldctime, r3
        ldv     r3, fs_fe_sec
        stv     fs_fn_sec, r3
        ldv     r3, fs_fe_idx
        stv     fs_fn_idx, r3
        mov     r1, r13
        call    fs_free_atleast
        cmpi    r1, 0
        beq     fs_fcr_full
        jmp     fs_fcr_data
fs_fcr_new:
        stv     fs_fw_oldflags, r0
        stv     fs_fw_oldfirst, r0
        ldv     r1, fs_fr_parent
        mov     r2, r13
        call    fs_slot_new
fs_fcr_data:
        stv     fs_fc_prev, r0
        stv     fs_fc_first, r0
        ldv     r1, fs_f
        addi    r1, 1
        stv     fs_fc_hint, r1
fs_fcr_loop:
        cmpi    r13, 0
        beq     fs_fcr_commit
        ldv     r1, fs_fc_hint
        call    fs_alloc
        stv     fs_fc_cur, r1
        addi    r1, 1
        stv     fs_fc_hint, r1
        ldv     r1, fs_fc_cur
        li      r2, FAT_END
        call    fs_fat_set
        ldv     r1, fs_fc_prev
        cmpi    r1, 0
        bne     fs_fcr_link
        ldv     r2, fs_fc_cur
        stv     fs_fc_first, r2
        jmp     fs_fcr_write
fs_fcr_link:
        ldv     r2, fs_fc_cur
        call    fs_fat_set
fs_fcr_write:                              ; the data for this sector: 512 bytes from RAM, or the tail zero-padded
        ldv     r1, fs_fc_cur
        cmpi    r11, 512
        bgeu    fs_fcr_whole
        stv     fs_fc_len, r11
        mov     r4, r11
        li      r1, FS_IO
        li      r2, 512
        call    fs_zero
        li      r1, FS_IO
        mov     r2, r10
        ldv     r3, fs_fc_len
        call    fs_copy
        ldv     r1, fs_fc_cur
        li      r2, FS_IO
        call    fs_wr
        ldv     r3, fs_fc_len
        add     r10, r3
        sub     r11, r3
        jmp     fs_fcr_wrote
fs_fcr_whole:
        mov     r2, r10
        call    fs_wr
        addi    r10, 512
        addi    r11, -512
fs_fcr_wrote:
        ldv     r2, fs_fc_cur
        stv     fs_fc_prev, r2
        addi    r13, -1
        jmp     fs_fcr_loop
fs_fcr_commit:
        li      r1, FS_ENT
        li      r2, 64
        call    fs_zero
        li      r1, FS_ENT
        li      r2, FS_NAME
        li      r3, 32
        call    fs_copy
        li      r1, FS_ENT
        ldv     r2, fs_fc_first
        st32    [r1 + FSX_FIRST], r2
        ldv     r2, fs_fw_oldflags
        ldv     r3, fs_fw_add
        andi    r3, FSF_EXEC
        or      r2, r3
        st8     [r1 + FSX_FLAGS], r2
        ldv     r2, fs_fw_size
        st64    [r1 + FSX_SIZE], r2
        call    fs_now
        mov     r6, r1
        li      r1, FS_ENT
        st64    [r1 + FSX_MTIME], r6
        ldv     r2, fs_fw_found
        cmpi    r2, 0
        beq     fs_fcr_ctime
        ldv     r6, fs_fw_oldctime
fs_fcr_ctime:
        st64    [r1 + FSX_CTIME], r6
        ldv     r1, fs_fn_sec
        ldv     r2, fs_fn_idx
        li      r3, FS_ENT
        call    fs_put_entry
        ldv     r1, fs_fw_oldfirst
        call    fs_free_chain
        fs_epi
fs_fcr_path:
        fs_raise FSE_PATH
fs_fcr_isdir:
        fs_raise FSE_ISDIR
fs_fcr_ro:
        fs_raise FSE_RO
fs_fcr_full:
        fs_raise FSE_FULL

; fs_append: r1 = path, r2 = RAM address, r3 = byte count. Add the bytes to the end of an existing file.
; A chain that is longer than the size needs (an interrupted append leaves one) is used before it is extended.
fs_append:
        fs_pro
        mov     r10, r2                 ; r10 = the data
        mov     r11, r3                 ; r11 = bytes left to write
        call    fs_resolve
        ldv     r1, fs_fr_found
        cmpi    r1, 0
        beq     fs_fap_nofile
        ldv     r1, fs_fe_sec
        cmpi    r1, 0
        beq     fs_fap_isdir               ; the root
        li      r2, FS_ENT
        ld8     r3, [r2 + FSX_FLAGS]
        mov     r4, r3
        andi    r4, FSF_DIR
        bne     fs_fap_isdir
        andi    r3, FSF_RO
        bne     fs_fap_ro
        cmpi    r11, 0
        beq     fs_fap_done                ; nothing to add
        ld64    r12, [r2 + FSX_SIZE]    ; r12 = the old size
        ld32    r1, [r2 + FSX_FIRST]
        stv     fs_fa_first0, r1
        call    fs_chain_len            ; r1 = sectors in the chain, fs_fa_last = the last
        stv     fs_fa_len, r1
        mov     r2, r12
        addi    r2, 511
        shri    r2, 9                   ; sectors the old size needs
        cmp     r1, r2
        bltu    fs_fap_bad                 ; shorter than its size says
        mov     r13, r12
        add     r13, r11                ; r13 = the new size
        stv     fs_fa_newsize, r13
        addi    r13, 511
        shri    r13, 9                  ; r13 = sectors the new size needs
        stv     fs_fa_newn, r13
        ldv     r1, fs_fa_len
        mov     r2, r13
        cmp     r2, r1
        bgeu    fs_fap_more
        li      r2, 0                   ; no new sectors
        jmp     fs_fap_extra
fs_fap_more:
        sub     r2, r1
fs_fap_extra:
        mov     r1, r2
        call    fs_free_atleast
        cmpi    r1, 0
        beq     fs_fap_full
        ldv     r1, fs_fa_last
        stv     fs_fa_prev, r1             ; new sectors link after the last one
        stv     fs_fa_newfirst, r0
        ldv     r1, fs_f
        addi    r1, 1
        stv     fs_fc_hint, r1
        ; the existing sector to start at: chain[k0], k0 = oldsize / 512 (none if it is a new sector)
        mov     r13, r12
        shri    r13, 9                  ; k0
        stv     fs_fa_k, r13
        ldv     r1, fs_fa_first0
        stv     fs_fa_cur, r1
        ldv     r2, fs_fa_len
        cmp     r13, r2
        bgeu    fs_fap_nocur               ; k0 == chain length: the first sector written is a new one
fs_fap_walk:
        cmpi    r13, 0
        beq     fs_fap_loop
        ldv     r1, fs_fa_cur
        call    fs_next
        stv     fs_fa_cur, r1
        addi    r13, -1
        jmp     fs_fap_walk
fs_fap_nocur:
        stv     fs_fa_cur, r0
fs_fap_loop:
        cmpi    r11, 0
        beq     fs_fap_commit
        ; the target sector for this index
        ldv     r1, fs_fa_cur
        cmpi    r1, 0
        bne     fs_fap_have
        ldv     r1, fs_fc_hint
        call    fs_alloc
        stv     fs_fa_cur, r1
        addi    r1, 1
        stv     fs_fc_hint, r1
        ldv     r1, fs_fa_cur
        li      r2, FAT_END
        call    fs_fat_set
        ldv     r1, fs_fa_prev
        cmpi    r1, 0
        bne     fs_fap_linkprev
        ldv     r2, fs_fa_cur
        stv     fs_fa_newfirst, r2
        jmp     fs_fap_have
fs_fap_linkprev:
        ldv     r2, fs_fa_cur
        call    fs_fat_set
fs_fap_have:
        ; build the sector in FS_IO: the old bytes before the start offset, then the data, then zeros
        li      r1, FS_IO
        li      r2, 512
        call    fs_zero
        li      r13, 0                  ; r13 = where the data starts within the sector
        ldv     r6, fs_fa_k
        mov     r2, r12
        shri    r2, 9
        cmp     r6, r2
        bne     fs_fap_fresh               ; not the first sector written
        mov     r13, r12
        andi    r13, 511
        cmpi    r13, 0
        beq     fs_fap_fresh
        ldv     r1, fs_fa_cur              ; keep the old bytes before the offset
        li      r2, FS_DIR
        call    fs_rd
        li      r1, FS_IO
        li      r2, FS_DIR
        mov     r3, r13
        call    fs_copy
fs_fap_fresh:
        li      r4, 512
        sub     r4, r13                 ; room left in the sector
        cmp     r11, r4
        bgeu    fs_fap_room
        mov     r4, r11
fs_fap_room:
        stv     fs_fc_len, r4
        li      r1, FS_IO
        add     r1, r13
        mov     r2, r10
        mov     r3, r4
        call    fs_copy
        ldv     r1, fs_fa_cur
        li      r2, FS_IO
        call    fs_wr
        ldv     r4, fs_fc_len
        add     r10, r4
        sub     r11, r4
        ; next index
        ldv     r1, fs_fa_cur
        stv     fs_fa_prev, r1
        ldv     r1, fs_fa_k
        addi    r1, 1
        stv     fs_fa_k, r1
        ldv     r2, fs_fa_len
        cmp     r1, r2
        bgeu    fs_fap_nextnew
        ldv     r1, fs_fa_cur              ; still inside the old chain: follow it
        call    fs_next
        stv     fs_fa_cur, r1
        jmp     fs_fap_loop
fs_fap_nextnew:
        stv     fs_fa_cur, r0
        jmp     fs_fap_loop
fs_fap_commit:
        li      r1, FS_ENT
        ldv     r2, fs_fa_first0
        cmpi    r2, 0
        bne     fs_fap_keepfirst
        ldv     r2, fs_fa_newfirst
        st32    [r1 + FSX_FIRST], r2
fs_fap_keepfirst:
        ldv     r2, fs_fa_newsize
        st64    [r1 + FSX_SIZE], r2
        call    fs_now
        li      r2, FS_ENT
        st64    [r2 + FSX_MTIME], r1
        ldv     r1, fs_fe_sec
        ldv     r2, fs_fe_idx
        li      r3, FS_ENT
        call    fs_put_entry
fs_fap_done:
        fs_epi
fs_fap_nofile:
        fs_raise FSE_NOFILE
fs_fap_isdir:
        fs_raise FSE_ISDIR
fs_fap_ro:
        fs_raise FSE_RO
fs_fap_bad:
        fs_raise FSE_DAMAGED
fs_fap_full:
        fs_raise FSE_FULL

; fs_remove: r1 = path of a file. Delete it.
fs_remove:
        fs_pro
        call    fs_resolve
        ldv     r1, fs_fr_found
        cmpi    r1, 0
        beq     fs_frm_nofile
        ldv     r1, fs_fe_sec
        cmpi    r1, 0
        beq     fs_frm_isdir
        li      r2, FS_ENT
        ld8     r3, [r2 + FSX_FLAGS]
        mov     r4, r3
        andi    r4, FSF_DIR
        bne     fs_frm_isdir
        andi    r3, FSF_RO
        bne     fs_frm_ro
        ldv     r1, fs_fe_sec
        ldv     r2, fs_fe_idx
        li      r3, 0
        call    fs_put_entry
        li      r2, FS_ENT
        ld32    r1, [r2 + FSX_FIRST]
        call    fs_free_chain
        fs_epi
fs_frm_nofile:
        fs_raise FSE_NOFILE
fs_frm_isdir:
        fs_raise FSE_ISDIR
fs_frm_ro:
        fs_raise FSE_RO

; fs_rmdir: r1 = path of an empty directory. Delete it.
fs_rmdir:
        fs_pro
        call    fs_resolve
        ldv     r1, fs_fr_found
        cmpi    r1, 0
        beq     fs_frd_nofile
        ldv     r1, fs_fe_sec
        cmpi    r1, 0
        beq     fs_frd_path                ; the root
        li      r2, FS_ENT
        ld8     r3, [r2 + FSX_FLAGS]
        andi    r3, FSF_DIR
        beq     fs_frd_notdir
        ld32    r1, [r2 + FSX_FIRST]
        stv     fs_fw_oldfirst, r1
        call    fs_dir_open
fs_frd_loop:
        call    fs_dir_next
        cmpi    r1, 0
        beq     fs_frd_empty
        ld8     r2, [r1]
        cmpi    r2, 0
        beq     fs_frd_loop
        fs_raise FSE_NOTEMPTY
fs_frd_empty:
        ldv     r1, fs_fe_sec
        ldv     r2, fs_fe_idx
        li      r3, 0
        call    fs_put_entry
        ldv     r1, fs_fw_oldfirst
        call    fs_free_chain
        fs_epi
fs_frd_nofile:
        fs_raise FSE_NOFILE
fs_frd_path:
        fs_raise FSE_PATH
fs_frd_notdir:
        fs_raise FSE_NOTDIR

; fs_mkdir: r1 = path. Make an empty directory.
fs_mkdir:
        fs_pro
        call    fs_resolve
        ldv     r1, fs_fr_dot
        cmpi    r1, 0
        bne     fs_fmd_path
        ldv     r1, fs_fr_found
        cmpi    r1, 0
        bne     fs_fmd_exists
        call    fs_check_leaf
        ldv     r1, fs_fr_parent
        stv     fs_fm_parent, r1
        li      r2, 1
        call    fs_slot_new
        ldv     r1, fs_f
        addi    r1, 1
        call    fs_alloc
        mov     r10, r1                 ; r10 = the new directory's sector
        li      r1, FS_IO
        li      r2, 512
        call    fs_zero
        li      r1, FS_IO
        li      r2, '.'
        st8     [r1], r2
        st8     [r1 + 1], r2
        ldv     r2, fs_fm_parent
        st32    [r1 + FSX_FIRST], r2
        li      r2, FSF_DIR
        st8     [r1 + FSX_FLAGS], r2
        mov     r1, r10
        li      r2, FS_IO
        call    fs_wr
        mov     r1, r10
        li      r2, FAT_END
        call    fs_fat_set
        li      r1, FS_ENT
        li      r2, 64
        call    fs_zero
        li      r1, FS_ENT
        li      r2, FS_NAME
        li      r3, 32
        call    fs_copy
        li      r1, FS_ENT
        st32    [r1 + FSX_FIRST], r10
        li      r2, FSF_DIR
        st8     [r1 + FSX_FLAGS], r2
        call    fs_now
        li      r2, FS_ENT
        st64    [r2 + FSX_MTIME], r1
        st64    [r2 + FSX_CTIME], r1
        ldv     r1, fs_fn_sec
        ldv     r2, fs_fn_idx
        li      r3, FS_ENT
        call    fs_put_entry
        fs_epi
fs_fmd_path:
        fs_raise FSE_PATH
fs_fmd_exists:
        fs_raise FSE_EXISTS

; fs_rename: r1 = from, r2 = to. Rename or move a file or directory. If `to` is an existing directory, the
; thing goes inside it under its own name; otherwise `to` is its new path, which must not exist.
fs_rename:
        fs_pro
        mov     r10, r2                 ; r10 = to
        call    fs_resolve
        ldv     r1, fs_fr_found
        cmpi    r1, 0
        beq     fs_frn_nofile
        ldv     r1, fs_fe_sec
        cmpi    r1, 0
        beq     fs_frn_path                ; the root cannot be moved
        stv     fs_src_sec, r1
        ldv     r1, fs_fe_idx
        stv     fs_src_idx, r1
        ldv     r1, fs_fr_parent
        stv     fs_src_parent, r1
        li      r1, FS_ENT2
        li      r2, FS_ENT
        call    fs_copy64
        mov     r1, r10
        call    fs_resolve
        ldv     r1, fs_fr_found
        cmpi    r1, 0
        beq     fs_frn_newname
        ldv     r1, fs_fe_sec
        ldv     r2, fs_src_sec
        cmp     r1, r2
        bne     fs_frn_differs
        ldv     r1, fs_fe_idx
        ldv     r2, fs_src_idx
        cmp     r1, r2
        beq     fs_frn_ok                  ; the same thing: nothing to do
fs_frn_differs:
        li      r2, FS_ENT
        ld8     r3, [r2 + FSX_FLAGS]
        andi    r3, FSF_DIR
        beq     fs_frn_exists              ; an existing file
        ld32    r11, [r2 + FSX_FIRST]   ; into this directory, under its own name
        li      r1, FS_NAME
        li      r2, FS_ENT2
        li      r3, 32
        call    fs_copy
        jmp     fs_frn_named
fs_frn_newname:
        call    fs_check_leaf
        ldv     r11, fs_fr_parent
fs_frn_named:                              ; r11 = the directory it goes in, FS_NAME = its name there
        ldv     r1, fs_src_parent
        cmp     r11, r1
        bne     fs_frn_move
        li      r1, FS_NAME             ; same directory
        li      r2, FS_ENT2
        call    fs_streq
        cmpi    r1, 0
        bne     fs_frn_ok                  ; the same name
        mov     r1, r11
        li      r2, FS_NAME
        call    fs_lookup
        cmpi    r1, 0
        bne     fs_frn_exists
        li      r1, FS_ENT2
        li      r2, FS_NAME
        li      r3, 32
        call    fs_copy
        ldv     r1, fs_src_sec
        ldv     r2, fs_src_idx
        li      r3, FS_ENT2
        call    fs_put_entry
        jmp     fs_frn_ok
fs_frn_move:
        li      r2, FS_ENT2
        ld8     r3, [r2 + FSX_FLAGS]
        andi    r3, FSF_DIR
        beq     fs_frn_nocycle
        ld32    r12, [r2 + FSX_FIRST]   ; a directory must not go inside itself
        mov     r13, r11
        li      r10, FS_WALK_MAX + 1
fs_frn_cycle:
        cmp     r13, r12
        beq     fs_frn_self
        ldv     r1, fs_root
        cmp     r13, r1
        beq     fs_frn_nocycle
        cmpi    r10, 0
        beq     fs_frn_bad
        addi    r10, -1
        mov     r1, r13
        call    fs_dotdot
        mov     r13, r1
        jmp     fs_frn_cycle
fs_frn_nocycle:
        mov     r1, r11
        li      r2, FS_NAME
        call    fs_lookup
        cmpi    r1, 0
        bne     fs_frn_exists
        mov     r1, r11
        li      r2, 0
        call    fs_slot_new
        li      r1, FS_ENT2
        li      r2, FS_NAME
        li      r3, 32
        call    fs_copy
        ldv     r1, fs_fn_sec
        ldv     r2, fs_fn_idx
        li      r3, FS_ENT2
        call    fs_put_entry
        ldv     r1, fs_src_sec
        ldv     r2, fs_src_idx
        li      r3, 0
        call    fs_put_entry
        li      r2, FS_ENT2
        ld8     r3, [r2 + FSX_FLAGS]
        andi    r3, FSF_DIR
        beq     fs_frn_ok
        ; rewrite the moved directory's ..
        ld32    r12, [r2 + FSX_FIRST]
        mov     r1, r12
        li      r2, FS_IO
        call    fs_rd
        li      r1, FS_IO
        st32    [r1 + FSX_FIRST], r11
        mov     r1, r12
        li      r2, FS_IO
        call    fs_wr
fs_frn_ok:
        fs_epi
fs_frn_nofile:
        fs_raise FSE_NOFILE
fs_frn_path:
        fs_raise FSE_PATH
fs_frn_exists:
        fs_raise FSE_EXISTS
fs_frn_self:
        fs_raise FSE_SELF
fs_frn_bad:
        fs_raise FSE_DAMAGED

; fs_chmod: r1 = path of a file, r2 = flags to set, r3 = flags to clear (FSF_EXEC and FSF_RO only).
fs_chmod:
        fs_pro
        mov     r10, r2
        mov     r11, r3
        call    fs_resolve
        ldv     r1, fs_fr_found
        cmpi    r1, 0
        beq     fs_fch_nofile
        ldv     r1, fs_fe_sec
        cmpi    r1, 0
        beq     fs_fch_isdir
        li      r2, FS_ENT
        ld8     r3, [r2 + FSX_FLAGS]
        mov     r4, r3
        andi    r4, FSF_DIR
        bne     fs_fch_isdir
        andi    r10, 6                  ; FSF_EXEC | FSF_RO
        andi    r11, 6
        or      r3, r10
        not     r11
        and     r3, r11
        st8     [r2 + FSX_FLAGS], r3
        ldv     r1, fs_fe_sec
        ldv     r2, fs_fe_idx
        li      r3, FS_ENT
        call    fs_put_entry
        fs_epi
fs_fch_nofile:
        fs_raise FSE_NOFILE
fs_fch_isdir:
        fs_raise FSE_ISDIR

; fs_chdir: r1 = a path. Make that directory the working directory (fs_cwd).
fs_chdir:
        fs_pro
        call    fs_resolve
        ldv     r1, fs_fr_found
        cmpi    r1, 0
        beq     fs_fcd_nofile
        li      r2, FS_ENT
        ld8     r3, [r2 + FSX_FLAGS]
        andi    r3, FSF_DIR
        beq     fs_fcd_notdir
        ld32    r1, [r2 + FSX_FIRST]
        stv     fs_cwd, r1
        fs_epi
fs_fcd_nofile:
        fs_raise FSE_NOFILE
fs_fcd_notdir:
        fs_raise FSE_NOTDIR

; fs_pwd: r1 = a directory's first sector. Returns r1 = status and r2 = its path as a string, found by
; walking up the .. entries. Throws FSE_DAMAGED if it is not where its .. chain says, which is how a working
; directory that has been deleted is noticed. (fs_pwd(fs_cwd) is the check; 0 is the root.)
fs_pwd:
        fs_pro
        cmpi    r1, 0
        bne     fs_fpw_have
        ldv     r1, fs_root
fs_fpw_have:
        mov     r10, r1                 ; r10 = the directory we are at
        li      r11, FS_PATH_END        ; r11 = the start of the path so far
        li      r1, 0
        st8     [r11], r1
        li      r12, FS_WALK_MAX + 1
fs_fpw_loop:
        ldv     r1, fs_root
        cmp     r10, r1
        beq     fs_fpw_done
        cmpi    r12, 0
        beq     fs_fpw_bad
        addi    r12, -1
        mov     r1, r10
        call    fs_dir_found
        li      r2, FS_ENT              ; its name length
        li      r3, 0
fs_fpw_len:
        add     r2, r3
        ld8     r4, [r2]
        sub     r2, r3
        cmpi    r4, 0
        beq     fs_fpw_lenok
        addi    r3, 1
        jmp     fs_fpw_len
fs_fpw_lenok:
        mov     r5, r11
        sub     r5, r3
        addi    r5, -1                  ; room for the name and its slash
        li      r6, FS_PATH
        cmp     r5, r6
        bltu    fs_fpw_toolong
        mov     r11, r5
        li      r1, '/'
        st8     [r11], r1
        mov     r1, r11
        addi    r1, 1
        li      r2, FS_ENT
        call    fs_copy                 ; r3 = the length still
        ldv     r10, fs_fr_parent
        jmp     fs_fpw_loop
fs_fpw_done:
        li      r1, FS_PATH_END
        cmp     r11, r1
        bne     fs_fpw_ret
        addi    r11, -1                 ; the root: "/"
        li      r1, '/'
        st8     [r11], r1
fs_fpw_ret:
        mov     r2, r11
        li      r1, FSE_OK
        pop2    r12, r13
        pop2    r10, r11
        leave
fs_fpw_bad:
        fs_raise FSE_DAMAGED
fs_fpw_toolong:
        fs_raise FSE_PATH

; fs_df: r1 = status, r2 = the number of free sectors (the disk's size is in fs_total).
fs_df:
        fs_pro
        li      r1, 0
        call    fs_free_count
        mov     r2, r1
        li      r1, FSE_OK
        pop2    r12, r13
        pop2    r10, r11
        leave

        .data
; version 1's fs_total, fs_dir_sectors ... are gone: these are set by fs_mount
fs_total:       .quad 0                 ; sectors the file system uses
fs_f:           .quad 0                 ; FAT sectors
fs_root:        .quad 0                 ; the root directory's first sector
fs_cwd:         .quad 0                 ; the working directory's first sector (0 = the root); the caller keeps it
fs_fixed_time:  .quad 0                 ; if not 0, the time of every change (tests use it to make identical disks)
fs_jmp:         .quad 0, 0              ; sp and lr of the running public routine, for fs_throw
fs_fv_fatcur:      .quad 0                 ; the FAT sector in FS_FAT (0 = none)
fs_it_first:       .quad 0                 ; the directory fs_dir_next is reading, its current sector and slot
fs_it_sec:         .quad 0
fs_it_idx:         .quad 0
fs_it_n:           .quad 0
fs_fe_sec:         .quad 0                 ; where the entry in FS_ENT is on the disk
fs_fe_idx:         .quad 0
fs_fr_found:       .quad 0                 ; what fs_resolve found (see there)
fs_fr_dot:         .quad 0
fs_fr_parent:      .quad 0
fs_fr_long:        .quad 0
fs_fn_sec:         .quad 0                 ; where fs_slot_new put a new entry
fs_fn_idx:         .quad 0
fs_fc_prev:        .quad 0                 ; building a chain
fs_fc_first:       .quad 0
fs_fc_cur:         .quad 0
fs_fc_hint:        .quad 0
fs_fc_len:         .quad 0
fs_fw_size:        .quad 0                 ; fs_create's working values
fs_fw_add:         .quad 0
fs_fw_found:       .quad 0
fs_fw_oldflags:    .quad 0
fs_fw_oldfirst:    .quad 0
fs_fw_oldctime:    .quad 0
fs_fa_last:        .quad 0                 ; fs_append's working values
fs_fa_first0:      .quad 0
fs_fa_len:         .quad 0
fs_fa_newsize:     .quad 0
fs_fa_newn:        .quad 0
fs_fa_prev:        .quad 0
fs_fa_newfirst:    .quad 0
fs_fa_k:           .quad 0
fs_fa_cur:         .quad 0
fs_fm_parent:      .quad 0                 ; fs_mkdir
fs_src_sec:     .quad 0                 ; fs_rename
fs_src_idx:     .quad 0
fs_src_parent:  .quad 0
