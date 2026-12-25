\ music.fs - the sound device from Forth.   INCLUDE music.fs   then try:
\     0 440 SQUARE 17640 NOTE   0 523 SQUARE 17640 NOTE   PLAY
\ (run the Forth with --audio to hear it, or --wav FILE to record it; see "Sound" in the README)
\ NOTE adds a note to a channel's section of the song; PLAY queues the whole song.

$F8 CONSTANT AUDIO-CMD
$0000 CONSTANT TRIANGLE   $4000 CONSTANT SQUARE   $8000 CONSTANT SAWTOOTH   $C000 CONSTANT NOISE
8192 CONSTANT SECTION                       \ bytes per channel: 2048 notes

CREATE SONG 32768 ALLOT                     \ four sections, one per channel
CREATE COUNTS 4 CELLS ALLOT                 \ how many notes each section holds so far
CREATE BLK 12 CELLS ALLOT                   \ the command block

: NEW-SONG ( -- ) COUNTS 4 CELLS ERASE ;
NEW-SONG

: SLOT ( ch -- addr ) DUP CELLS COUNTS + @ 4 * SWAP SECTION * + SONG + ;

VARIABLE CH   VARIABLE TONE   VARIABLE LEN
: NOTE ( ch hz instrument samples -- )      \ samples: 44100 a second, at most 65535
    LEN ! + TONE ! CH !
    TONE @ 255 AND         CH @ SLOT     C!
    TONE @ 8 RSHIFT        CH @ SLOT 1+  C!
    LEN @ 255 AND          CH @ SLOT 2 + C!
    LEN @ 8 RSHIFT         CH @ SLOT 3 + C!
    1 CH @ CELLS COUNTS + +! ;
: REST ( ch samples -- ) 0 TRIANGLE ROT ROT NOTE ;   \ a note of no pitch

: COMMAND ( op -- status ) BLK ! BLK AUDIO-CMD ! BLK 8 + @ ;
: PLAY ( -- status )                        \ queue the song; 0 means it was accepted
    SONG BLK 16 + !
    4 0 DO COUNTS I CELLS + @ BLK 24 + I CELLS + ! LOOP
    1 COMMAND ;
: STOP ( -- ) 2 COMMAND DROP ;
: BUSY ( -- mask ) 0 COMMAND DROP BLK 88 + @ ;   \ bit c is set while channel c is sounding
: WAIT ( -- ) BEGIN BUSY 0= UNTIL ;

\ a few notes to start with: DEMO plays a C major scale on a square wave over a drone
: SCALE-NOTE ( hz -- ) 0 SWAP SQUARE 8820 NOTE ;
: DEMO ( -- )
    NEW-SONG
    262 SCALE-NOTE  294 SCALE-NOTE  330 SCALE-NOTE  349 SCALE-NOTE
    392 SCALE-NOTE  440 SCALE-NOTE  494 SCALE-NOTE  523 SCALE-NOTE
    1 131 TRIANGLE 35280 NOTE   1 196 TRIANGLE 35280 NOTE
    PLAY . ;
