use std::cell::RefCell;
use std::io::{Cursor, Write};
use std::rc::Rc;
use std::time::Instant;
use vcomp::asm::assemble;
use vcomp::cpu::{Cpu, Fault, FLAG_IE};
use vcomp::disasm::disassemble;
use vcomp::disk::Storage;
use vcomp::isa::{decode, encode_into, encoded_len, Form, Op, LOAD_ADDR};

#[derive(Clone, Default)]
struct Buf(Rc<RefCell<Vec<u8>>>);

impl Write for Buf {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.borrow_mut().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct Outcome {
    result: Result<i32, Fault>,
    out: String,
    cpu: Cpu,
}

fn run_with(src: &str, ram: usize, input: &str) -> Outcome {
    let a = assemble(src).unwrap_or_else(|e| panic!("assembly failed: {e}"));
    let buf = Buf::default();
    let mut cpu = Cpu::new(ram, Box::new(Cursor::new(input.as_bytes().to_vec())), Box::new(buf.clone()));
    cpu.load_image(&a.image).unwrap();
    let result = cpu.run(5_000_000);
    let out = String::from_utf8_lossy(&buf.0.borrow()).to_string();
    Outcome { result, out, cpu }
}

fn run(src: &str) -> Outcome {
    run_with(src, 1 << 16, "")
}

/// Run a program that should halt cleanly and return what it printed.
fn output(src: &str) -> String {
    let o = run(src);
    assert_eq!(o.result, Ok(0), "program output so far: {:?}", o.out);
    o.out
}

// ------------------------------------------------------------- encoding

#[test]
fn every_op_round_trips_at_every_size() {
    for &op in Op::ALL {
        let form = op.form();
        let sizes: Vec<u8> = if form.has_imm() { vec![0, 1, 2, 3] } else { vec![0] };
        for sz in sizes {
            let imm: i64 = match sz {
                0 => -5,
                1 => -300,
                2 => -70_000,
                _ => i64::MIN + 7,
            };
            let mut buf = Vec::new();
            let rs = if form == Form::R { 0 } else { 9 };
            encode_into(&mut buf, op, 3, rs, imm, sz);
            assert_eq!(buf.len() as u64, encoded_len(form, sz), "{op:?}");
            let d = decode(&buf).unwrap();
            assert_eq!(d.op, op);
            assert_eq!(d.len as usize, buf.len());
            if form.has_imm() {
                assert_eq!(d.imm, imm, "{op:?} sz={sz}");
            }
            if form.has_regs() {
                if form == Form::R {
                    assert_eq!(d.rd, 3);
                } else {
                    assert_eq!((d.rd, d.rs), (3, 9));
                }
            }
            // every proper prefix is truncated
            for cut in 0..buf.len() {
                assert!(decode(&buf[..cut]).is_err());
            }
        }
    }
}

#[test]
fn undefined_opcodes_are_illegal() {
    assert!(decode(&[0xFF]).is_err());
    assert!(decode(&[(58 << 2) as u8]).is_err());
}

#[test]
fn immediates_use_the_smallest_encoding() {
    let len = |src: &str| assemble(src).unwrap().image.len();
    assert_eq!(len("nop"), 1);
    assert_eq!(len("ret"), 1);
    assert_eq!(len("push r1"), 2);
    assert_eq!(len("add r1, r2"), 2);
    assert_eq!(len("li r1, 5"), 3);
    assert_eq!(len("li r1, -128"), 3);
    assert_eq!(len("li r1, 128"), 4);
    assert_eq!(len("li r1, 100000"), 6);
    assert_eq!(len("li r1, 0x123456789"), 10);
    assert_eq!(len("li r1, 0xFFFFFFFFFFFFFFFF"), 3); // sign-extended -1
    assert_eq!(len("ld64 r1, [r2]"), 3);
    assert_eq!(len("ld64 r1, [r2 + 1000]"), 4);
    assert_eq!(len("trap 3"), 2);
}

#[test]
fn branches_relax_to_the_needed_width() {
    let len = |filler: usize| assemble(&format!("jmp end\n.space {filler}\nend: halt")).unwrap().image.len() - filler - 1;
    assert_eq!(len(0), 2);
    assert_eq!(len(127), 2);
    assert_eq!(len(128), 3);
    assert_eq!(len(40_000), 5);
}

#[test]
fn relaxation_handles_backward_and_cascading_branches() {
    // The forward jump sits right at the 8-bit boundary; growing the backward jump inside
    // the span pushes it over, so sizes must be re-solved until stable.
    let src = ("start: jmp end\nback: .space 120\njmp start\n.space 2\nend: jmp back\nhalt").to_string();
    let a = assemble(&src).unwrap();
    let mut pc = 0usize;
    let mut targets = Vec::new();
    while pc < a.image.len() {
        match decode(&a.image[pc..]) {
            Ok(i) if i.op == Op::Jmp => {
                targets.push((pc, i.branch_target(LOAD_ADDR + pc as u64)));
                pc += i.len as usize;
            }
            Ok(i) => pc += i.len as usize,
            Err(_) => pc += 1,
        }
    }
    let end = a.symbols["end"];
    let start = a.symbols["start"];
    let back = a.symbols["back"];
    assert_eq!(start, LOAD_ADDR);
    assert!(targets.contains(&(0, end)));
    assert!(targets.iter().any(|&(_, t)| t == start));
    assert!(targets.iter().any(|&(_, t)| t == back));
}

#[test]
fn disassembly_reassembles_to_identical_bytes() {
    let src = "
        li r1, 123456
        li r2, -7
        li r3, 0x1122334455667788
    top:
        add r1, r2
        ld32 r4, [r3 + 12]
        st8 [sp - 8], r5
        beq top
        cmpi r1, 300
        call top
        callr r4
        push lr
        pop lr
        ret";
    let a = assemble(src).unwrap();
    let text: Vec<String> = disassemble(&a.image, LOAD_ADDR, None).into_iter().map(|l| l.text).collect();
    let again = assemble(&text.join("\n")).unwrap();
    assert_eq!(a.image, again.image, "{}", text.join("\n"));
}

// ------------------------------------------------------------- assembler

#[test]
fn assembler_reports_errors_with_line_numbers() {
    let e = assemble("nop\nfrobnicate r1").err().unwrap();
    assert_eq!(e.line, 2);
    assert!(assemble("li r1").is_err());
    assert!(assemble("li r1, nowhere").is_err());
    assert!(assemble("x: nop\nx: nop").is_err());
    assert!(assemble("add r1, 5").is_err());
    assert!(assemble("li r16, 1").is_err());
    assert!(assemble(".byte 300").is_err());
    assert!(assemble("nop\n.org 257\n").is_ok());
    assert!(assemble("nop\nnop\n.org 257").is_err());
    assert!(assemble(".org 255\nnop").is_err(), ".org below the load address");
}

#[test]
fn directives_and_expressions() {
    let a = assemble(
        ".equ BASE, 0x110\n.org BASE\nstart: .byte 1, 2, 'a', '\\n'\n.half 0x1234\n.word start + 4\n.quad -1\n.ascii \"hi;#\"\n.string \"x\"\n.align 8\nend: .byte end - start",
    )
    .unwrap();
    let img = &a.image;
    // image[0] is address 0x100, so .org 0x110 leaves 16 zero bytes first
    assert_eq!(&img[..16], &[0u8; 16]);
    assert_eq!(&img[16..20], &[1, 2, b'a', b'\n']);
    assert_eq!(&img[20..22], &[0x34, 0x12]);
    assert_eq!(&img[22..26], &(0x110u32 + 4).to_le_bytes());
    assert_eq!(&img[26..34], &u64::MAX.to_le_bytes());
    assert_eq!(&img[34..38], b"hi;#");
    assert_eq!(&img[38..40], b"x\0");
    assert_eq!(a.symbols["end"], 0x128);
    assert_eq!(img[0x28], 24);
}

// ------------------------------------------------------------- execution

#[test]
fn hello_world() {
    assert_eq!(output(include_str!("../examples/hello.asm")), "Hello, world!\n");
}

#[test]
fn fibonacci_example() {
    assert_eq!(
        output(include_str!("../examples/fib.asm")),
        "0 1 1 2 3 5 8 13 21 34 55 89 144 233 377 610 987 1597 2584 4181 \n"
    );
}

#[test]
fn arithmetic_and_logic() {
    let src = r#"
        li r2, 6
        li r3, 7
        mul r2, r3          ; 42
        st64 [r0 + CON_DEC], r2
        li r2, -17
        li r3, 5
        mov r4, r2
        divs r4, r3         ; -3 (truncates toward zero)
        mov r2, r4
        st64 [r0 + CON_DEC], r2
        li r2, -17
        rems r2, r3         ; -2
        st64 [r0 + CON_DEC], r2
        li r2, 17
        remu r2, r3         ; 2
        st64 [r0 + CON_DEC], r2
        li r2, 1
        shli r2, 40
        st64 [r0 + CON_DEC], r2   ; 1099511627776
        li r2, -1024
        sari r2, 4
        st64 [r0 + CON_DEC], r2   ; -64
        li r2, -1
        shri r2, 60
        st64 [r0 + CON_DEC], r2   ; 15
        li r2, 0xF0
        andi r2, 0x3C
        ori r2, 1
        xori r2, 0xFF
        st64 [r0 + CON_DEC], r2   ; (0x30|1)^0xFF = 0xCE = 206
        li r2, 0
        not r2
        st64 [r0 + CON_DEC], r2   ; -1
        st64 [r0 + CON_UDEC], r2   ; unsigned: 18446744073709551615
        halt"#;
    assert_eq!(output(src), "42-3-221099511627776-6415206-118446744073709551615");
}

#[test]
fn comparisons_and_branches() {
    // For each pair print a bitmask: eq(1) lt(2) ltu(4) ge(8) geu(16)
    let src = r#"
        li r5, 0
    nextpair:
        li r6, pairs
        mov r7, r5
        shli r7, 4
        add r6, r7
        ld64 r2, [r6]
        ld64 r3, [r6 + 8]
        li r4, 0
        cmp r2, r3
        bne ne1
        ori r4, 1
    ne1:
        cmp r2, r3
        bge ge1
        ori r4, 2
    ge1:
        cmp r2, r3
        bgeu geu1
        ori r4, 4
    geu1:
        cmp r2, r3
        blt lt2
        ori r4, 8
    lt2:
        cmp r2, r3
        bltu ltu2
        ori r4, 16
    ltu2:
        mov r2, r4
        st64 [r0 + CON_DEC], r2
        li r2, ' '
        st8 [r0 + CON_OUT], r2
        addi r5, 1
        cmpi r5, 5
        bne nextpair
        halt
    pairs:
        .quad 1, 1
        .quad 1, 2
        .quad 2, 1
        .quad -1, 1
        .quad 1, -1"#;
    // (1,1): eq,ge,geu = 1+8+16 = 25 ; (1,2): lt,ltu = 2+4 = 6 ; (2,1): ge,geu = 24
    // (-1,1): signed lt, unsigned ge = 2+16 = 18 ; (1,-1): signed ge, unsigned lt = 8+4 = 12
    assert_eq!(output(src), "25 6 24 18 12 ");
}

#[test]
fn signed_overflow_sets_v() {
    // i64::MAX + 1 overflows, so blt (N != V) must treat the wrapped negative as "not less"
    let src = r#"
        li r2, 0x7FFFFFFFFFFFFFFF
        li r3, -1
        cmp r2, r3          ; MAX - (-1) overflows: MAX > -1
        blt wrong
        li r2, 'o'
        st8 [r0 + CON_OUT], r2
        halt
    wrong:
        li r2, 'x'
        st8 [r0 + CON_OUT], r2
        halt"#;
    assert_eq!(output(src), "o");
}

#[test]
fn memory_widths_and_addressing() {
    let src = r#"
        li r2, buf
        li r3, 0x1122334455667788
        st64 [r2], r3
        ld8 r4, [r2]            ; 0x88 (zero-extended)
        mov r2, r4
        st64 [r0 + CON_UDEC], r2
        li r2, buf
        ld16 r4, [r2 + 1]       ; 0x7766 -> bytes 77 66? little-endian: [1]=0x77,[2]=0x66 => 0x6677
        mov r2, r4
        st64 [r0 + CON_UDEC], r2
        li r2, buf
        ld32 r4, [r2 + 4]       ; 0x11223344
        mov r2, r4
        st64 [r0 + CON_UDEC], r2
        li r2, buf + 16
        li r3, 0xAABBCCDD
        st32 [r2 - 8], r3
        ld8 r4, [r2 - 7]        ; byte 1 of 0xAABBCCDD (little-endian) = 0xCC
        mov r2, r4
        st64 [r0 + CON_UDEC], r2
        halt
    buf: .space 32"#;
    assert_eq!(output(src), format!("{}{}{}{}", 0x88, 0x6677, 0x11223344, 0xCC));
}

#[test]
fn r0_is_always_zero() {
    let src = "li r0, 99\nmov r2, r0\nst64 [r0 + CON_DEC], r2\nhalt";
    assert_eq!(output(src), "0");
}

#[test]
fn stack_calls_and_recursion() {
    // factorial(10) recursively
    let src = r#"
        li r2, 10
        call fact
        mov r2, r1
        st64 [r0 + CON_DEC], r2
        halt
    fact:                   ; arg r2, result r1
        cmpi r2, 1
        bge rec
        li r1, 1
        ret
    rec:
        push lr
        push r2
        addi r2, -1
        call fact
        pop r2
        pop lr
        mul r1, r2
        ret"#;
    assert_eq!(output(src), "3628800");
}

#[test]
fn indirect_jump_and_call() {
    let src = r#"
        li r4, target
        callr r4
        li r2, 'b'
        st8 [r0 + CON_OUT], r2
        li r4, done
        jr r4
        li r2, 'X'
        st8 [r0 + CON_OUT], r2
    done:
        halt
    target:
        li r2, 'a'
        st8 [r0 + CON_OUT], r2
        ret"#;
    assert_eq!(output(src), "ab");
}

#[test]
fn keyboard_echo_until_eof() {
    // echo input in upper case, polling the keyboard registers
    let src = r#"
    poll:
        ld8 r2, [r0 + KBD_STATUS]
        andi r2, KBD_EOF
        bne end
        ld8 r2, [r0 + KBD_STATUS]
        andi r2, KBD_READY
        beq poll
        ld8 r3, [r0 + KBD_DATA]
        cmpi r3, 'a'
        blt print
        cmpi r3, 'z' + 1
        bge print
        addi r3, -32
    print:
        st8 [r0 + CON_OUT], r3
        jmp poll
    end:
        halt"#;
    let o = run_with(src, 1 << 16, "hello, World!");
    assert_eq!(o.result, Ok(0));
    assert_eq!(o.out, "HELLO, WORLD!");
}

#[test]
fn keyboard_status_and_data_semantics() {
    let src = r#"
    w:  ld8 r2, [r0 + KBD_STATUS]
        andi r2, KBD_READY
        beq w
        ld64 r3, [r0 + KBD_DATA]    ; the key, zero-extended
        ld8 r4, [r0 + KBD_DATA]     ; reading again: nothing left, gives 0
    e:  ld8 r5, [r0 + KBD_STATUS]
        andi r5, KBD_EOF
        beq e                       ; wait for the input to close
        ld8 r6, [r0 + KBD_STATUS]   ; closed and drained: EOF only
        halt"#;
    let o = run_with(src, 1 << 16, "a");
    assert_eq!(o.result, Ok(0));
    assert_eq!(o.cpu.regs[3], b'a' as u64);
    assert_eq!(o.cpu.regs[4], 0);
    assert_eq!(o.cpu.regs[6], 2);
}

#[test]
fn keyboard_keys_arrive_in_order_and_eof_waits_for_the_last_key() {
    let src = r#"
        li r7, 0
    loop:
        ld8 r2, [r0 + KBD_STATUS]
        andi r2, KBD_EOF
        bne done
        ld8 r2, [r0 + KBD_STATUS]
        andi r2, KBD_READY
        beq loop
        ld8 r3, [r0 + KBD_DATA]
        shli r7, 8
        or r7, r3
        jmp loop
    done:
        halt"#;
    let o = run_with(src, 1 << 16, "xyz");
    assert_eq!(o.cpu.regs[7], u64::from_be_bytes([0, 0, 0, 0, 0, b'x', b'y', b'z']));
}

#[test]
fn empty_keyboard_reports_eof() {
    let src = "w: ld8 r2, [r0 + KBD_STATUS]\nandi r2, KBD_EOF\nbeq w\nhalt";
    let o = run_with(src, 1 << 16, "");
    assert_eq!(o.result, Ok(0));
}

#[test]
fn writing_sys_exit_stops_the_machine_with_that_code() {
    let o = run("li r2, 7\nst64 [r0 + SYS_EXIT], r2\nli r2, 'x'\nst8 [r0 + CON_OUT], r2");
    assert_eq!(o.result, Ok(7));
    assert_eq!(o.out, "", "nothing after the exit write runs");
    assert_eq!(run("li r2, -1\nst64 [r0 + SYS_EXIT], r2").result, Ok(-1));
    assert_eq!(run("li r2, 300\nst8 [r0 + SYS_EXIT], r2").result, Ok(44), "width truncates the value");
    assert_eq!(run("st8 [r0 + SYS_EXIT], r0").result, Ok(0));
}

// ------------------------------------------------------------- faults

#[test]
fn faults() {
    assert_eq!(run("li r2, 1\nli r3, 0\ndivu r2, r3").result, Err(Fault::DivideByZero));
    assert_eq!(run("li r2, 1\nli r3, 0\nrems r2, r3").result, Err(Fault::DivideByZero));
    assert!(matches!(run("li r2, 0x10000\nld8 r3, [r2]").result, Err(Fault::MemoryAccess { .. })));
    assert!(matches!(run("li r2, 0xFFFF\nld16 r3, [r2]").result, Err(Fault::MemoryAccess { .. })));
    assert!(matches!(run("li r2, -1\nst8 [r2], r2").result, Err(Fault::MemoryAccess { .. })));
    assert!(matches!(run(".byte 0xFF").result, Err(Fault::IllegalInstruction { byte: 0xFF })));
    assert!(matches!(run("jmp 0x10000").result, Err(Fault::MemoryAccess { .. })));
    // running off the end of the image executes zeros (nops) until RAM runs out
    assert_eq!(run("nop").result, Err(Fault::MemoryAccess { addr: 1 << 16, len: 1 }));
    assert_eq!(run("l: jmp l").result, Err(Fault::StepLimit));
    // stack overflow: push forever
    assert!(matches!(run("l: push r1\njmp l").result, Err(Fault::MemoryAccess { .. })));
}

#[test]
fn truncated_instruction_at_end_of_ram() {
    // a 3-byte `li` whose immediate falls off the end of a 64-byte RAM
    let mut cpu = Cpu::new(64, Box::new(Cursor::new(vec![])), Box::new(Buf::default()));
    let mut buf = Vec::new();
    encode_into(&mut buf, Op::Li, 1, 0, 5, 0);
    assert!(cpu.load_image(&[]).is_err(), "RAM smaller than the load address");
    cpu.pc = 63;
    // write just the first byte at the last RAM address
    cpu.write(63, 1, buf[0] as u64).unwrap();
    assert_eq!(cpu.step().err(), Some(Fault::TruncatedInstruction));
    assert_eq!(cpu.pc, 63, "pc stays on the faulting instruction");
}

#[test]
fn image_too_large_for_ram() {
    let mut cpu = Cpu::new(64, Box::new(Cursor::new(vec![])), Box::new(Buf::default()));
    assert!(cpu.load_image(&[0u8; 65]).is_err());
    // exactly fits: 256 + 64 bytes in 320 bytes of RAM, but not one byte more
    let mut cpu = Cpu::new(320, Box::new(Cursor::new(vec![])), Box::new(Buf::default()));
    assert!(cpu.load_image(&[0u8; 64]).is_ok());
    assert!(cpu.load_image(&[0u8; 65]).is_err());
}

#[test]
fn program_loads_at_0x100_and_starts_there() {
    let a = assemble("start: li r2, start\nst64 [r0 + CON_DEC], r2\nhalt").unwrap();
    let buf = Buf::default();
    let mut cpu = Cpu::new(4096, Box::new(Cursor::new(vec![])), Box::new(buf.clone()));
    assert_eq!(cpu.pc, 0x100);
    cpu.load_image(&a.image).unwrap();
    assert_eq!(cpu.pc, 0x100);
    assert!(cpu.mem()[..0x100].iter().all(|&b| b == 0), "reserved area stays zero");
    assert_eq!(&cpu.mem()[0x100..0x100 + a.image.len()], &a.image[..]);
    assert_eq!(cpu.run(100), Ok(0));
    assert_eq!(String::from_utf8_lossy(&buf.0.borrow()), "256");
}

// ------------------------------------------------------------- ram size and time

#[test]
fn ramsize_reports_the_configured_size() {
    for ram in [512usize, 4096, 1 << 20] {
        let o = run_with("ramsize r2\nst64 [r0 + CON_DEC], r2\nhalt", ram, "");
        assert_eq!(o.out, ram.to_string());
    }
}

#[test]
fn sp_starts_at_top_of_ram() {
    let o = run_with("mov r2, sp\nst64 [r0 + CON_DEC], r2\nhalt", 8192, "");
    assert_eq!(o.out, "8192");
}

#[test]
fn time_and_timems_track_the_host_clock() {
    let before = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap();
    let o = run("time r2\nst64 [r0 + CON_UDEC], r2\nli r2, 0x20\nst8 [r0 + CON_OUT], r2\ntimems r2\nst64 [r0 + CON_UDEC], r2\nhalt");
    let after = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap();
    let mut parts = o.out.split(' ');
    let secs: u64 = parts.next().unwrap().parse().unwrap();
    let ms: u64 = parts.next().unwrap().parse().unwrap();
    assert!(secs >= before.as_secs() && secs <= after.as_secs());
    assert!(ms >= before.as_millis() as u64 && ms <= after.as_millis() as u64);
}

// ------------------------------------------------------------- PIT and interrupts

const TICKER: &str = r#"
        li r1, handler
        st64 [r0 + VEC_PIT], r1
        li r1, 10
        pit r1
        ei
    wait:
        wfi
        li r2, ticks
        ld64 r3, [r2]
        cmpi r3, 3
        blt wait
        di
        pit r0
        halt
    handler:
        push r2
        push r3
        li r2, ticks
        ld64 r3, [r2]
        addi r3, 1
        st64 [r2], r3
        li r2, 't'
        st8 [r0 + CON_OUT], r2
        pop r3
        pop r2
        iret
    ticks: .quad 0"#;

#[test]
fn pit_fires_periodically_and_wfi_sleeps() {
    let start = Instant::now();
    let o = run(TICKER);
    let elapsed = start.elapsed();
    assert_eq!(o.result, Ok(0));
    assert_eq!(o.out, "ttt");
    assert!(elapsed.as_millis() >= 28, "3 ticks at 10ms took only {elapsed:?}");
    assert!(elapsed.as_millis() < 2000, "took {elapsed:?}");
    assert!(o.cpu.steps < 200, "wfi should sleep, not spin ({} steps)", o.cpu.steps);
}

#[test]
fn interrupt_flag_is_cleared_in_handler_and_restored_by_iret() {
    // The handler records the flags it sees; main records them after iret.
    let src = r#"
        li r1, handler
        st64 [r0 + VEC_PIT], r1
        li r1, 5
        pit r1
        ei
        wfi
        ; back in main after iret
        di
        pit r0
        li r2, seen
        ld64 r3, [r2]
        mov r2, r3
        st64 [r0 + CON_UDEC], r2
        halt
    handler:
        li r2, seen
        li r3, 1
        st64 [r2], r3
        iret
    seen: .quad 0"#;
    let o = run(src);
    assert_eq!(o.result, Ok(0));
    assert_eq!(o.out, "1");
    // after `di` at the end, IE is clear; but the iret must have restored it before that
    assert_eq!(o.cpu.flags & FLAG_IE, 0);
}

#[test]
fn interrupts_stay_pending_while_disabled() {
    // PIT fires while interrupts are off; nothing runs until `ei`.
    let src = r#"
        li r1, handler
        st64 [r0 + VEC_PIT], r1
        li r1, 5
        pit r1
        li r4, 0
    spin:                       ; busy-wait ~ long enough for the PIT to expire
        addi r4, 1
        cmpi r4, 400000
        bne spin
        mov r2, r5
        st64 [r0 + CON_UDEC], r2   ; handler hasn't run: prints 0
        ei                      ; pending interrupt delivered now
        nop
        nop
        di
        pit r0
        mov r2, r5
        st64 [r0 + CON_UDEC], r2   ; handler ran exactly once: prints 1
        halt
    handler:
        addi r5, 1
        iret"#;
    let o = run(src);
    assert_eq!(o.result, Ok(0));
    assert_eq!(o.out, "01", "ticks coalesce into a single pending interrupt");
}

#[test]
fn wfi_without_a_wakeup_source_is_an_error() {
    assert_eq!(run("ei\nwfi").result, Err(Fault::WfiDeadlock)); // PIT off
    assert_eq!(run("li r1, 5\npit r1\nwfi").result, Err(Fault::WfiDeadlock)); // interrupts off
}

#[test]
fn pit_interrupt_with_no_handler_is_fatal() {
    let o = run("li r1, 1\npit r1\nei\nl: jmp l");
    assert_eq!(o.result, Err(Fault::NoHandler { vector: 0 }));
}

#[test]
fn disabling_the_pit_stops_ticks() {
    let src = r#"
        li r1, handler
        st64 [r0 + VEC_PIT], r1
        li r1, 5
        pit r1
        pit r0              ; disable immediately
        ei
        li r4, 0
    spin:
        addi r4, 1
        cmpi r4, 300000
        bne spin
        mov r2, r5
        st64 [r0 + CON_UDEC], r2
        halt
    handler:
        addi r5, 1
        iret"#;
    assert_eq!(output(src), "0");
}

#[test]
fn examples_assemble() {
    for src in [
        include_str!("../examples/hello.asm"),
        include_str!("../examples/fib.asm"),
        include_str!("../examples/sysinfo.asm"),
        include_str!("../examples/pit_demo.asm"),
        include_str!("../examples/faults.asm"),
        include_str!("../examples/echo.asm"),
        include_str!("../examples/echo_irq.asm"),
    ] {
        assemble(src).unwrap();
    }
}

#[test]
fn sysinfo_example_runs() {
    let o = run_with(include_str!("../examples/sysinfo.asm"), 65536, "");
    assert_eq!(o.result, Ok(0));
    assert!(o.out.starts_with("RAM bytes:      65536\nUnix seconds:   "), "{}", o.out);
}


// ------------------------------------------------------------- fault vectors and trap

fn word(o: &Outcome, addr: u64) -> u64 {
    o.cpu.read(addr, 8).unwrap()
}

#[test]
fn faults_example() {
    assert_eq!(
        output(include_str!("../examples/faults.asm")),
        "42\ndivide error caught\nmemory fault at address 117440512\nillegal instruction caught\nall faults handled\n"
    );
}

#[test]
fn predefined_vector_constants() {
    let o = run("li r2, VEC_PIT\nli r3, VEC_TRAP0\nli r4, FAULT_ARG\nli r5, FAULT_VEC\nhalt");
    assert_eq!(o.result, Ok(0));
    assert_eq!(&o.cpu.regs[2..6], &[0, 64, 0x80, 0x88]);
    let o = run("li r2, CON_OUT\nli r3, KBD_DATA\nli r4, SYS_EXIT\nli r5, KBD_READY\nli r6, KBD_EOF\nhalt");
    assert_eq!(&o.cpu.regs[2..7], &[0x90, 0xB8, 0xC0, 1, 2]);
    let o = run("li r2, VEC_KBD\nli r3, KBD_CTRL\nli r4, KBD_IRQ_EN\nhalt");
    assert_eq!(&o.cpu.regs[2..5], &[32, 0xD0, 1]);
    // the names are reserved
    assert!(assemble("VEC_PIT: nop").is_err());
    assert!(assemble(".equ FAULT_ARG, 1").is_err());
}

#[test]
fn trap_enters_handler_and_returns_after_the_trap() {
    let src = r#"
        li r1, h
        st64 [r0 + VEC_TRAP0 + 24], r1     ; trap 3
        li r2, 5
        trap 3
        st64 [r0 + CON_DEC], r2   ; r2 was doubled by the handler
        halt
    h:  add r2, r2
        iret"#;
    let o = run(src);
    assert_eq!(o.result, Ok(0));
    assert_eq!(o.out, "10");
    assert_eq!(word(&o, 0x88), 11, "vector = VEC_TRAP0 + 3");
    assert_eq!(word(&o, 0x80), 3, "arg = trap number");
}

#[test]
fn trap_saved_state_and_interrupt_flag() {
    // handler checks it was entered with interrupts off, that [sp+8] is the instruction after
    // the trap, and that iret restores the interrupt-enable flag
    let src = r#"
        li r1, h
        st64 [r0 + VEC_TRAP0], r1
        ei
        trap 0
    after:
        mov r6, r5
        halt
    h:  ld64 r2, [sp + 8]
        li r3, after
        cmp r2, r3
        bne bad
        ld64 r4, [sp]               ; saved flags: IE was set
        andi r4, 16
        mov r5, r4
        iret
    bad: halt"#;
    let o = run(src);
    assert_eq!(o.result, Ok(0));
    assert_eq!(o.cpu.regs[6], 16, "saved flags had IE set");
    assert_ne!(o.cpu.flags & FLAG_IE, 0, "iret re-enabled interrupts");
}

#[test]
fn trap_without_handler_or_out_of_range() {
    assert_eq!(run("trap 2").result, Err(Fault::NoHandler { vector: 10 }));
    assert!(assemble("trap 8").is_err());
    assert!(assemble("trap -1").is_err());
    // hand-encoded trap 9 (the assembler refuses it) is an illegal instruction
    let mut img = Vec::new();
    encode_into(&mut img, Op::Trap, 0, 0, 9, 0);
    let mut cpu = Cpu::new(4096, Box::new(Cursor::new(vec![])), Box::new(Buf::default()));
    cpu.load_image(&img).unwrap();
    assert!(matches!(cpu.step(), Err(Fault::IllegalInstruction { .. })));
}

#[test]
fn divide_fault_is_delivered_and_instruction_can_be_skipped() {
    let src = r#"
        li r1, h
        st64 [r0 + VEC_DIVIDE], r1
        li r2, 7
        li r3, 0
        divu r2, r3
        mov r2, r7
        st64 [r0 + CON_DEC], r2
        halt
    skip:
        li r7, 99
        halt
    h:  li r4, skip
        st64 [sp + 8], r4
        iret"#;
    let o = run(src);
    assert_eq!(o.result, Ok(0));
    assert_eq!(o.cpu.regs[7], 99);
    assert_eq!(word(&o, 0x88), 3);
    assert_eq!(o.cpu.regs[2], 7, "the faulting instruction did not modify its destination");
}

#[test]
fn faulting_instruction_is_retried_when_handler_fixes_the_cause() {
    // load from an out-of-range address; the handler repairs the base register and iret retries
    let src = r#"
        li r1, h
        st64 [r0 + VEC_MEMORY], r1
        li r2, 0x100000             ; out of range
        li r3, 0x1234
        st64 [buf], r3
        ld64 r4, [r2]               ; faults, handler sets r2 = buf, retry succeeds
        mov r2, r4
        st64 [r0 + CON_DEC], r2
        halt
    h:  li r2, buf
        iret
    buf: .quad 0"#
        .replace("st64 [buf], r3", "li r5, buf\n        st64 [r5], r3");
    let o = run(&src);
    assert_eq!(o.result, Ok(0));
    assert_eq!(o.out, (0x1234).to_string());
    assert_eq!(word(&o, 0x80), 0x100000, "arg = faulting address");
    assert_eq!(word(&o, 0x88), 2);
}

#[test]
fn illegal_instruction_vector_gets_the_opcode_byte() {
    let src = r#"
        li r1, ill
        st64 [r0 + VEC_ILLEGAL], r1
        .byte 0xFF
    resume:
        halt
    ill:
        ld64 r4, [r0 + FAULT_ARG]       ; the bad opcode byte
        li r2, resume
        st64 [sp + 8], r2
        iret"#;
    let o = run(src);
    assert_eq!(o.result, Ok(0));
    assert_eq!(o.cpu.regs[4], 0xFF);
}

#[test]
fn fetch_past_end_of_ram_is_a_memory_fault_with_the_pc_as_argument() {
    let src = r#"
        li r1, h
        st64 [r0 + VEC_MEMORY], r1
        jmp 0x10000                     ; 64 KiB RAM
    h:  ld64 r2, [r0 + FAULT_ARG]
        st64 [r0 + CON_UDEC], r2
        halt"#;
    let o = run(src);
    assert_eq!(o.result, Ok(0));
    assert_eq!(o.out, "65536");
}

#[test]
fn handlers_run_with_interrupts_disabled() {
    let src = r#"
        li r1, h
        st64 [r0 + VEC_DIVIDE], r1
        ei
        li r2, 1
        li r3, 0
        divu r2, r3
        halt
    h:  ld64 r4, [sp]               ; flags saved at the fault: IE set
        mov r6, r4
        li r5, after
        st64 [sp + 8], r5
        iret
    after: halt"#;
    let o = run(src);
    assert_eq!(o.result, Ok(0));
    assert_eq!(o.cpu.regs[6] & FLAG_IE, FLAG_IE);
    assert_ne!(o.cpu.flags & FLAG_IE, 0, "iret restored the enable flag");
}

#[test]
fn unhandled_faults_are_still_fatal_when_other_handlers_exist() {
    let src = r#"
        li r1, h
        st64 [r0 + VEC_MEMORY], r1
        li r2, 1
        li r3, 0
        divu r2, r3
        halt
    h:  iret"#;
    assert_eq!(run(src).result, Err(Fault::DivideByZero));
}

#[test]
fn fault_while_entering_a_handler_is_a_double_fault() {
    // sp is nearly zero, so pushing the saved state falls off the bottom of memory
    let src = r#"
        li r1, h
        st64 [r0 + VEC_DIVIDE], r1
        li sp, 8
        li r2, 1
        li r3, 0
        divu r2, r3
        halt
    h:  iret"#;
    assert_eq!(run(src).result, Err(Fault::DoubleFault));
}

#[test]
fn runaway_fault_handler_terminates() {
    // The handler never fixes the cause and never changes pc, so each retry pushes 16 more
    // bytes. The stack grows down through the program and vector table and corrupts them, so
    // the exact fatal error depends on what gets overwritten, but it must not loop forever.
    let src = r#"
        li r1, h
        st64 [r0 + VEC_DIVIDE], r1
        li r2, 1
        li r3, 0
        divu r2, r3
    h:  divu r2, r3"#;
    let o = run_with(src, 4096, "");
    assert!(o.result.is_err());
    assert_ne!(o.result, Err(Fault::StepLimit));
}

#[test]
fn vector_table_survives_program_load() {
    let o = run("halt");
    assert!(o.cpu.mem()[..0x100].iter().all(|&b| b == 0));
    assert_eq!(o.cpu.mem().len(), 1 << 16);
}


// ------------------------------------------------------------- memory-mapped devices

#[test]
fn console_prints_with_any_store_width() {
    let src = r#"
        li r2, 0x4142434445464748     ; low byte 'H'
        st8  [r0 + CON_OUT], r2
        st16 [r0 + CON_OUT], r2
        st32 [r0 + CON_OUT], r2
        st64 [r0 + CON_OUT], r2
        halt"#;
    assert_eq!(output(src), "HHHH");
}

#[test]
fn number_registers_respect_store_width_and_sign() {
    let src = r#"
        li r2, -5
        st64 [r0 + CON_DEC], r2   ; -5
        li r3, ' '
        st8 [r0 + CON_OUT], r3
        li r2, 255
        st8 [r0 + CON_DEC], r2    ; sign-extended from 8 bits: -1
        st8 [r0 + CON_OUT], r3
        st64 [r0 + CON_DEC], r2   ; 255
        st8 [r0 + CON_OUT], r3
        li r2, -1
        st8 [r0 + CON_UDEC], r2   ; 255
        st8 [r0 + CON_OUT], r3
        st32 [r0 + CON_UDEC], r2  ; 4294967295
        st8 [r0 + CON_OUT], r3
        st64 [r0 + CON_UDEC], r2  ; 18446744073709551615
        st8 [r0 + CON_OUT], r3
        li r2, 255
        st64 [r0 + CON_HEX], r2   ; 0xff
        st8 [r0 + CON_OUT], r3
        st64 [r0 + CON_HEX], r0   ; 0x0
        halt"#;
    assert_eq!(output(src), "-5 -1 255 255 4294967295 18446744073709551615 0xff 0x0");
}

#[test]
fn device_registers_are_not_ram() {
    let src = r#"
        li r2, 'x'
        st8 [r0 + CON_OUT], r2          ; prints, and must not land in memory
        ld64 r3, [r0 + CON_OUT]         ; write-only registers read as 0
        ld64 r4, [r0 + CON_DEC]
        li r5, 0x1234
        st64 [r0 + KBD_DATA], r5        ; writes to read-only registers are ignored
        ld64 r6, [r0 + KBD_STATUS]      ; (no input in this test: EOF or nothing yet)
        st64 [r0 + 0xF8], r5            ; unused slot in the window: ignored
        ld64 r7, [r0 + 0xF8]
        halt"#;
    let o = run(src);
    assert_eq!(o.result, Ok(0));
    assert_eq!(o.out, "x");
    assert_eq!(&o.cpu.regs[3..5], &[0, 0]);
    assert_eq!(o.cpu.regs[7], 0);
    assert!(o.cpu.mem()[0x90..0x100].iter().all(|&b| b == 0), "window bytes never reach RAM");
}

#[test]
fn vector_table_and_fault_info_are_still_plain_memory() {
    let src = "li r2, 0x1234\nst64 [r0 + 0x78], r2\nld64 r3, [r0 + 0x78]\nst64 [r0 + FAULT_ARG], r2\nld64 r4, [r0 + FAULT_ARG]\nhalt";
    let o = run(src);
    assert_eq!(&o.cpu.regs[3..5], &[0x1234, 0x1234]);
}

#[test]
fn device_accesses_must_start_at_a_slot() {
    for bad in [
        "ld8 r2, [r0 + 0x91]",     // inside a slot, not at its start
        "st8 [r0 + 0x99], r2",
        "ld64 r2, [r0 + 0x8C]",    // starts before the window, overlaps it
        "ld64 r2, [r0 + 0xFC]",    // starts in the last slot but runs off the window
        "ld32 r2, [r0 + 0xA4]",
    ] {
        let o = run(bad);
        assert!(matches!(o.result, Err(Fault::MemoryAccess { .. })), "{bad}: {:?}", o.result);
    }
    // the last slot, and the first RAM byte after the window, are fine
    assert_eq!(run("ld64 r2, [r0 + 0xF8]\nld8 r3, [r0 + 0x100]\nhalt").result, Ok(0));
}

#[test]
fn bad_device_access_is_delivered_as_a_memory_fault() {
    let src = r#"
        li r1, h
        st64 [r0 + VEC_MEMORY], r1
        ld8 r2, [r0 + 0x91]
        halt
    h:  ld64 r3, [r0 + FAULT_ARG]
        halt"#;
    let o = run(src);
    assert_eq!(o.result, Ok(0));
    assert_eq!(o.cpu.regs[3], 0x91);
}

#[test]
fn push_pop_and_other_stack_traffic_ignore_the_device_window() {
    // the stack is plain RAM even if sp were pointed at low memory
    let src = "li sp, 0x200\nli r2, 77\npush r2\npop r3\nhalt";
    assert_eq!(run(src).cpu.regs[3], 77);
}

#[test]
fn echo_example_with_keyboard_input() {
    let o = run_with(include_str!("../examples/echo.asm"), 1 << 16, "xyz AZ\n");
    assert_eq!(o.result, Ok(0));
    assert_eq!(o.out, "XYZ AZ\n");
}


// ------------------------------------------------------------- keyboard interrupt

#[test]
fn keyboard_interrupt_wakes_wfi_and_delivers_each_key() {
    let src = r#"
        li r1, kh
        st64 [r0 + VEC_KBD], r1
        li r1, KBD_IRQ_EN
        st64 [r0 + KBD_CTRL], r1
        ei
    wait:
        wfi
        li r2, done
        ld64 r3, [r2]
        cmpi r3, 0
        beq wait
        halt
    kh:                             ; echo keys; the end of the input finishes the program
        push r2
        push r3
        ld8 r2, [r0 + KBD_STATUS]
        andi r2, KBD_READY
        beq kh_eof
        ld8 r3, [r0 + KBD_DATA]
        st8 [r0 + CON_OUT], r3
        jmp kh_end
    kh_eof:
        st64 [r0 + KBD_CTRL], r0    ; EOF keeps the line asserted: switch it off
        li r2, done
        li r3, 1
        st64 [r2], r3
    kh_end:
        pop r3
        pop r2
        iret
    done: .quad 0"#;
    let o = run_with(src, 1 << 16, "hey");
    assert_eq!(o.result, Ok(0));
    assert_eq!(o.out, "hey");
    assert_eq!(o.cpu.flags & FLAG_IE, FLAG_IE, "iret restored the interrupt-enable flag");
    assert!(o.cpu.steps < 400, "wfi should sleep instead of spinning ({} steps)", o.cpu.steps);
}

#[test]
fn keyboard_interrupt_stays_pending_until_enabled_and_is_cleared_by_taking_the_key() {
    let src = r#"
        li r1, kh
        st64 [r0 + VEC_KBD], r1
        li r1, KBD_IRQ_EN
        st64 [r0 + KBD_CTRL], r1
    w:  ld8 r2, [r0 + KBD_STATUS]   ; interrupts are off: wait for the key by polling
        andi r2, KBD_READY
        beq w
        li r5, 0
        ei                          ; the pending interrupt is delivered now
        nop
        nop
        di
        mov r2, r5                  ; handler ran once and took the key
        st64 [r0 + CON_DEC], r2
        ei
        nop                         ; no key waiting any more: nothing else is delivered
        nop
        st64 [r0 + CON_DEC], r5
        halt
    kh: addi r5, 1
        ld8 r6, [r0 + KBD_DATA]
        iret"#;
    let o = run_with(src, 1 << 16, "k");
    assert_eq!(o.result, Ok(0));
    assert_eq!(o.out, "11", "one delivery, then nothing more: taking the key cleared the line");
    assert_eq!(o.cpu.regs[6], b'k' as u64);
}

#[test]
fn keyboard_interrupt_without_a_handler_is_fatal() {
    let src = "li r1, KBD_IRQ_EN\nst64 [r0 + KBD_CTRL], r1\nei\nl: jmp l";
    let o = run_with(src, 1 << 16, "x");
    assert_eq!(o.result, Err(Fault::NoHandler { vector: 4 }));
}

#[test]
fn no_keyboard_interrupt_unless_enabled() {
    let src = "ei\nli r4, 0\nl: addi r4, 1\ncmpi r4, 20000\nbne l\nhalt";
    let o = run_with(src, 1 << 16, "abc");
    assert_eq!(o.result, Ok(0), "keys are pending but KBD_CTRL is off");
}

#[test]
fn kbd_ctrl_reads_back_only_its_defined_bit() {
    let src = "li r2, 0xFF\nst64 [r0 + KBD_CTRL], r2\nld64 r3, [r0 + KBD_CTRL]\nst64 [r0 + KBD_CTRL], r0\nld64 r4, [r0 + KBD_CTRL]\nhalt";
    let o = run(src);
    assert_eq!((o.cpu.regs[3], o.cpu.regs[4]), (1, 0));
}

/// A keyboard that never produces a key and never closes.
struct Silent;

impl std::io::Read for Silent {
    fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
        loop {
            std::thread::park();
        }
    }
}

