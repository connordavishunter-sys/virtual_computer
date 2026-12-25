; Four channels of sound: a melody on the square wave, a bass line on the triangle wave, a broken chord
; on the sawtooth, and drums on noise. Try:
;   vcomp run examples/audio_demo.asm --audio              # play it (needs paplay, pw-cat, aplay or ffplay)
;   vcomp run examples/audio_demo.asm --wav demo.wav       # or write it to a file
; The program only queues the notes and exits; the notes still queued when it ends are played out.
        .include "lib/macros.asm"
        .include "lib/notes.asm"

        print   "queueing four channels... "
        li      r1, song
        notes_count r2, melody, melody_end
        notes_count r3, bass, bass_end
        notes_count r4, arp, arp_end
        notes_count r5, drums, drums_end
        call    audio_play
        cmpi    r1, AUDIO_OK
        bne     failed
        println "done"
        halt
failed: println "the sound device refused the notes"
        li      r1, 1
        st8     [r0 + SYS_EXIT], r1

        .include "lib/console.asm"
        .include "lib/audio.asm"

; Each channel's notes start on an 8 KiB boundary: together they are the 32 KiB buffer.
        .data
        .align  8192
song:
melody:                                 ; Ode to Joy, square wave
        note    E4, SQR, Q
        note    E4, SQR, Q
        note    F4, SQR, Q
        note    G4, SQR, Q
        note    G4, SQR, Q
        note    F4, SQR, Q
        note    E4, SQR, Q
        note    D4, SQR, Q
        note    C4, SQR, Q
        note    C4, SQR, Q
        note    D4, SQR, Q
        note    E4, SQR, Q
        note    E4, SQR, DQ
        note    D4, SQR, E
        note    D4, SQR, H
melody_end:

        .align  8192
bass:                                   ; triangle wave, two notes a bar
        note    C3, TRI, H
        note    G3, TRI, H
        note    G3, TRI, H
        note    D3, TRI, H
        note    C3, TRI, H
        note    G3, TRI, H
        note    G3, TRI, H
        note    C3, TRI, H
bass_end:

        .align  8192
arp:                                    ; sawtooth, eight notes: C E G E, B D G D, C E G E, B D G D
        .macro  arpeggio a, b, c
        note    \a, SAW, E
        note    \b, SAW, E
        note    \c, SAW, E
        note    \b, SAW, E
        note    \a, SAW, E
        note    \b, SAW, E
        note    \c, SAW, E
        note    \b, SAW, E
        .endm
        arpeggio C4, E4, G4
        arpeggio B3, D4, G4
        arpeggio C4, E4, G4
        arpeggio B3, D4, G4
arp_end:

        .align  8192
drums:                                  ; noise: a low thump on beats 1 and 3, a short hiss on 2 and 4
        .macro  drum_bar
        note    100, NSE, S
        note    REST, NSE, Q - S
        note    4000, NSE, S
        note    REST, NSE, Q - S
        note    100, NSE, S
        note    REST, NSE, Q - S
        note    4000, NSE, S
        note    REST, NSE, Q - S
        .endm
        drum_bar
        drum_bar
        drum_bar
        drum_bar
drums_end:
