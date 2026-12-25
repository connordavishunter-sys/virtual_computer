\ prelude.fs - the library of words written in Forth. forth.asm embeds this file and
\ interprets it when it starts, so everything here is compiled to machine code like your own words.
\ The kernel (forth.asm) has the stack and memory primitives, arithmetic, comparison, the compiler
\ and the control-flow words; this file builds the rest on them.

\ ---- constants and small stack words
: BL 32 ;
: TRUE -1 ;
: FALSE 0 ;
: NIP ( a b -- b ) SWAP DROP ;
: TUCK ( a b -- b a b ) SWAP OVER ;
: 2DUP ( a b -- a b a b ) OVER OVER ;
: 2DROP ( a b -- ) DROP DROP ;
: 2SWAP ( a b c d -- c d a b ) ROT >R ROT R> ;
: 2OVER ( a b c d -- a b c d a b ) >R >R 2DUP R> R> 2SWAP ;

\ ---- arithmetic
: 0> ( n -- flag ) 0 > ;
: 0<> ( n -- flag ) 0= 0= ;
: ABS ( n -- u ) DUP 0< IF NEGATE THEN ;
: MIN ( a b -- a|b ) 2DUP > IF SWAP THEN DROP ;
: MAX ( a b -- a|b ) 2DUP < IF SWAP THEN DROP ;
: WITHIN ( n lo hi -- flag ) OVER - >R - R> U< ;
: */ ( a b c -- a*b/c ) >R * R> / ;       \ the product must fit in 64 bits

\ ---- memory
: CELL 8 ;
: CHARS ( n -- n ) ;
: CHAR+ ( addr -- addr+1 ) 1+ ;
: ALIGN ;
: ALIGNED ( addr -- addr ) ;
: 2@ ( addr -- lo hi ) DUP CELL+ @ SWAP @ ;
: 2! ( lo hi addr -- ) SWAP OVER ! CELL+ ! ;
: ERASE ( addr n -- ) 0 FILL ;
: BLANK ( addr n -- ) 32 FILL ;
: VARIABLE ( "name" -- ) CREATE 0 , ;
: CONSTANT ( n "name" -- ) CREATE , DOES> @ ;

\ ---- numbers in other bases
: HEX 16 BASE ! ;
: DECIMAL 10 BASE ! ;
: BINARY 2 BASE ! ;

\ ---- output
: SPACE ( -- ) 32 EMIT ;
: SPACES ( n -- ) 0 MAX 0 ?DO SPACE LOOP ;
: ? ( addr -- ) @ . ;
: .S ( -- ) 60 EMIT DEPTH 0 .R 62 EMIT SPACE
    DEPTH 0 ?DO DEPTH 1- I - PICK . LOOP ;

\ ---- CASE ... OF ... ENDOF ... ENDCASE
: CASE ( -- 0 ) 0 ; IMMEDIATE
: OF ( -- orig ) POSTPONE OVER POSTPONE = POSTPONE IF POSTPONE DROP ; IMMEDIATE
: ENDOF ( orig -- orig' ) POSTPONE ELSE ; IMMEDIATE
: ENDCASE ( 0 orig... -- ) POSTPONE DROP BEGIN ?DUP WHILE POSTPONE THEN REPEAT ; IMMEDIATE

\ ---- memory dump:  addr len DUMP
: .2H ( n -- ) DUP 16 U< IF 48 EMIT THEN U. ;
: .BYTES ( addr n -- ) 0 ?DO DUP I + C@ .2H LOOP DROP ;
: .CHARS ( addr n -- )
    0 ?DO DUP I + C@ DUP 32 < OVER 126 > OR IF DROP 46 THEN EMIT LOOP DROP ;
: DUMP-ROW ( addr n -- )                  \ n is at most 16
    OVER 5 U.R 58 EMIT SPACE
    2DUP .BYTES
    DUP 16 SWAP - 3 * SPACES
    124 EMIT .CHARS 124 EMIT CR ;
: DUMP ( addr len -- )
    BASE @ >R HEX
    BEGIN DUP 0> WHILE
        OVER OVER 16 MIN DUMP-ROW
        SWAP 16 + SWAP 16 -
    REPEAT
    2DROP R> BASE ! ;
