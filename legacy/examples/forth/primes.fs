\ primes.fs - a sieve of Eratosthenes.   INCLUDE primes.fs   then   100 PRIMES

VARIABLE SIEVE-SIZE
CREATE SIEVE 4096 ALLOT           \ one byte per number: 0 = still prime

: SIEVE-INIT ( n -- ) DUP SIEVE-SIZE ! SIEVE SWAP ERASE ;
: CROSS-OUT ( p -- )              \ mark the multiples of p, starting at p*p
    DUP DUP * BEGIN DUP SIEVE-SIZE @ < WHILE
        1 OVER SIEVE + C!
        OVER +
    REPEAT 2DROP ;

: PRIMES ( n -- )                 \ print the primes below n (at most 4096)
    DUP 4096 > IF DROP ." too big" CR EXIT THEN
    DUP SIEVE-INIT
    2 DO
        SIEVE I + C@ 0= IF I . I CROSS-OUT THEN
    LOOP CR ;
