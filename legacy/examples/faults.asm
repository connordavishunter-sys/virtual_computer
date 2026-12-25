; Fault vectors and traps.
;
; The vector table lives at address 0: one handler address per vector (0 = none).
; VEC_* are predefined constants for the table entry addresses. On entry to a handler the
; CPU pushes pc and flags ([sp] = flags, [sp+8] = pc) and disables interrupts; iret pops them.
; For a fault the saved pc is the faulting instruction, so a handler that wants to carry on
; elsewhere overwrites [sp+8]. For a trap it is the next instruction, so iret just returns.
; Memory words FAULT_ARG and FAULT_VEC describe the cause (address, opcode byte, ...).
; These handlers freely clobber r2-r4, which this demo does not rely on.

        li      r1, on_trap0
        st64    [r0 + VEC_TRAP0], r1
        li      r1, on_divide
        st64    [r0 + VEC_DIVIDE], r1
        li      r1, on_memory
        st64    [r0 + VEC_MEMORY], r1
        li      r1, on_illegal
        st64    [r0 + VEC_ILLEGAL], r1

        ; 1. trap 0 used as a custom system call: doubles r2 and returns
        li      r2, 21
        trap    0
        st64    [r0 + CON_DEC], r2      ; 42
        call    newline

        ; 2. division by zero -> handler redirects execution to `after_div`
        li      r2, 1
        li      r3, 0
        divu    r2, r3
        li      r2, s_missed            ; skipped by the handler
        call    puts
after_div:

        ; 3. out-of-range load -> handler prints the bad address, then resumes after it
        li      r2, 0x7000000
        ld8     r3, [r2]
after_mem:

        ; 4. an illegal instruction (opcode byte 0xFF) -> handler skips one byte
        .byte   0xFF
        li      r2, s_ok
        call    puts
        halt

on_trap0:
        add     r2, r2
        iret

on_divide:
        li      r2, s_div
        call    puts
        li      r4, after_div
        st64    [sp + 8], r4    ; change the saved pc
        iret

on_memory:
        li      r2, s_mem
        call    puts
        ld64    r2, [r0 + FAULT_ARG]
        st64    [r0 + CON_UDEC], r2
        call    newline
        li      r4, after_mem
        st64    [sp + 8], r4
        iret

on_illegal:
        li      r2, s_ill
        call    puts
        ld64    r4, [sp + 8]
        addi    r4, 1           ; skip the bad byte
        st64    [sp + 8], r4
        iret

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

s_div:    .string "divide error caught\n"
s_mem:    .string "memory fault at address "
s_ill:    .string "illegal instruction caught\n"
s_ok:     .string "all faults handled\n"
s_missed: .string "this line is skipped\n"
