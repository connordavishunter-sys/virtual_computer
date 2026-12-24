; fs.asm - the guest side of the file system described in src/fs.rs (read that for the layout).
; It must agree with the host byte for byte: the tests format and fill one disk from each side and
; require identical images.
;
; Needs lib/macros.asm (enter, leave, push2, pop2) included before it, and lib/disk.asm somewhere.
; Routines take their arguments in r1.. and return a status in r1 (FSE_OK = 0) unless said
; otherwise. They use r1-r9 freely and keep r10-r13. They never print or abort; the caller turns a
; status into a message.
;
; Call fs_mount first: it reads the superblock and the whole directory into RAM. The other
; routines work on that copy, and the ones that change something write the directory back.
; Mount again before each command so a command never works on stale data.

; Buffers live at fixed RAM addresses below the programs' load address (0x8000), not in the image.
        .equ    FS_SB, 0x7000           ; the superblock (512 bytes)
        .equ    FS_IO, 0x7200           ; one sector of scratch (512 bytes)
        .equ    FS_DIR, 0x7400          ; the directory, up to 4 sectors (2048 bytes)

        .equ    FS_MAGIC, 0x0100000053464356
        .equ    FS_MAX_DIR, 4
        .equ    FS_ENTRY, 32            ; bytes per directory entry
        .equ    FS_DEFAULT_DIR, 2

        .equ    FSE_OK, 0
        .equ    FSE_DISK, 1             ; no disk, or the disk failed
        .equ    FSE_NOFS, 2             ; no file system (never formatted)
        .equ    FSE_DAMAGED, 3          ; the superblock makes no sense
        .equ    FSE_NOFILE, 4
        .equ    FSE_FULL, 5             ; no run of sectors big enough
        .equ    FSE_DIRFULL, 6
        .equ    FSE_NAME, 7             ; not a valid file name
        .equ    FSE_SIZE, 8             ; directory size out of range, or the disk is too small

; fs_load reg, var: reg = the 64-bit variable `var`
        .macro  fs_load reg, var
        li      \reg, \var
        ld64    \reg, [\reg]
        .endm

        .text

; fs_disk_result: turn a DISK_* status in r1 into 0 or FSE_DISK
fs_disk_result:
        cmpi    r1, DISK_OK
        beq     fdr_done
        li      r1, FSE_DISK
fdr_done:
        ret

; fs_mount: read and check the superblock, then read the directory.
fs_mount:
        enter
        li      r1, 0
        li      r2, FS_SB
        li      r3, 1
        call    disk_read
        call    fs_disk_result
        cmpi    r1, 0
        bne     fsm_out
        li      r2, FS_SB
        ld64    r3, [r2]
        li      r4, FS_MAGIC
        cmp     r3, r4
        bne     fsm_nofs
        ld64    r6, [r2 + 16]           ; r6 = directory sectors, 1..FS_MAX_DIR
        cmpi    r6, 1
        bltu    fsm_bad
        cmpi    r6, FS_MAX_DIR + 1
        bgeu    fsm_bad
        ld64    r7, [r2 + 24]           ; r7 = first data sector, must be 1 + directory
        mov     r4, r6
        addi    r4, 1
        cmp     r4, r7
        bne     fsm_bad
        ld64    r8, [r2 + 8]            ; r8 = total sectors: at least that, at most the disk's
        cmp     r8, r7
        bltu    fsm_bad
        call    disk_capacity           ; clobbers r1, r4, r5 only
        cmp     r1, r8
        bltu    fsm_bad
        li      r2, fs_total
        st64    [r2], r8
        li      r2, fs_dir_sectors
        st64    [r2], r6
        li      r2, fs_data_start
        st64    [r2], r7
        li      r1, 1
        li      r2, FS_DIR
        mov     r3, r6
        call    disk_read
        call    fs_disk_result
fsm_out:
        leave
fsm_nofs:
        li      r1, FSE_NOFS
        leave
fsm_bad:
        li      r1, FSE_DAMAGED
        leave