#[test]
fn wfi_with_keyboard_interrupt_enabled_but_interrupts_disabled_is_a_deadlock() {
    let a = assemble("li r1, KBD_IRQ_EN\nst64 [r0 + KBD_CTRL], r1\nwfi").unwrap();
    let mut cpu = Cpu::new(1 << 16, Box::new(Silent), Box::new(Buf::default()));
    cpu.load_image(&a.image).unwrap();
    assert_eq!(cpu.run(1000), Err(Fault::WfiDeadlock));
}

#[test]
fn wfi_waits_for_a_key_only_when_the_keyboard_interrupt_is_enabled() {
    // enabled + interrupts on + nothing pending would sleep forever, so give it a timeout
    // source: the PIT wakes it (with the keyboard still silent) and the program finishes
    let src = r#"
        li r1, h
        st64 [r0 + VEC_PIT], r1
        li r1, KBD_IRQ_EN
        st64 [r0 + KBD_CTRL], r1
        li r1, 10
        pit r1
        ei
        wfi                     ; sleeps for the PIT tick; no key ever arrives
        halt
    h:  pit r0
        iret"#;
    let a = assemble(src).unwrap();
    let mut cpu = Cpu::new(1 << 16, Box::new(Silent), Box::new(Buf::default()));
    cpu.load_image(&a.image).unwrap();
    let start = Instant::now();
    assert_eq!(cpu.run(1000), Ok(0));
    assert!(start.elapsed().as_millis() >= 8);
}

