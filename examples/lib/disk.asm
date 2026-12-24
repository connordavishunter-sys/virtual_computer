; Disk routines, pulled in with .include (after the main code; see lib/console.asm).
; They build a command block in RAM and store its address to DISK_CMD, so the main program
; never has to. Every routine returns its result in r1 and clobbers r1, r4 and r5.
        .text
; disk_read:  r1 = first sector, r2 = RAM address, r3 = sector count; reads 512 * r3 bytes.
;             Returns the status in r1 (DISK_OK = 0 on success).
; disk_write: the same, but writes RAM to the disk
disk_read:
        li      r4, DISK_READ
        jmp     disk_io
disk_write:
        li      r4, DISK_WRITE
disk_io:
        li      r5, disk_block
        st64    [r5 + DISK_D_OP], r4
        st64    [r5 + DISK_D_SECTOR], r1
        st64    [r5 + DISK_D_ADDR], r2
        st64    [r5 + DISK_D_COUNT], r3
        st64    [r0 + DISK_CMD], r5     ; runs the command
        ld64    r1, [r5 + DISK_D_STATUS]
        ret

; disk_capacity: returns the disk's size in sectors in r1 (0 if no disk is attached)
disk_capacity:
        li      r5, disk_block
        li      r4, DISK_INFO
        st64    [r5 + DISK_D_OP], r4
        st64    [r5 + DISK_D_COUNT], r0
        st64    [r0 + DISK_CMD], r5
        ld64    r1, [r5 + DISK_D_CAPACITY]
        ret

        .data
disk_block: .space 48
