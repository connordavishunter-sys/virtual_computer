; Sound routines, pulled in with .include (after the main code; see lib/console.asm). They build a
; command block in RAM and store its address to AUDIO_CMD. Registers are named in each comment.
        .text
; audio_play: r1 = a buffer of four 8 KiB sections, one per channel (see lib/notes.asm);
;             r2, r3, r4, r5 = how many notes to queue from sections 0, 1, 2, 3.
;             Returns the status in r1 (AUDIO_OK = 0; AUDIO_E_FULL if a ring has too little room, in
;             which case nothing was queued). Clobbers r1 and r6.
audio_play:
        li      r6, audio_block
        st64    [r6 + AUDIO_D_ADDR], r1
        st64    [r6 + AUDIO_D_COUNT], r2
        st64    [r6 + AUDIO_D_COUNT + 8], r3
        st64    [r6 + AUDIO_D_COUNT + 16], r4
        st64    [r6 + AUDIO_D_COUNT + 24], r5
        li      r1, AUDIO_PLAY
        jmp     audio_cmd

; audio_stop: silence everything and empty the rings. Clobbers r1 and r6.
audio_stop:
        li      r1, AUDIO_STOP
        jmp     audio_cmd

; audio_busy: r1 = a bit mask: bit c is set while channel c is sounding or has notes queued.
;             The free space in each ring is left in audio_block + AUDIO_D_FREE. Clobbers r6.
audio_busy:
        li      r1, AUDIO_INFO
        li      r6, audio_block
        st64    [r6 + AUDIO_D_OP], r1
        st64    [r0 + AUDIO_CMD], r6
        ld64    r1, [r6 + AUDIO_D_BUSY]
        ret

; audio_wait: return when every channel has finished (it polls, so it keeps the CPU busy).
audio_wait:
        push    lr
audio_wait_loop:
        call    audio_busy
        cmpi    r1, 0
        bne     audio_wait_loop
        pop     lr
        ret

audio_cmd:                              ; r1 = the operation
        li      r6, audio_block
        st64    [r6 + AUDIO_D_OP], r1
        st64    [r0 + AUDIO_CMD], r6    ; runs the command
        ld64    r1, [r6 + AUDIO_D_STATUS]
        ret

        .data
audio_block: .space 96
