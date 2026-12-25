; notes.asm - note names, durations and the `note` macro for the sound device. This file emits nothing
; by itself, and it must come before the notes are written (include it at the top of a program):
;       .include "lib/notes.asm"
; A note is 4 bytes: a tone (the frequency in Hz in the low 12 bits, the instrument in the top two)
; and a duration in samples (44100 a second, at most 65535, which is 1.49 s). Write them in a
; section of a buffer, one section per channel, 8 KiB apart (see the README, "Sound"):
;       note    C4, SQR, Q          ; middle C on the square wave for a quarter note
;       note    REST, TRI, E        ; an eighth note of silence

; ---- instruments (the same as AUDIO_TRIANGLE ... AUDIO_NOISE)
        .equ    TRI, AUDIO_TRIANGLE
        .equ    SQR, AUDIO_SQUARE
        .equ    SAW, AUDIO_SAW
        .equ    NSE, AUDIO_NOISE        ; the frequency is how fast the noise changes: low rumbles, high hisses

; ---- durations in samples, at 150 beats a minute (a quarter note is 400 ms)
        .equ    S, 4410                 ; sixteenth: 100 ms
        .equ    E, 8820                 ; eighth
        .equ    Q, 17640                ; quarter
        .equ    DQ, 26460               ; dotted quarter
        .equ    H, 35280                ; half
        .equ    DH, 52920               ; dotted half (a whole note, 70560, does not fit: use H + H)

; ---- pitches in Hz, equal temperament, rounded
        .equ    REST, 0
        .equ    C3, 131
        .equ    D3, 147
        .equ    E3, 165
        .equ    F3, 175
        .equ    G3, 196
        .equ    A3, 220
        .equ    B3, 247
        .equ    C4, 262
        .equ    Cs4, 277
        .equ    D4, 294
        .equ    Ds4, 311
        .equ    E4, 330
        .equ    F4, 349
        .equ    Fs4, 370
        .equ    G4, 392
        .equ    Gs4, 415
        .equ    A4, 440
        .equ    As4, 466
        .equ    B4, 494
        .equ    C5, 523
        .equ    D5, 587
        .equ    E5, 659
        .equ    F5, 698
        .equ    G5, 784
        .equ    A5, 880
        .equ    B5, 988
        .equ    C6, 1047

; note pitch, instrument, samples: one 4-byte note
        .macro  note pitch, inst, len
        .half   \pitch + \inst
        .half   \len
        .endm

; notes_count rd, first, end: rd = the number of notes between two labels (what audio_play wants)
        .macro  notes_count rd, first, end
        li      \rd, \end - \first
        shri    \rd, 2
        .endm
