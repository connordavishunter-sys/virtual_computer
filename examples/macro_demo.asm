; Macros: FizzBuzz and a sum, written with the macros in lib/macros.asm. Try:
;   vcomp run examples/macro_demo.asm
; `vcomp asm examples/macro_demo.asm --symbols` lists the labels `print` made with \@ (str5, str6, ...).
        .include "lib/macros.asm"       ; first: a macro must be defined before it is used

        li      r10, 1                  ; r10 = n, 1..15
loop:
        bdiv    r10, 15, fizzbuzz
        bdiv    r10, 3, fizz
        bdiv    r10, 5, buzz
        print_dec r10
        jmp     next
fizzbuzz:
        print   "fizzbuzz"
        jmp     next
fizz:   print   "fizz"
        jmp     next
buzz:   print   "buzz"
next:   beqi    r10, 15, done
        putc    ' '
        inc     r10
        jmp     loop
done:   call    newline

        print   "sum of 1..10 = "
        clr     r4
        li      r5, 1
sum:    add     r4, r5
        inc     r5
        blti    r5, 11, sum
        print_dec r4
        call    newline
        exit

        .include "lib/console.asm"