; fs_find: r1 = name. Returns the address of its directory entry in r1, or 0. Not a status.
fs_find:
        fs_load r3, fs_dir_sectors
        shli    r3, 4                   ; entries = sectors * 16
        li      r2, FS_DIR
fsf_loop:
        cmpi    r3, 0
        beq     fsf_none
        ld8     r4, [r2]
        cmpi    r4, 0
        beq     fsf_next                ; a free entry
        mov     r5, r1
        mov     r6, r2
fsf_cmp:
        ld8     r7, [r5]
        ld8     r8, [r6]
        cmp     r7, r8
        bne     fsf_next
        cmpi    r7, 0
        beq     fsf_found               ; both names ended together
        addi    r5, 1
        addi    r6, 1
        jmp     fsf_cmp
fsf_next:
        addi    r2, FS_ENTRY
        addi    r3, -1
        jmp     fsf_loop
fsf_found:
        mov     r1, r2
        ret
fsf_none:
        li      r1, 0
        ret

; fs_free_entry: the first free directory entry in r1, or 0 if there is none.
fs_free_entry:
        fs_load r3, fs_dir_sectors
        shli    r3, 4
        li      r1, FS_DIR
ffe_loop:
        cmpi    r3, 0
        beq     ffe_none
        ld8     r2, [r1]
        cmpi    r2, 0
        beq     ffe_ret
        addi    r1, FS_ENTRY
        addi    r3, -1
        jmp     ffe_loop
ffe_none:
        li      r1, 0
ffe_ret:
        ret

; fs_valid_name: r1 = name. Returns 1 in r1 if it is a valid file name, else 0.
fs_valid_name:
        ld8     r2, [r1]
        mov     r3, r2
        ori     r3, 32                  ; fold to lower case
        addi    r3, -97
        cmpi    r3, 26
        bltu    fvn_start               ; starts with a letter
        cmpi    r2, '_'
        bne     fvn_bad
fvn_start:
        li      r4, 0                   ; length so far
fvn_loop:
        ld8     r2, [r1]
        cmpi    r2, 0
        beq     fvn_end
        mov     r3, r2
        ori     r3, 32
        addi    r3, -97
        cmpi    r3, 26
        bltu    fvn_ok                  ; a letter
        mov     r3, r2
        addi    r3, -48
        cmpi    r3, 10
        bltu    fvn_ok                  ; a digit
        cmpi    r2, '.'
        beq     fvn_ok
        cmpi    r2, '_'
        beq     fvn_ok
        cmpi    r2, '-'
        bne     fvn_bad
fvn_ok:
        addi    r1, 1
        addi    r4, 1
        jmp     fvn_loop
fvn_end:
        cmpi    r4, 16
        bgeu    fvn_bad                 ; longer than 15
        li      r1, 1
        ret
fvn_bad:
        li      r1, 0
        ret

; fs_free: the number of free data sectors, in r1. Not a status.
fs_free:
        fs_load r1, fs_total
        fs_load r2, fs_data_start
        sub     r1, r2
        li      r2, FS_DIR
        fs_load r3, fs_dir_sectors
        shli    r3, 4
ff_loop:
        cmpi    r3, 0
        beq     ff_done
        ld8     r4, [r2]
        cmpi    r4, 0
        beq     ff_next
        ld64    r4, [r2 + 24]
        addi    r4, 511
        shri    r4, 9                   ; sectors this file takes
        sub     r1, r4
ff_next:
        addi    r2, FS_ENTRY
        addi    r3, -1
        jmp     ff_loop
ff_done:
        ret

; fs_alloc: r1 = sectors needed. Returns the lowest start sector where that many fit between the
; existing files, or -1 if they do not fit. Not a status.
fs_alloc:
        fs_load r2, fs_data_start       ; r2 = candidate start
        mov     r9, r1                  ; r9 = sectors needed
        cmpi    r9, 0
        beq     fa_check