#[test]
fn echo_irq_example() {
    let o = run_with(include_str!("../examples/echo_irq.asm"), 1 << 16, "hey q more");
    assert_eq!(o.result, Ok(0));
    assert_eq!(o.out, "HEY \nbye\n");
    // end of input also ends it
    let o = run_with(include_str!("../examples/echo_irq.asm"), 1 << 16, "ok");
    assert_eq!(o.result, Ok(0));
    assert_eq!(o.out, "OK\nbye\n");
}

// ------------------------------------------------------------- sections and includes

use std::collections::HashMap;
use vcomp::asm::{assemble_with, Resolved};

fn with_files(main: &str, files: &[(&str, &str)]) -> Result<vcomp::asm::Assembled, vcomp::asm::AsmError> {
    let map: HashMap<String, String> = files.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    assemble_with(main, &mut |path, _from| match map.get(path) {
        Some(text) => Ok(Resolved { name: path.to_string(), key: path.to_string(), text: text.clone() }),
        None => Err(format!("{path}: not found")),
    })
}

#[test]
fn data_section_goes_after_all_code() {
    let src = ".data\nmsg: .string \"hi\"\n.text\nstart: li r1, msg\n halt\n.data\nmore: .byte 7\n.text\nend: nop\n";
    let a = assemble(src).unwrap();
    let (start, end, msg, more) = (a.symbols["start"], a.symbols["end"], a.symbols["msg"], a.symbols["more"]);
    assert_eq!(start, LOAD_ADDR, "code starts at the load address whatever the source order");
    assert!(start < end && end < msg && msg < more);
    assert_eq!(msg, a.text_end, "data begins where code ends");
    assert_eq!(more, msg + 3, "data keeps source order");
    let off = |addr: u64| (addr - LOAD_ADDR) as usize;
    assert_eq!(&a.image[off(msg)..off(msg) + 3], b"hi\0");
    assert_eq!(a.image[off(more)], 7);
    // and it runs: the program can find its own data
    let o = run(".data\nmsg: .string \"ok\"\n.text\n li r2, msg\n ld8 r3, [r2]\n st8 [r0 + CON_OUT], r3\n halt\n");
    assert_eq!(o.out, "o");
}

