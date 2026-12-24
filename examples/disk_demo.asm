; A boot counter that survives between runs, because it lives on the disk. Try:
;   vcomp run examples/disk_demo.asm --disk demo.img --disk-size 64K
; Run it again (without --disk-size, or with the same one): the count goes up.
        .equ    MAGIC, 0x4b534944           ; "DISK" little-endian: marks a sector we wrote

        call    disk_capacity
        cmpi    r1, 0
        beq     no_disk
        st64    [r0 + CON_UDEC], r1
        li      r2, msg_sectors
        call    puts

        li      r1, 0                       ; read sector 0
        li      r2, sector
        li      r3, 1
        call    disk_read
        cmpi    r1, DISK_OK
        bne     failed

        li      r6, sector
        ld64    r4, [r6]
        li      r7, 0                       ; boots so far
        cmpi    r4, MAGIC
        bne     fresh
        ld64    r7, [r6 + 8]
        jmp     count
fresh:  li      r2, msg_fresh
        call    puts
count:  addi    r7, 1
        li      r4, MAGIC
        st64    [r6], r4
        st64    [r6 + 8], r7
        li      r1, 0                       ; write it back
        mov     r2, r6
        li      r3, 1
        call    disk_write
        cmpi    r1, DISK_OK
        bne     failed

        li      r2, msg_boot
        call    puts
        st64    [r0 + CON_UDEC], r7
        call    newline
        halt

no_disk:
        li      r2, msg_none
        call    puts
        li      r1, 1
        st64    [r0 + SYS_EXIT], r1
failed: st64    [r0 + CON_UDEC], r1         ; the DISK_E_* status
        li      r2, msg_failed
        call    puts
        li      r1, 2
        st64    [r0 + SYS_EXIT], r1

        .include "lib/console.asm"
        .include "lib/disk.asm"

        .data
msg_sectors: .string " sectors on the disk\n"
msg_fresh:   .string "fresh disk, writing a new counter\n"
msg_boot:    .string "this is run number "
msg_none:    .string "no disk: run with --disk FILE --disk-size 64K\n"
msg_failed:  .string " is the disk error\n"
sector:      .space 512