fa_pass:
        li      r8, 0                   ; did the candidate move this pass?
        li      r3, FS_DIR
        fs_load r4, fs_dir_sectors
        shli    r4, 4
fa_loop:
        cmpi    r4, 0
        beq     fa_endpass
        ld8     r5, [r3]
        cmpi    r5, 0
        beq     fa_next
        ld64    r5, [r3 + 24]
        addi    r5, 511
        shri    r5, 9
        cmpi    r5, 0
        beq     fa_next                 ; an empty file takes no sectors
        ld64    r6, [r3 + 16]           ; r6 = its first sector
        add     r5, r6                  ; r5 = just past its last
        cmp     r2, r5
        bgeu    fa_next                 ; the candidate starts after it
        mov     r7, r2
        add     r7, r9                  ; r7 = just past the candidate's last
        cmp     r6, r7
        bgeu    fa_next                 ; the candidate ends before it starts
        mov     r2, r5                  ; they overlap: move past that file
        li      r8, 1
fa_next:
        addi    r3, FS_ENTRY
        addi    r4, -1
        jmp     fa_loop
fa_endpass:
        cmpi    r8, 0
        bne     fa_pass                 ; moved: earlier files may be in the way now
fa_check:
        mov     r7, r2
        add     r7, r9
        fs_load r6, fs_total
        cmp     r6, r7
        bltu    fa_none                 ; runs past the end of the file system
        mov     r1, r2
        ret
fa_none:
        li      r1, -1
        ret

; fs_clear_entry: r1 = a directory entry. Make it free (all zeros, as the host does).
fs_clear_entry:
        st64    [r1], r0
        st64    [r1 + 8], r0
        st64    [r1 + 16], r0
        st64    [r1 + 24], r0
        ret

; fs_sync: write the directory back to the disk.
fs_sync:
        enter
        fs_load r3, fs_dir_sectors
        li      r1, 1
        li      r2, FS_DIR
        call    disk_write
        call    fs_disk_result
        leave

; fs_read: r1 = a directory entry, r2 = RAM address. Read the whole file there: a whole number
; of sectors, so a file that is not a multiple of 512 bytes brings some trailing bytes.
fs_read:
        enter
        ld64    r3, [r1 + 24]
        ld64    r1, [r1 + 16]
        addi    r3, 511
        shri    r3, 9                   ; sectors
        cmpi    r3, 0
        beq     fsr_empty
        call    disk_read
        call    fs_disk_result
        leave
fsr_empty:
        li      r1, 0
        leave

; fs_remove: r1 = a directory entry. Delete the file.
fs_remove:
        enter
        call    fs_clear_entry
        call    fs_sync
        leave

; fs_create: r1 = name, r2 = RAM address of the data, r3 = size in bytes. Create the file, or
; replace one with the same name. The data is written before the directory, and the unused tail
; of the last sector is zeros. A failure that is found before anything is written (bad name, full
; directory, no room) changes nothing on the disk.
fs_create:
        enter
        push2   r10, r11
        push2   r12, r13
        mov     r10, r1                 ; name
        mov     r11, r2                 ; data
        mov     r12, r3                 ; size
        call    fs_valid_name
        cmpi    r1, 0
        beq     fcr_badname
        mov     r1, r10
        call    fs_find
        cmpi    r1, 0
        beq     fcr_noold
        call    fs_clear_entry          ; the old file goes, so its sectors can be reused
fcr_noold:
        call    fs_free_entry
        cmpi    r1, 0
        beq     fcr_dirfull
        mov     r13, r1                 ; r13 = the entry to fill in
        mov     r1, r12
        addi    r1, 511
        shri    r1, 9
        call    fs_alloc
        cmpi    r1, -1
        beq     fcr_full
        st64    [r13 + 16], r1
        st64    [r13 + 24], r12
        st64    [r13], r0               ; the name field is zero-filled, then the characters go in
        st64    [r13 + 8], r0
        mov     r2, r10
        mov     r3, r13
