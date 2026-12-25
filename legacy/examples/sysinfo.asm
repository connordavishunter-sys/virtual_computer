; Show the machine's RAM size (set by --ram) and the host's Unix time.
        li      r2, s_ram
        call    puts
        ramsize r2
        st64    [r0 + CON_DEC], r2
        call    newline

        li      r2, s_time
        call    puts
        time    r2
        st64    [r0 + CON_DEC], r2
        call    newline

        li      r2, s_ms
        call    puts
        timems  r2
        st64    [r0 + CON_DEC], r2
        call    newline

        li      r2, s_hex
        call    puts
        li      r2, 0xDEADBEEF
        st64    [r0 + CON_HEX], r2
        call    newline
        halt

puts:   ld8     r3, [r2]
        cmpi    r3, 0
        beq     puts_done
        st8     [r0 + CON_OUT], r3
        addi    r2, 1
        jmp     puts
puts_done:
        ret

newline:
        li      r3, 10
        st8     [r0 + CON_OUT], r3
        ret

s_ram:  .string "RAM bytes:      "
s_time: .string "Unix seconds:   "
s_ms:   .string "Unix millis:    "
s_hex:  .string "Hex output:     "