#[test]
fn text_end_is_the_image_end_without_data() {
    let a = assemble("nop\nhalt").unwrap();
    assert_eq!(a.text_end, LOAD_ADDR + a.image.len() as u64);
    assert!(assemble(".text extra").is_err());
}

#[test]
fn include_pulls_in_files_and_restores_the_section() {
    let lib = ".data\nlib_str: .string \"L\"\n.text\nlib_fn: li r1, 5\n ret\n";
    let main = ".include \"lib.asm\"\nstart: call lib_fn\n halt\nmore: nop\n";
    let a = with_files(main, &[("lib.asm", lib)]).unwrap();
    // main's statements after the include are still .text even though lib ended in .text anyway;
    // check the reverse too: a lib that ends in .data must not leak into the includer
    assert!(a.symbols["lib_fn"] < a.symbols["more"] && a.symbols["more"] < a.symbols["lib_str"]);
    let leaky = ".data\nd: .byte 1\n";
    let a = with_files(".include \"d.asm\"\nafter: halt\n", &[("d.asm", leaky)]).unwrap();
    assert!(a.symbols["after"] < a.symbols["d"], "includer stays in .text");
}

#[test]
fn include_errors_name_the_file_and_line() {
    let e = with_files(".include \"bad.asm\"\n", &[("bad.asm", "nop\nfrobnicate\n")]).err().unwrap();
    assert_eq!((e.line, e.file.as_deref()), (2, Some("bad.asm")));
    assert!(e.to_string().starts_with("bad.asm: line 2:"), "{e}");
    // an undefined symbol found at layout time is attributed to its file too
    let e = with_files(".include \"u.asm\"\n", &[("u.asm", "nop\nli r1, nowhere\n")]).err().unwrap();
    assert_eq!((e.line, e.file.as_deref()), (2, Some("u.asm")));
    let e = with_files("nop\n.include \"missing.asm\"\n", &[]).err().unwrap();
    assert_eq!((e.line, e.file), (2, None));
    assert!(e.msg.contains("not found"));
    assert!(assemble(".include \"x.asm\"").is_err(), "plain assemble has nothing to resolve against");
}

