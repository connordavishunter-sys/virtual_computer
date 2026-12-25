\ fizzbuzz.fs - run it with   INCLUDE fizzbuzz.fs   then   30 FIZZBUZZ

: FIZZ? ( n -- flag ) 3 MOD 0= ;
: BUZZ? ( n -- flag ) 5 MOD 0= ;

: FIZZBUZZ ( n -- )          \ the numbers 1 to n
    1+ 1 ?DO
        I FIZZ? I BUZZ? 2DUP AND IF ." FizzBuzz" ELSE
            OVER IF ." Fizz" ELSE
                DUP IF ." Buzz" ELSE I . THEN
            THEN
        THEN
        2DROP SPACE
    LOOP CR ;