fcr_copy:
        ld8     r4, [r2]
        cmpi    r4, 0
        beq     fcr_data
        st8     [r3], r4
        addi    r2, 1
        addi    r3, 1
        jmp     fcr_copy
fcr_data:
        mov     r3, r12
        shri    r3, 9                   ; the whole sectors go straight from RAM
        cmpi    r3, 0
        beq     fcr_tail
        ld64    r1, [r13 + 16]
        mov     r2, r11
        call    disk_write
        call    fs_disk_result
        cmpi    r1, 0
        bne     fcr_out
fcr_tail:
        mov     r4, r12
        andi    r4, 511                 ; a partial last sector is zero-padded in a scratch sector,
        cmpi    r4, 0                   ; so the disk never gets whatever follows the data in RAM
        beq     fcr_dir
        li      r1, FS_IO
        li      r2, DISK_SECTOR_SIZE
        call    fs_zero
        mov     r5, r12
        shri    r5, 9
        shli    r5, 9
        add     r5, r11                 ; r5 = the tail in RAM
        li      r6, FS_IO
fcr_tcopy:
        cmpi    r4, 0
        beq     fcr_twrite
        ld8     r7, [r5]
        st8     [r6], r7
        addi    r5, 1
        addi    r6, 1
        addi    r4, -1
        jmp     fcr_tcopy
fcr_twrite:
        ld64    r1, [r13 + 16]
        mov     r2, r12
        shri    r2, 9
        add     r1, r2                  ; the sector after the whole ones
        li      r2, FS_IO
        li      r3, 1
        call    disk_write
        call    fs_disk_result
        cmpi    r1, 0
        bne     fcr_out
fcr_dir:
        call    fs_sync
        jmp     fcr_out
fcr_badname:
        li      r1, FSE_NAME
        jmp     fcr_out
fcr_dirfull:
        li      r1, FSE_DIRFULL
        jmp     fcr_out
fcr_full:
        li      r1, FSE_FULL
fcr_out:
        pop2    r12, r13
        pop2    r10, r11
        leave

; fs_zero: zero r2 bytes (a multiple of 8) at r1.
fs_zero:
        cmpi    r2, 0
        beq     fz_done
        st64    [r1], r0
        addi    r1, 8
        addi    r2, -8
        jmp     fs_zero
fz_done:
        ret

; fs_mkfs: r1 = directory sectors (1..FS_MAX_DIR). Format the disk, using all of it. Whatever file
; system was there is gone (only the superblock and directory sectors are written).
fs_mkfs:
        enter
        push2   r10, r11
        mov     r10, r1
        cmpi    r10, 1
        bltu    fmk_size
        cmpi    r10, FS_MAX_DIR + 1
        bgeu    fmk_size
        call    disk_capacity
        mov     r11, r1                 ; r11 = sectors on the disk
        mov     r2, r10
        addi    r2, 2                   ; the superblock, the directory, and room for a file
        cmp     r11, r2
        bltu    fmk_size
        li      r1, FS_SB
        li      r2, DISK_SECTOR_SIZE
        call    fs_zero
        li      r1, FS_DIR
        mov     r2, r10
        shli    r2, 9
        call    fs_zero
        li      r2, FS_SB
        li      r3, FS_MAGIC
        st64    [r2], r3
        st64    [r2 + 8], r11
        st64    [r2 + 16], r10
        mov     r3, r10
        addi    r3, 1
        st64    [r2 + 24], r3
        li      r1, 0
        li      r2, FS_SB
        li      r3, 1
        call    disk_write
        call    fs_disk_result
        cmpi    r1, 0
        bne     fmk_out
        li      r1, 1
        li      r2, FS_DIR
        mov     r3, r10
        call    disk_write
        call    fs_disk_result
        jmp     fmk_out
fmk_size:
        li      r1, FSE_SIZE
fmk_out:
        pop2    r10, r11
        leave

        .data
fs_total:       .quad 0                 ; set by fs_mount
fs_dir_sectors: .quad 0
fs_data_start:  .quad 0