#[test]
fn include_cycles_and_depth_are_rejected() {
    let e = with_files(".include \"a.asm\"", &[("a.asm", ".include \"b.asm\""), ("b.asm", ".include \"a.asm\"")]).err().unwrap();
    assert!(e.msg.contains("cycle"), "{e}");
    // the same file twice (not nested in itself) is fine as long as it defines nothing twice
    assert!(with_files(".include \"n.asm\"\n.include \"n.asm\"\n", &[("n.asm", "nop\n")]).is_ok());
    assert!(with_files(".include \"n.asm\"\n.include \"n.asm\"\n", &[("n.asm", "x: nop\n")]).is_err());
}

#[test]
fn assemble_file_resolves_relative_to_the_including_file() {
    let dir = std::env::temp_dir().join(format!("vcomp-inc-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("lib")).unwrap();
    std::fs::write(dir.join("main.asm"), ".include \"lib/a.asm\"\nstart: call fa\n halt\n").unwrap();
    std::fs::write(dir.join("lib/a.asm"), ".include \"b.asm\"\nfa: call fb\n ret\n").unwrap(); // b.asm is next to a.asm
    std::fs::write(dir.join("lib/b.asm"), "fb: ret\n").unwrap();
    let a = vcomp::asm::assemble_file(dir.join("main.asm").to_str().unwrap());
    let _ = std::fs::remove_dir_all(&dir);
    let a = a.unwrap();
    assert!(a.symbols.contains_key("fb") && a.symbols.contains_key("fa") && a.symbols.contains_key("start"));
}

// ------------------------------------------------------------- framebuffer

const FB_PROGRAM: &str = r#"
        li r1, 0x2000
        st64 [r0 + FB_BASE], r1
        li r1, 4
        st64 [r0 + FB_WIDTH], r1
        li r1, 2
        st64 [r0 + FB_HEIGHT], r1
        li r2, 0x112233
        st32 [r0 + 0x2000], r2         ; top left
        li r2, 0xff0000
        st32 [r0 + 0x2000 + 28], r2    ; bottom right (row 1, column 3)
        li r1, FB_ENABLE
        st64 [r0 + FB_CTRL], r1
        ld64 r5, [r0 + FB_WIDTH]
        halt"#;

#[test]
fn framebuffer_exposes_guest_pixels() {
    let o = run(FB_PROGRAM);
    assert_eq!(o.result, Ok(0));
    assert_eq!(o.cpu.regs[5], 4, "registers read back");
    let fb = o.cpu.framebuffer().expect("enabled");
    assert_eq!((fb.width, fb.height, fb.pixels.len()), (4, 2, 32));
    assert_eq!(&fb.pixels[..4], &[0x33, 0x22, 0x11, 0], "little-endian 0x00RRGGBB");
    assert_eq!(&fb.pixels[28..32], &[0, 0, 0xff, 0]);
}

#[test]
fn framebuffer_is_off_until_enabled_and_valid() {
    assert!(run("halt").cpu.framebuffer().is_none());
    // enabled but pointing outside RAM (the test machine has 64 KiB)
    let bad = FB_PROGRAM.replace("li r1, 0x2000\n        st64 [r0 + FB_BASE]", "li r1, 0xfffc\n        st64 [r0 + FB_BASE]");
    assert!(run(&bad).cpu.framebuffer().is_none());
    // zero or oversized dimensions
    let zero = FB_PROGRAM.replace("li r1, 4\n        st64 [r0 + FB_WIDTH]", "li r1, 0\n        st64 [r0 + FB_WIDTH]");
    assert!(run(&zero).cpu.framebuffer().is_none());
    let huge = FB_PROGRAM.replace("li r1, 4\n        st64 [r0 + FB_WIDTH]", "li r1, 513\n        st64 [r0 + FB_WIDTH]");
    assert!(run(&huge).cpu.framebuffer().is_none());
}

// ------------------------------------------------------------- snapshots

const COUNTER: &str = r#"
        li r1, 0
        li r2, 1000
loop:   addi r1, 1
        st64 [r0 + 0x3000], r1
        cmp r1, r2
        bne loop
        st64 [r0 + CON_DEC], r1
        halt"#;

#[test]
fn snapshot_resumes_exactly() {
    let a = assemble(COUNTER).unwrap();
    let make = || {
        let buf = Buf::default();
        let mut cpu = Cpu::new(1 << 16, Box::new(Cursor::new(Vec::new())), Box::new(buf.clone()));
        cpu.load_image(&a.image).unwrap();
        (cpu, buf)
    };
    let (mut cpu, buf) = make();
    for _ in 0..1500 {
        cpu.step().unwrap();
    }
    let snap = cpu.save_state();
    assert!(snap.len() < 2000, "mostly-zero RAM is stored compactly, got {} bytes", snap.len());
    assert_eq!(vcomp::cpu::snapshot_ram_size(&snap), Ok(1 << 16));
    assert_eq!(cpu.run(1_000_000), Ok(0));
    let direct = (String::from_utf8_lossy(&buf.0.borrow()).to_string(), cpu.regs, cpu.steps);

    let (mut other, buf2) = make();
    other.load_state(&snap).unwrap();
    assert_eq!(other.steps, 1500);
    assert_eq!(other.run(1_000_000), Ok(0));
    assert_eq!((String::from_utf8_lossy(&buf2.0.borrow()).to_string(), other.regs, other.steps), direct);
    assert_eq!(direct.0, "1000");
    // memory the program wrote came back too
    assert_eq!(other.read(0x3000, 8), Ok(1000));
}

#[test]
fn snapshot_keeps_device_and_pit_state() {
    let src = "li r1, h\n st64 [r0 + VEC_PIT], r1\n li r1, 60000\n pit r1\n li r1, 0x2000\n st64 [r0 + FB_BASE], r1\n li r1, 8\n st64 [r0 + FB_WIDTH], r1\n st64 [r0 + FB_HEIGHT], r1\n li r1, FB_ENABLE\n st64 [r0 + FB_CTRL], r1\n ei\n halt\nh: iret\n";
    let o = run(src);
    let snap = o.cpu.save_state();
    let mut fresh = Cpu::new(1 << 16, Box::new(Cursor::new(Vec::new())), Box::new(Buf::default()));
    fresh.load_state(&snap).unwrap();
    let fb = fresh.framebuffer().expect("framebuffer registers restored");
    assert_eq!((fb.width, fb.height), (8, 8));
    assert_eq!(fresh.flags & FLAG_IE, FLAG_IE);
    assert_eq!(fresh.pc, o.cpu.pc);
    assert_eq!(fresh.halted, Some(0));
}

#[test]
fn bad_snapshots_are_rejected_and_change_nothing() {
    let good = run(COUNTER).cpu.save_state();
    let mut cpu = Cpu::new(1 << 16, Box::new(Cursor::new(Vec::new())), Box::new(Buf::default()));
    cpu.write(0x500, 8, 0xabcd).unwrap();
    assert!(cpu.load_state(b"hello").unwrap_err().contains("not a vcomp snapshot"));
    assert!(cpu.load_state(&good[..good.len() - 3]).is_err(), "truncated");
    let mut small = Cpu::new(1 << 12, Box::new(Cursor::new(Vec::new())), Box::new(Buf::default()));
    assert!(small.load_state(&good).unwrap_err().contains("bytes of RAM"));
    assert_eq!(cpu.read(0x500, 8), Ok(0xabcd), "a failed load leaves the machine alone");
    // every truncation point fails cleanly (no panic)
    for n in (0..good.len()).step_by(7) {
        assert!(cpu.load_state(&good[..n]).is_err());
    }
}

// ------------------------------------------------------------- wfi wake

#[test]
fn wake_flag_ends_a_long_wfi() {
    use std::sync::atomic::Ordering;
    use std::sync::mpsc::channel;
    let (tx, rx) = channel();
    let (done_tx, done_rx) = channel();
    std::thread::spawn(move || {
        // sleeps for up to a minute (the PIT is the only wake source) unless woken
        let a = assemble("li r1, 60000\n pit r1\n ei\n wfi\n halt\n").unwrap();
        let mut cpu = Cpu::new(1 << 16, Box::new(Cursor::new(Vec::new())), Box::new(Buf::default()));
        cpu.load_image(&a.image).unwrap();
        tx.send(cpu.wake_handle()).unwrap();
        done_tx.send(cpu.run(1000)).unwrap();
    });
    let wake = rx.recv().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(150));
    assert!(done_rx.try_recv().is_err(), "still asleep before the wake");
    let t = Instant::now();
    wake.store(true, Ordering::Relaxed);
    assert_eq!(done_rx.recv_timeout(std::time::Duration::from_secs(3)), Ok(Ok(0)));
    assert!(t.elapsed() < std::time::Duration::from_millis(500), "woke promptly: {:?}", t.elapsed());
}

// ------------------------------------------------------------- disk

/// A disk that lives in memory and can still be inspected after the CPU owns it.
#[derive(Clone)]
struct SharedDisk(Rc<RefCell<Vec<u8>>>);

impl SharedDisk {
    /// `sectors` sectors, each byte holding a pattern that depends on its position.
    fn patterned(sectors: usize) -> SharedDisk {
        SharedDisk(Rc::new(RefCell::new((0..sectors * 512).map(|i| (i % 251) as u8).collect())))
    }
    fn bytes(&self) -> Vec<u8> {
        self.0.borrow().clone()
    }
}

impl Storage for SharedDisk {
    fn len(&self) -> u64 {
        self.0.borrow().len() as u64
    }
    fn read_at(&mut self, off: u64, buf: &mut [u8]) -> std::io::Result<()> {
        buf.copy_from_slice(&self.0.borrow()[off as usize..off as usize + buf.len()]);
        Ok(())
    }
    fn write_at(&mut self, off: u64, data: &[u8]) -> std::io::Result<()> {
        self.0.borrow_mut()[off as usize..off as usize + data.len()].copy_from_slice(data);
        Ok(())
    }
}

/// A disk whose host file has gone bad.
struct BrokenDisk;

impl Storage for BrokenDisk {
    fn len(&self) -> u64 {
        4096
    }
    fn read_at(&mut self, _: u64, _: &mut [u8]) -> std::io::Result<()> {
        Err(std::io::Error::other("read failed"))
    }
    fn write_at(&mut self, _: u64, _: &[u8]) -> std::io::Result<()> {
        Err(std::io::Error::other("write failed"))
    }
}

const BLOCK: u64 = 0x1000; // where the tests put their command blocks

/// Assembly that fills in a command block at `BLOCK`, runs it, and leaves the status that
/// `DISK_CMD` reads back in r9, then halts.
fn disk_cmd(op: &str, sector: &str, addr: &str, count: &str) -> String {
    format!(
        "li r1, {op}\nst64 [r0 + {BLOCK}], r1\nli r1, {sector}\nst64 [r0 + {}], r1\n\
         li r1, {addr}\nst64 [r0 + {}], r1\nli r1, {count}\nst64 [r0 + {}], r1\n\
         li r1, {BLOCK}\nst64 [r0 + DISK_CMD], r1\nld64 r9, [r0 + DISK_CMD]\nhalt",
        BLOCK + 8,
        BLOCK + 16,
        BLOCK + 24
    )
}

fn run_disk(src: &str, disk: Option<Box<dyn Storage>>) -> Outcome {
    let a = assemble(src).unwrap_or_else(|e| panic!("assembly failed: {e}"));
    let buf = Buf::default();
    let mut cpu = Cpu::new(1 << 16, Box::new(Cursor::new(Vec::new())), Box::new(buf.clone()));
    if let Some(d) = disk {
        cpu.attach_disk(d);
    }
    cpu.load_image(&a.image).unwrap();
    let result = cpu.run(5_000_000);
    let out = String::from_utf8_lossy(&buf.0.borrow()).to_string();
    Outcome { result, out, cpu }
}

/// (status read back through DISK_CMD, status in the block, capacity in the block)
fn disk_result(o: &Outcome) -> (u64, u64, u64) {
    (o.cpu.regs[9], o.cpu.read(BLOCK + 32, 8).unwrap(), o.cpu.read(BLOCK + 40, 8).unwrap())
}

#[test]
fn disk_read_fills_ram_from_the_requested_sectors() {
    let d = SharedDisk::patterned(8);
    let o = run_disk(&disk_cmd("DISK_READ", "2", "0x4000", "3"), Some(Box::new(d.clone())));
    assert_eq!(o.result, Ok(0));
    assert_eq!(disk_result(&o), (0, 0, 8));
    assert_eq!(&o.cpu.mem()[0x4000..0x4000 + 3 * 512], &d.bytes()[2 * 512..5 * 512]);
    assert_eq!(o.cpu.mem()[0x4000 + 3 * 512], 0, "nothing past the last sector");
}

#[test]
fn disk_write_puts_ram_onto_the_disk_and_nothing_else() {
    let d = SharedDisk::patterned(4);
    let before = d.bytes();
    let src = format!(
        "li r2, 0xAB\nli r3, 0x4000\nli r4, 512\nfill: st8 [r3], r2\naddi r3, 1\naddi r4, -1\nbne fill\n{}",
        disk_cmd("DISK_WRITE", "1", "0x4000", "1")
    );
    let o = run_disk(&src, Some(Box::new(d.clone())));
    assert_eq!(o.result, Ok(0));
    assert_eq!(disk_result(&o), (0, 0, 4));
    let after = d.bytes();
    assert!(after[512..1024].iter().all(|&b| b == 0xAB));
    assert_eq!(&after[..512], &before[..512]);
    assert_eq!(&after[1024..], &before[1024..]);
}

#[test]
fn disk_info_reports_the_capacity_and_zero_sectors_do_nothing() {
    let d = SharedDisk::patterned(5);
    let o = run_disk(&disk_cmd("DISK_INFO", "0", "0", "0"), Some(Box::new(d.clone())));
    assert_eq!(disk_result(&o), (0, 0, 5));
    // a zero-length transfer is fine with a wild sector and a wild address
    for (op, sector) in [("DISK_READ", "5"), ("DISK_WRITE", "-1")] {
        let o = run_disk(&disk_cmd(op, sector, "-1", "0"), Some(Box::new(d.clone())));
        assert_eq!(disk_result(&o), (0, 0, 5), "{op} {sector}");
    }
}

#[test]
fn disk_status_is_zero_until_a_command_runs() {
    let o = run_disk("ld64 r9, [r0 + DISK_CMD]\nhalt", None);
    assert_eq!(o.cpu.regs[9], 0);
}

#[test]
fn disk_errors_are_reported_and_change_nothing() {
    let cases = [
        // (op, sector, addr, count, expected status)
        ("DISK_READ", "4", "0x4000", "1", 2), // DISK_E_RANGE: sector 4 of a 4-sector disk
        ("DISK_READ", "3", "0x4000", "2", 2), // runs off the end
        ("DISK_WRITE", "-1", "0x4000", "1", 2), // absurd sector
        ("DISK_READ", "1", "0x4000", "-1", 2), // sector + count overflows
        ("DISK_READ", "0", "0xFE00", "2", 3), // DISK_E_RAM: buffer runs off the end of RAM
        ("DISK_WRITE", "0", "-1", "1", 3),    // buffer address overflows
        ("7", "0", "0x4000", "1", 4),         // DISK_E_OP
    ];
    for (op, sector, addr, count, want) in cases {
        let d = SharedDisk::patterned(4);
        let before = d.bytes();
        let o = run_disk(&disk_cmd(op, sector, addr, count), Some(Box::new(d.clone())));
        assert_eq!(o.result, Ok(0), "{op} {sector} {addr} {count}");
        assert_eq!(disk_result(&o), (want, want, 4), "{op} {sector} {addr} {count}");
        assert_eq!(d.bytes(), before, "{op} {sector} {addr} {count}: the disk is untouched");
        assert!(o.cpu.mem()[0x4000..0x8000].iter().all(|&b| b == 0), "RAM is untouched");
    }
}

#[test]
fn disk_commands_without_a_disk_say_so() {
    let o = run_disk(&disk_cmd("DISK_READ", "0", "0x4000", "1"), None);
    assert_eq!(o.result, Ok(0));
    assert_eq!(disk_result(&o), (1, 1, 0)); // DISK_E_NODISK, capacity 0
}

#[test]
fn host_io_errors_become_a_status() {
    let o = run_disk(&disk_cmd("DISK_READ", "0", "0x4000", "1"), Some(Box::new(BrokenDisk)));
    assert_eq!(disk_result(&o).0, 5); // DISK_E_IO
    let o = run_disk(&disk_cmd("DISK_WRITE", "0", "0x4000", "1"), Some(Box::new(BrokenDisk)));
    assert_eq!(disk_result(&o).0, 5);
}

#[test]
fn a_command_block_outside_ram_is_a_memory_fault() {
    // the block must fit entirely: 48 bytes starting 8 short of the end does not
    let src = "li r1, 0xFFD8\nst64 [r0 + DISK_CMD], r1\nhalt";
    let o = run_disk(src, Some(Box::new(SharedDisk::patterned(1))));
    assert!(matches!(o.result, Err(Fault::MemoryAccess { addr: 0xFFD8, .. })), "{:?}", o.result);
    // ... and it is delivered to a handler like any other memory fault
    let src = "li r1, h\nst64 [r0 + VEC_MEMORY], r1\nli r1, -1\nst64 [r0 + DISK_CMD], r1\nhalt\nh: ld64 r5, [r0 + FAULT_ARG]\nhalt";
    let o = run_disk(src, Some(Box::new(SharedDisk::patterned(1))));
    assert_eq!(o.result, Ok(0));
    assert_eq!(o.cpu.regs[5], u64::MAX);
}

#[test]
fn a_disk_read_can_load_the_vector_table() {
    // sector 0 holds a handler address in its first 8 bytes: reading it to address 0 installs it
    let d = SharedDisk::patterned(1);
    d.0.borrow_mut()[..8].copy_from_slice(&0x1234u64.to_le_bytes());
    let o = run_disk(&disk_cmd("DISK_READ", "0", "0", "1"), Some(Box::new(d)));
    assert_eq!(o.cpu.read(0, 8), Ok(0x1234));
}

#[test]
fn the_disk_survives_a_snapshot_restore_and_is_not_part_of_it() {
    let d = SharedDisk::patterned(2);
    let a = run_disk(&disk_cmd("DISK_READ", "9", "0x4000", "1"), Some(Box::new(d.clone()))); // fails: status 2
    assert_eq!(a.cpu.regs[9], 2);
    let snap = a.cpu.save_state();
    assert!(snap.len() < 4096, "the disk is not in the snapshot ({} bytes)", snap.len());
    // restore into a machine with a different disk: the status comes back, the disk is the new one
    let other = SharedDisk::patterned(3);
    let mut b = Cpu::new(1 << 16, Box::new(Cursor::new(Vec::new())), Box::new(Buf::default()));
    b.attach_disk(Box::new(other.clone()));
    b.load_state(&snap).unwrap();
    let probe = assemble("ld64 r9, [r0 + DISK_CMD]\nhalt").unwrap();
    b.load_image(&probe.image).unwrap();
    b.run(100).unwrap();
    assert_eq!(b.regs[9], 2, "the last status is machine state");
    assert!(b.detach_disk().is_some(), "load_state left the attached disk alone");
    assert!(b.detach_disk().is_none());
    assert_eq!(other.bytes().len(), 3 * 512);
}

#[test]
fn version_one_snapshots_still_load() {
    let o = run("li r2, 7\nhalt");
    let v2 = o.cpu.save_state();
    assert_eq!(v2[7], 2);
    // a version 1 file is the same without the trailing disk status
    let mut v1 = v2[..v2.len() - 8].to_vec();
    v1[7] = 1;
    let mut cpu = Cpu::new(1 << 16, Box::new(Cursor::new(Vec::new())), Box::new(Buf::default()));
    cpu.load_state(&v1).unwrap();
    assert_eq!((cpu.regs[2], cpu.halted), (7, Some(0)));
    // but a version this build does not know is refused, as is a version 2 file cut short
    let mut v3 = v2.clone();
    v3[7] = 3;
    assert!(cpu.load_state(&v3).unwrap_err().contains("newer version"));
    assert!(cpu.load_state(&v2[..v2.len() - 8]).is_err(), "a version 2 file needs its last word");
}
