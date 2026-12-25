; Framebuffer demo: a 64x48 animated pattern. Try:  vcomp tui examples/fb_demo.asm --run
;
; The display reads pixels straight from RAM. Tell it where (FB_BASE), how big (FB_WIDTH,
; FB_HEIGHT) and switch it on (FB_CTRL); every pixel is 32 bits, 0x00RRGGBB, row by row.
; The loop redraws on every PIT tick and sleeps in wfi in between.
        .equ    W, 64
        .equ    H, 48
        .equ    FB, 0x4000              ; W * H * 4 = 12288 bytes of pixels

        li      r1, FB
        st64    [r0 + FB_BASE], r1
        li      r1, W
        st64    [r0 + FB_WIDTH], r1
        li      r1, H
        st64    [r0 + FB_HEIGHT], r1
        li      r1, FB_ENABLE
        st64    [r0 + FB_CTRL], r1

        li      r1, on_tick
        st64    [r0 + VEC_PIT], r1
        li      r1, 33                  ; ~30 frames a second
        pit     r1
        ei

        li      r10, 0                  ; r10 = frame number
frame:  call    draw
        addi    r10, 1
        li      r2, ticked
        st64    [r2], r0
wait:   wfi
        li      r2, ticked
        ld64    r3, [r2]
        cmpi    r3, 0
        beq     wait
        jmp     frame

on_tick:
        push    r2
        push    r3
        li      r2, ticked
        li      r3, 1
        st64    [r2], r3
        pop     r3
        pop     r2
        iret

; draw: fill the screen. blue = (x ^ y) + 4t, green = 5y + 2t, red = 4x + t (each mod 256)
draw:   li      r1, FB
        li      r4, 0                   ; y
row:    li      r5, 0                   ; x
col:    mov     r6, r5
        xor     r6, r4
        mov     r7, r10
        shli    r7, 2
        add     r6, r7
        andi    r6, 0xff                ; blue
        mov     r7, r4
        li      r8, 5
        mul     r7, r8
        mov     r8, r10
        shli    r8, 1
        add     r7, r8
        andi    r7, 0xff
        shli    r7, 8
        or      r6, r7                  ; + green
        mov     r7, r5
        shli    r7, 2
        add     r7, r10
        andi    r7, 0xff
        shli    r7, 16
        or      r6, r7                  ; + red
        st32    [r1], r6
        addi    r1, 4
        addi    r5, 1
        cmpi    r5, W
        bne     col
        addi    r4, 1
        cmpi    r4, H
        bne     row
        ret

        .data
ticked: .quad   0
