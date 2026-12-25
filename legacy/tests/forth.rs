//! Drives examples/forth.asm with scripted keyboard input.
//!
//! The Forth echoes what it reads and prints " ok" after each line, so a session is a transcript:
//! `val("2 3 + .")` runs one line and returns what the line printed, between the echo and the " ok".

use std::cell::RefCell;
use std::io::{Cursor, Write};
use std::rc::Rc;
use vcomp::asm::{assemble_file, Assembled};
use vcomp::audio::{Clock, VecSink};
use vcomp::cpu::Cpu;
use vcomp::disk::Storage;
use vcomp::fs::Fs;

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

#[derive(Clone)]
struct Shared(Rc<RefCell<Vec<u8>>>);

impl Storage for Shared {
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

struct Run {
    out: String,
    cpu: Cpu,
    asm: Assembled,
    heard: Rc<RefCell<Vec<i16>>>,
    result: Result<i32, vcomp::cpu::Fault>,
}

const BANNER: &str = "vcomp forth - WORDS lists the vocabulary, BYE quits\n";

fn assembled() -> Assembled {
    assemble_file(concat!(env!("CARGO_MANIFEST_DIR"), "/examples/forth.asm")).unwrap()
}

/// Type `input` at the Forth, with an optional disk, and run until it ends.
fn run_with(input: &str, disk: Option<Vec<u8>>) -> Run {
    let asm = assembled();
    let out = Buf::default();
    let mut cpu = Cpu::new(1 << 20, Box::new(Cursor::new(input.as_bytes().to_vec())), Box::new(out.clone()));
    if let Some(d) = disk {
        cpu.attach_disk(Box::new(Shared(Rc::new(RefCell::new(d)))));
    }
    let heard = Rc::new(RefCell::new(Vec::new()));
    cpu.attach_audio(Box::new(VecSink(heard.clone())));
    cpu.set_audio_clock(Clock::Steps(8));
    cpu.load_image(&asm.image).unwrap();
    let result = cpu.run(400_000_000);
    let out = String::from_utf8_lossy(&out.0.borrow()).to_string();
    Run { out, cpu, asm, heard, result }
}

fn run(input: &str) -> Run {
    run_with(input, None)
}

/// What one line prints (between its echo and the " ok" after it).
fn val(code: &str) -> String {
    let r = run(&format!("{code}\n"));
    assert_eq!(r.result, Ok(0), "{code}: {}", r.out);
    let rest = r.out.strip_prefix(BANNER).unwrap_or_else(|| panic!("no banner: {:?}", r.out));
    let rest = rest.strip_prefix(&format!("{code}\n")).unwrap_or_else(|| panic!("no echo of {code:?}: {rest:?}"));
    rest.strip_suffix(" ok\n").unwrap_or(rest).to_string()
}

/// Several lines in one session; returns the whole transcript after the banner.
fn session(lines: &[&str]) -> String {
    let r = run(&(lines.join("\n") + "\n"));
    assert_eq!(r.result, Ok(0), "{}", r.out);
    r.out.strip_prefix(BANNER).unwrap().to_string()
}

fn check(cases: &[(&str, &str)]) {
    for (code, want) in cases {
        assert_eq!(val(code), *want, "{code}");
    }
}

fn q(cpu: &Cpu, addr: u64) -> u64 {
    u64::from_le_bytes(cpu.mem()[addr as usize..addr as usize + 8].try_into().unwrap())
}

/// The dictionary, newest first: (entry address, name, flags, xt).
fn dictionary(r: &Run) -> Vec<(u64, String, u8, u64)> {
    let mut e = q(&r.cpu, r.asm.symbols["v_latest"]);
    let mut v = Vec::new();
    while e != 0 {
        let flags = r.cpu.mem()[e as usize + 16];
        let len = (flags & 0x3f) as usize;
        let name = String::from_utf8_lossy(&r.cpu.mem()[e as usize + 17..e as usize + 17 + len]).to_string();
        v.push((e, name, flags, q(&r.cpu, e + 8)));
        e = q(&r.cpu, e);
    }
    v
}

/// The disassembly of a word compiled by the session, one string per instruction.
fn code_of(r: &Run, name: &str) -> Vec<String> {
    let dict = dictionary(r);
    let (entry, _, _, xt) = dict.iter().find(|(_, n, _, _)| n.eq_ignore_ascii_case(name)).unwrap_or_else(|| panic!("no word {name}"));
    let dp = q(&r.cpu, r.asm.symbols["v_dp"]);
    // the code ends where the next thing made after it starts
    let end = dict.iter().map(|(e, ..)| *e).filter(|e| e > entry).min().unwrap_or(dp);
    let syms = r.asm.symbols.iter().map(|(k, v)| (*v, k.clone())).collect();
    vcomp::disasm::disassemble(&r.cpu.mem()[*xt as usize..end as usize], *xt, Some(&syms))
        .into_iter()
        .map(|l| l.text)
        .collect()
}

// ---------------------------------------------------------------- start-up

#[test]
fn it_starts_with_a_banner_and_a_clean_prelude() {
    let r = run("");
    assert_eq!(r.result, Ok(0));
    assert_eq!(r.out, BANNER, "the prelude loads without a word of complaint");
    assert_eq!(val(""), "");
    assert!(session(&["1 2 +"]).ends_with("1 2 +\n ok\n"));
}

#[test]
fn the_kernel_leaves_room_for_the_file_system_buffers() {
    let a = assembled();
    assert!(a.image.len() < 0x7000 - 0x100, "{} bytes would run into the file-system buffers", a.image.len());
    assert!(a.symbols["prelude_end"] < 0x7000);
}

#[test]
fn blank_lines_and_prompts() {
    // a finished line says " ok"; a line that leaves a definition open says " compiled"
    assert_eq!(session(&["", "1 .", "", ": x 1 2", "+ ;"]), "\n ok\n1 .\n1  ok\n\n ok\n: x 1 2\n compiled\n+ ;\n ok\n");
}

// ---------------------------------------------------------------- numbers and arithmetic

#[test]
fn arithmetic() {
    check(&[
        ("2 3 + .", "5 "),
        ("2 3 - .", "-1 "),
        ("6 7 * .", "42 "),
        ("-7 2 / .", "-3 "),
        ("-7 2 mod .", "-1 "),
        ("7 -2 /mod . .", "-3 1 "),
        ("5 negate . -5 negate .", "-5 5 "),
        ("5 1+ . 5 1- . 5 2* . -5 2/ .", "6 4 10 -3 "),
        ("5 cells . 3 cell+ .", "40 11 "),
        ("12 10 and . 12 10 or . 12 10 xor . 0 invert .", "8 14 6 -1 "),
        ("1 10 lshift . 1024 3 rshift . -1 63 rshift .", "1024 128 1 "),
        ("-5 abs . 5 abs .", "5 5 "),
        ("3 9 min . 3 9 max . -3 -9 min .", "3 9 -9 "),
        ("10 3 4 */ .", "7 "),
        ("$7fffffffffffffff 1 + .", "-9223372036854775808 "),
        ("-1 u.", "18446744073709551615 "),
    ]);
}

#[test]
fn comparisons_are_minus_one_or_zero() {
    check(&[
        ("1 2 < . 2 1 < . 1 1 < .", "-1 0 0 "),
        ("1 2 > . 2 1 > . 1 1 > .", "0 -1 0 "),
        ("1 2 <= . 2 1 <= . 1 1 <= .", "-1 0 -1 "),
        ("1 2 >= . 2 1 >= . 1 1 >= .", "0 -1 -1 "),
        ("1 1 = . 1 2 = .", "-1 0 "),
        ("1 1 <> . 1 2 <> .", "0 -1 "),
        ("-1 1 < . -1 1 u< . -1 1 u> .", "-1 0 -1 "),
        ("0 0= . 5 0= . -1 0< . 0 0< . 3 0> . 0 0<> . 7 0<> .", "-1 0 -1 0 -1 0 -1 "),
        ("5 1 10 within . 10 1 10 within . 1 1 10 within . 0 1 10 within .", "-1 0 -1 0 "),
        ("true . false .", "-1 0 "),
    ]);
}

#[test]
fn numbers_in_any_base_and_with_prefixes() {
    check(&[
        ("hex ff . 10 . decimal 10 .", "ff 10 10 "),
        ("hex FF . ff . decimal", "ff ff "),
        ("$ff . #10 . %101 .", "255 10 5 "),
        ("-$10 . -#10 . -%11 .", "-16 -10 -3 "),
        ("'A' . 'z' . '~' .", "65 122 126 "),
        ("binary 101 . decimal 101 .", "101 101 "),
        ("2 base ! 1010 decimal . 36 base ! zz decimal .", "10 1295 "),
        ("hex -1 u. decimal", "ffffffffffffffff "),
        ("0 . -0 . 007 .", "0 0 7 "),
        ("9223372036854775807 .", "9223372036854775807 "),
    ]);
}

#[test]
fn things_that_are_not_numbers() {
    for word in ["12x", "1.5", "--1", "$", "$g", "#a", "%2", "0x10", "''", "'ab'", "zz"] {
        assert_eq!(val(word), format!("{word} ?\n"), "{word}");
    }
    assert_eq!(val("hex zz decimal"), "zz ?\n", "zz is only a number in base 36 - and the error did not leave us in hex");
    assert_eq!(val("hex zz decimal 10 ."), "zz ?\n", "the rest of the line is dropped");
}

#[test]
fn printing_in_columns() {
    check(&[
        ("5 3 .r", "  5"),
        ("-5 6 .r", "    -5"),
        ("123456 3 .r", "123456"),
        ("0 1 .r 0 3 u.r", "0  0"),
        ("-1 3 .r", " -1"),
        ("3 spaces .\" |\"", "   |"),
        ("0 spaces -4 spaces .\" |\"", "|"),
    ]);
}

// ---------------------------------------------------------------- the stack

#[test]
fn stack_words() {
    check(&[
        ("1 2 swap . .", "1 2 "),
        ("1 2 over . . .", "1 2 1 "),
        ("1 2 3 rot . . .", "1 3 2 "),
        ("1 2 3 -rot . . .", "2 1 3 "),
        ("1 2 nip .", "2 "),
        ("1 2 tuck . . .", "2 1 2 "),
        ("1 2 2dup . . . .", "2 1 2 1 "),
        ("1 2 3 4 2swap . . . .", "2 1 4 3 "),
        ("1 2 3 4 2over . . . . . .", "2 1 4 3 2 1 "),
        ("1 2 2drop depth .", "0 "),
        ("5 ?dup . . 0 ?dup .", "5 5 0 "),
        ("depth . 1 2 3 depth . drop drop drop", "0 3 "),
        ("10 20 30 2 pick . 0 pick . drop drop drop", "10 30 "),
        ("1 >r 2 r@ . r> . .", "1 1 2 "),
        ("1 2 3 .s", "<3> 1 2 3 "),
        (".s", "<0> "),
    ]);
}

#[test]
fn underflow_is_caught_and_the_stack_is_reset() {
    assert_eq!(val("drop"), "stack underflow\n");
    assert_eq!(val("1 +"), "stack underflow\n");
    assert_eq!(val("+ 1 2 +"), "stack underflow\n", "the error stops the line");
    let t = session(&["1 2 3", "drop drop drop drop", ".s"]);
    assert!(t.contains("stack underflow\n.s\n<0> "), "{t}");
}

// ---------------------------------------------------------------- compiling

#[test]
fn colon_definitions() {
    let t = session(&[": sq dup * ;", "7 sq .", ": cube dup sq * ;", "3 cube .", ": SQ 0 ;", "5 sq ."]);
    assert!(t.contains("49  ok\n") && t.contains("27  ok\n"), "{t}");
    assert!(t.ends_with("5 sq .\n0  ok\n"), "a redefinition replaces the old word from then on: {t}");
    assert_eq!(val(": f 1 2 + . ; f f"), "3 3 ");
    // words compiled earlier keep calling the old definition
    let t = session(&[": a 1 ;", ": b a 10 + ;", ": a 2 ;", "b . a ."]);
    assert!(t.ends_with("11 2  ok\n"), "{t}");
}

#[test]
fn recursion() {
    let t = session(&[
        ": fact dup 1 > if dup 1- recurse * then ;",
        "10 fact . 1 fact . 20 fact .",
        ": fib dup 2 < if exit then dup 1- recurse swap 2 - recurse + ;",
        "20 fib .",
    ]);
    assert!(t.contains("3628800 1 2432902008176640000  ok\n"), "{t}");
    assert!(t.ends_with("6765  ok\n"), "{t}");
}

#[test]
fn if_else_then() {
    let t = session(&[
        ": sign dup 0< if drop -1 else 0> if 1 else 0 then then ;",
        "5 sign . -5 sign . 0 sign .",
        ": t if 1 else 2 then . ;",
        "0 t -1 t 7 t",
        ": nothing if then ;",
        "0 nothing 1 nothing depth .",
        ": three-way dup 1 = if drop .\" one\" else dup 2 = if drop .\" two\" else drop .\" many\" then then ;",
        "1 three-way 2 three-way 3 three-way",
    ]);
    assert!(t.contains("1 -1 0  ok\n"), "{t}");
    assert!(t.contains("2 1 1  ok\n"), "{t}");
    assert!(t.contains("0  ok\n"), "{t}");
    assert!(t.contains("onetwomany ok\n"), "{t}");
}

#[test]
fn begin_loops() {
    let t = session(&[
        ": count-to 0 begin 1+ dup 5 = until ;",
        "count-to .",
        ": w 0 begin dup 4 < while 1+ repeat ;",
        "w .",
        ": w0 begin 0 while .\" never\" repeat .\" skipped\" ;",
        "w0",
        ": forever 0 begin 1+ dup 100 = if exit then again ;",
        "forever .",
        ": nested 0 3 0 do 4 begin 1- dup 0 = until drop 1+ loop ;",
        "nested .",
    ]);
    assert!(t.contains("5  ok\n") && t.contains("4  ok\n") && t.contains("skipped ok\n"), "{t}");
    assert!(t.contains("100  ok\n") && t.ends_with("3  ok\n"), "{t}");
}

#[test]
fn do_loops() {
    check(&[
        (": t 5 0 do i . loop ; t", "0 1 2 3 4 "),
        (": t 10 0 do i . 3 +loop ; t", "0 3 6 9 "),
        (": t 0 10 do i . -3 +loop ; t", "10 7 4 1 "),
        (": t 0 10 do i . -1 +loop ; t", "10 9 8 7 6 5 4 3 2 1 0 "),
        (": t 5 5 ?do i . loop .\" empty\" ; t", "empty"),
        (": t 5 4 ?do i . loop ; t", "4 "),
        (": t -3 -6 do i . loop ; t", "-6 -5 -4 "),
        (": t 3 0 do 2 0 do j . i . loop loop ; t", "0 0 0 1 1 0 1 1 2 0 2 1 "),
        (": t 3 0 do i . leave .\" no\" loop .\" after\" ; t", "0 after"),
        (": t 10 0 do i 5 = if leave then i . loop ; t", "0 1 2 3 4 "),
        (": t 3 0 do 3 0 do i j = if leave then i . loop .\" | \" loop ; t", "| 0 | 0 1 | "),
        (": t 4 0 ?do i 2 = if leave then i . loop .\" x\" ; t", "0 1 x"),
        (": t 0 0 ?do leave loop .\" y\" ; t", "y"),
        (": t 10 0 do i 3 = if unloop exit then i . loop .\" not reached\" ; t", "0 1 2 "),
        (": t 0 begin 1+ dup 3 0 do i . loop 4 = until ; t", "0 1 2 0 1 2 0 1 2 0 1 2 "),
        // a loop that crosses the largest and smallest numbers
        ("hex : t 7fffffffffffffff 7ffffffffffffffe do i u. loop ; t decimal", "7ffffffffffffffe "),
        ("hex : t 8000000000000001 7fffffffffffffff do i u. 1 +loop ; t decimal", "7fffffffffffffff 8000000000000000 "),
        ("hex : t 8000000000000001 8000000000000000 ?do i u. loop ; t decimal", "8000000000000000 "),
        ("hex : t 7fffffffffffffff 7ffffffffffffffd do i u. 2 +loop ; t decimal", "7ffffffffffffffd "),
    ]);
}

#[test]
fn the_return_stack_is_balanced_after_loops_and_exits() {
    // each of these would corrupt the caller's return address if a loop left something behind
    let t = session(&[
        ": a 3 0 do i drop loop ;",
        ": b a a a ;",
        ": c 5 0 do 5 0 do i 3 = if leave then loop loop ;",
        ": d 5 0 do i 2 = if unloop exit then loop ;",
        ": e b c d b ;",
        "e .\" fine\"",
        "depth .",
    ]);
    assert!(t.ends_with("fine ok\ndepth .\n0  ok\n"), "{t}");
}

// ---------------------------------------------------------------- defining words and the compiler

#[test]
fn variables_constants_and_create() {
    check(&[
        ("variable v 5 v ! v @ .", "5 "),
        ("variable v 5 v ! 3 v +! v @ .", "8 "),
        ("99 constant n n . n n + .", "99 198 "),
        ("create buf 3 , 4 , 5 , buf 8 + @ . buf 16 + @ .", "4 5 "),
        ("create bytes 10 c, 20 c, 30 c, bytes 1+ c@ . bytes 2 + c@ .", "20 30 "),
        ("here 5 , here swap - .", "8 "),
        ("here 3 allot here swap - .", "3 "),
        ("create x 7 , x @ . x ' x >body = .", "7 -1 "),
        ("variable a variable b a b = . a b - 0= .", "0 0 "),
        ("create arr 5 cells allot arr 5 cells erase 3 arr 2 cells + ! arr 2 cells + @ . arr @ .", "3 0 "),
    ]);
}

#[test]
fn does_makes_defining_words() {
    check(&[
        (": const create , does> @ ; 42 const answer answer . answer 1+ .", "42 43 "),
        (": twice create 2 * , does> @ + ; 5 twice ten 1 ten .", "11 "),
        (
            ": array create cells allot does> swap cells + ; 5 array a 7 2 a ! 9 4 a ! 2 a @ . 4 a @ . 0 a @ .",
            "7 9 0 ",
        ),
        (
            ": counter create 0 , does> 1 over +! @ ; counter c1 counter c2 c1 . c1 . c2 . c1 .",
            "1 2 1 3 ",
        ),
        (": adder create , does> @ + ; 10 adder +10 5 +10 . -3 +10 .", "15 7 "),
        (": def create does> drop 77 ; def thing thing . thing .", "77 77 "),
    ]);
}


#[test]
fn tick_execute_postpone_and_friends() {
    check(&[
        (": sq dup * ; 5 ' sq execute .", "25 "),
        (": sq dup * ; : t ['] sq execute ; 6 t .", "36 "),
        (": lit [ 7 6 * ] literal ; lit .", "42 "),
        (": t [ 3 ] literal [ 4 ] literal + ; t .", "7 "),
        (": sq dup * ; : twice postpone sq postpone sq ; immediate : t twice ; 3 t .", "81 "),
        (": ten 10 ; : t postpone ten ; immediate : u t t + ; u .", "20 "),
        (": go 1 . ; : g2 [ ' go compile, ] ; g2", "1 "),
        (": t state @ . ; immediate : u t ; t", "1 0 "),
        (": t [ state @ ] literal ; t .", "0 "),
        ("state @ . : x [ state @ ] literal ; x .", "0 0 "),
        ("latest @ here < .", "-1 "),
    ]);
}

#[test]
fn strings_and_comments() {
    check(&[
        (".\" hi there\"", "hi there"),
        (": t .\" a\" .\" b\" ; t", "ab"),
        (": t s\" hello\" type ; t", "hello"),
        (": t s\" hello\" nip . ; t", "5 "),
        (": t s\" \" nip . ; t", "0 "),
        ("( a comment ) 1 .", "1 "),
        ("1 ( two ) 2 ( three ) + .", "3 "),
        ("1 . \\ the rest is ignored 2 .", "1 "),
        (": t ( inside ) 5 ( a definition ) . ; t", "5 "),
        ("char A . char hello .", "65 104 "),
        (": t [char] * emit [char] ! emit ; t", "*!"),
        ("65 emit 66 emit 10 emit", "AB\n"),
        ("cr", "\n"),
        (": t .\" x\" cr .\" y\" ; t", "x\ny"),
    ]);
}

// ---------------------------------------------------------------- memory

#[test]
fn memory_words() {
    check(&[
        ("variable v 123 v ! v @ .", "123 "),
        ("variable v -1 v ! v c@ . v @ .", "255 -1 "),
        ("variable v 0 v ! 65 v c! v @ .", "65 "),
        ("variable v 1 v ! 10 v +! -3 v +! v @ .", "8 "),
        ("create b 8 allot b 8 65 fill b c@ . b 7 + c@ . b 8 + c@ .", "65 65 0 "),
        ("create b 4 allot b 4 66 fill b 2 erase b c@ . b 2 + c@ .", "0 66 "),
        ("create a 1 c, 2 c, 3 c, create b 3 allot a b 3 move b c@ . b 2 + c@ .", "1 3 "),
        // overlapping moves must not smear
        ("create a 1 c, 2 c, 3 c, 4 c, a a 1+ 3 move a c@ . a 1+ c@ . a 3 + c@ .", "1 1 3 "),
        ("create a 1 c, 2 c, 3 c, 4 c, a 1+ a 3 move a c@ . a 2 + c@ .", "2 4 "),
        ("create a 5 c, 6 c, 0 c, 0 c, a a 2 + 2 move a 2 + c@ . a 3 + c@ .", "5 6 "),
        ("create p 11 , 22 , p 2@ . .", "11 22 "),
        ("here 8 allot here swap - .", "8 "),
        ("create s 3 c, 97 c, 98 c, 99 c, s count type", "abc"),
        ("pad here <> .", "-1 "),
        ("1 cells . 2 chars . 1 char+ .", "8 2 2 "),
    ]);
}

// ---------------------------------------------------------------- errors

#[test]
fn an_unknown_word_stops_the_line_and_names_itself() {
    assert_eq!(val("1 2 frobnicate 3 ."), "frobnicate ?\n");
    let t = session(&["1 2 nope", ".s", "3 ."]);
    assert!(t.contains("nope ?\n.s\n<0> "), "an error resets the stack: {t}");
    assert!(t.ends_with("3 .\n3  ok\n"), "and the next line works: {t}");
}

#[test]
fn an_error_inside_a_definition_throws_the_definition_away() {
    let t = session(&[": good 1 ;", ": bad good nonsense ;", "bad", "good .", ": bad2 2 ;", "bad2 ."]);
    assert!(t.contains("nonsense ?\n"), "{t}");
    assert!(t.contains("bad ?\n"), "the half-made word is not left in the dictionary: {t}");
    assert!(t.contains("1  ok\n") && t.ends_with("2  ok\n"), "{t}");
    // and the dictionary space comes back
    let r = run(": good 1 ;\nhere .\n: bad nonsense ;\nhere .\n");
    let nums: Vec<&str> = r.out.lines().filter(|l| l.ends_with("  ok") && l.chars().next().unwrap().is_ascii_digit()).collect();
    assert_eq!(nums.len(), 2, "{}", r.out);
    assert_eq!(nums[0], nums[1], "HERE is back where it was");
}

#[test]
fn compile_only_words_and_mismatched_control_structures() {
    assert_eq!(val("if"), "compile-only word\n");
    assert_eq!(val("then"), "compile-only word\n");
    assert_eq!(val("; "), "compile-only word\n");
    assert_eq!(val("do"), "compile-only word\n");
    assert_eq!(val("loop"), "compile-only word\n");
    assert_eq!(val("exit"), "compile-only word\n");
    assert_eq!(val("recurse"), "compile-only word\n");
    assert_eq!(val("literal"), "compile-only word\n");
    assert_eq!(val(": x 1 then ;"), "control structure mismatch\n");
    assert_eq!(val(": x if ;"), "unbalanced control structure (or stack changed) before ;\n");
    assert_eq!(val(": x begin 1 then ;"), "control structure mismatch\n");
    assert_eq!(val(": x 1 0 do ;"), "unbalanced control structure (or stack changed) before ;\n");
    assert_eq!(val(": x leave ;"), "leave outside a loop\n");
    assert_eq!(val(": x ; ;"), "compile-only word\n");
    assert_eq!(val(": x 1 0 do if loop ;"), "control structure mismatch\n");
    assert_eq!(val(": x begin if again ;"), "control structure mismatch\n");
    assert_eq!(val(": x 1 0 do 1 begin loop ;"), "unbalanced control structure (or stack changed) before ;\n");
    assert_eq!(val(": x 1 until ;"), "control structure mismatch\n");
    // after any of those the system still works
    let t = session(&[": x 1 then ;", ": y 7 ;", "y ."]);
    assert!(t.ends_with("7  ok\n"), "{t}");
}

#[test]
fn names_are_case_insensitive_and_long_names_work() {
    check(&[
        (": Sq DUP * ; 4 sq . 5 SQ .", "16 25 "),
        ("1 2 SwAp . .", "1 2 "),
        (": abcdefghijklmnopqrstuvwxyz01234 1 ; abcdefghijklmnopqrstuvwxyz01234 .", "1 "),
    ]);
}

#[test]
fn faults_are_reported_and_the_system_carries_on() {
    let t = session(&["-1 @ .", "5 0 /", "7 .", "1 0 mod", "8 ."]);
    assert!(t.contains("memory fault"), "{t}");
    assert!(t.contains("divide by zero"), "{t}");
    assert!(t.contains("7  ok\n") && t.ends_with("8  ok\n"), "{t}");
    // a fault in the middle of a definition abandons nothing it should keep
    let t = session(&[": boom 1 0 / ;", ": fine 3 ;", "boom", "fine ."]);
    assert!(t.contains("divide by zero") && t.ends_with("3  ok\n"), "{t}");
}

#[test]
fn abort_and_bye() {
    let t = session(&["1 2 abort", ".s", ": t abort ;", "5 t", ".s"]);
    assert!(t.matches("<0> ").count() == 2, "{t}");
    let r = run("1 .\nbye\n2 .\n");
    assert_eq!(r.result, Ok(0));
    assert!(r.out.ends_with("1  ok\nbye\n") || r.out.ends_with("1  ok\nbye"), "{:?}", r.out);
    let r = run("1 .\n");
    assert_eq!(r.result, Ok(0), "the end of the input quits too");
}

// ---------------------------------------------------------------- INCLUDE and EVALUATE

fn disk_with(files: &[(&str, &str)]) -> Vec<u8> {
    let mut d = Shared(Rc::new(RefCell::new(vec![0u8; 256 * 512])));
    Fs::mkfs(&mut d).unwrap();
    {
        let mut fs = Fs::mount(&mut d).unwrap();
        let root = fs.root();
        for (n, c) in files {
            fs.write(n, root, c.as_bytes()).unwrap();
        }
    }
    let v = d.0.borrow().clone();
    v
}

fn on_disk(files: &[(&str, &str)], lines: &[&str]) -> String {
    let r = run_with(&(lines.join("\n") + "\n"), Some(disk_with(files)));
    assert_eq!(r.result, Ok(0), "{}", r.out);
    r.out.strip_prefix(BANNER).unwrap().to_string()
}

#[test]
fn include_runs_a_file_from_the_disk() {
    let t = on_disk(
        &[("lib.fs", ": triple dup dup + + ;\n: show .\" tripled: \" triple . cr ;\n7 show\n")],
        &["include lib.fs", "2 triple .", "5 show"],
    );
    assert!(t.contains("tripled: 21 \n ok\n"), "{t}");
    assert!(t.contains("6  ok\n") && t.ends_with("tripled: 15 \n ok\n"), "{t}");
}

#[test]
fn include_is_case_insensitive_about_keywords_and_handles_nesting() {
    let t = on_disk(
        &[
            ("main.fs", "INCLUDE inner.fs\n: both inner-word 1 + ;\n"),
            ("inner.fs", ": inner-word 41 ;\n\\ a comment line\n"),
        ],
        &["include main.fs", "both ."],
    );
    assert!(t.ends_with("42  ok\n"), "{t}");
}

#[test]
fn include_takes_a_path_through_directories() {
    let mut d = Shared(Rc::new(RefCell::new(vec![0u8; 256 * 512])));
    Fs::mkfs(&mut d).unwrap();
    {
        let mut fs = Fs::mount(&mut d).unwrap();
        let root = fs.root();
        fs.mkdir("lib", root).unwrap();
        fs.mkdir("lib/deep", root).unwrap();
        fs.write("lib/deep/answer.fs", root, b": answer 42 ;\n").unwrap();
        fs.write("lib/top.fs", root, b"include lib/deep/answer.fs\n: twice answer 2 * ;\n").unwrap();
    }
    let v = d.0.borrow().clone();
    let r = run_with("include /lib/top.fs\ntwice .\ninclude lib/deep\ninclude lib/nothing.fs\n", Some(v));
    assert_eq!(r.result, Ok(0), "{}", r.out);
    assert!(r.out.contains("84  ok\n"), "{}", r.out);
    assert!(r.out.contains("that is a directory\n") && r.out.contains("no such file\n"), "{}", r.out);
}

#[test]
fn include_reports_what_went_wrong() {
    let t = on_disk(&[("bad.fs", ": x 1 ;\nundefined-thing\n: y 2 ;\n")], &["include bad.fs", "x .", "y ."]);
    assert!(t.contains("undefined-thing ?"), "{t}");
    assert!(t.contains("1  ok\n"), "what came before the error stays: {t}");
    assert!(t.ends_with("y ?\n"), "and the rest of the file is not run: {t}");
    let t = on_disk(&[], &["include missing.fs", "1 ."]);
    assert!(t.contains("no such file\n") && t.ends_with("1  ok\n"), "{t}");
    // with no disk attached at all
    let r = run("include x.fs\n1 .\n");
    assert_eq!(r.result, Ok(0));
    assert!(r.out.ends_with("1  ok\n"), "{}", r.out);
}

#[test]
fn a_file_can_define_words_across_lines_and_comments() {
    let src = ": fizz ( n -- )\n  dup 15 mod 0= if drop .\" FizzBuzz\" exit then\n  dup 5 mod 0= if drop .\" Buzz\" exit then\n  dup 3 mod 0= if drop .\" Fizz\" exit then\n  . ;\n: fb 16 1 do i fizz space loop ;\nfb\n";
    let t = on_disk(&[("fb.fs", src)], &["include fb.fs"]);
    assert!(t.contains("1  2  Fizz 4  Buzz Fizz 7  8  Fizz Buzz 11  Fizz 13  14  FizzBuzz "), "{t}");
}

#[test]
fn evaluate_runs_a_string() {
    check(&[
        (": t s\" 2 3 + .\" evaluate ; t", "5 "),
        ("s\" : sq dup * ;\" evaluate 6 sq .", "36 "),
        (": t s\" 1 2\" evaluate + . ; t", "3 "),
    ]);
}

// ---------------------------------------------------------------- the machine code itself

#[test]
fn colon_definitions_are_real_machine_code() {
    let r = run(": sq dup * ;\n: cube dup sq * ;\n: pick-big 100 ;\n: lit42 42 ;\n");
    let sq = code_of(&r, "sq");
    assert_eq!(sq.len(), 5, "{sq:?}");
    assert_eq!(sq[0], "push lr");
    assert!(sq[1].starts_with("call") && sq[1].contains("w_dup"), "{sq:?}");
    assert!(sq[2].starts_with("call") && sq[2].contains("w_star"), "{sq:?}");
    assert_eq!(sq[3], "pop lr");
    assert_eq!(sq[4], "ret");
    let cube = code_of(&r, "cube");
    assert!(cube[2].starts_with("call 0x"), "a call to another colon word is a plain call: {cube:?}");
    let lit = code_of(&r, "lit42");
    assert_eq!(lit[1], "li r1, 42", "{lit:?}");
    assert_eq!(lit[2], "addi r13, -8");
    assert_eq!(lit[3], "st64 [r13], r1");
    let big = code_of(&r, "pick-big");
    assert_eq!(big[1], "li r1, 100");
}

#[test]
fn control_flow_compiles_to_native_branches() {
    let r = run(": t dup if 1 else 2 then drop ;\n: u begin 1- dup 0= until drop ;\n");
    let t = code_of(&r, "t").join("\n");
    assert!(t.contains("beq") && t.contains("jmp"), "{t}");
    let u = code_of(&r, "u").join("\n");
    assert!(u.contains("beq"), "UNTIL is a conditional branch backwards: {u}");
}

#[test]
fn the_dictionary_lists_user_words_first() {
    let r = run(": aaa 1 ;\n: bbb 2 ;\n");
    let d = dictionary(&r);
    assert_eq!(d[0].1, "bbb");
    assert_eq!(d[1].1, "aaa");
    assert_eq!(d[2].1, "DUMP", "the prelude's words follow, newest first");
    assert!(d.iter().any(|(_, n, f, _)| n == "IF" && f & 0x80 != 0), "IF is immediate");
    assert!(d.iter().any(|(_, n, f, _)| n == "DUP" && f & 0x80 == 0));
    let t = session(&["words"]);
    assert!(t.contains("bbb aaa ") || t.contains("DUMP"), "{t}");
}

#[test]
fn words_lists_the_vocabulary() {
    let t = session(&["words"]);
    for w in ["DUP", "SWAP", "DO", "LOOP", "CREATE", "DOES>", "INCLUDE", "NIP", "DUMP", "CASE"] {
        assert!(t.contains(&format!("{w} ")), "{w} missing from {t}");
    }
}

// ---------------------------------------------------------------- a few whole programs

#[test]
fn programs() {
    // primes below 50 by trial division
    let t = session(&[
        ": prime? ( n -- flag ) dup 2 < if drop 0 exit then",
        "  dup 2 ?do dup i mod 0= if drop 0 unloop exit then loop drop -1 ;",
        ": primes 50 2 do i prime? if i . then loop ;",
        "primes",
    ]);
    assert!(t.ends_with("2 3 5 7 11 13 17 19 23 29 31 37 41 43 47  ok\n"), "{t}");
    // greatest common divisor, and a table of squares with a variable
    let t = session(&[
        ": gcd begin dup while tuck mod repeat drop ;",
        "48 36 gcd . 17 5 gcd .",
        "variable total",
        ": sum-squares 0 total ! 11 1 do i dup * total +! loop total @ ;",
        "sum-squares .",
        "create tbl 5 cells allot",
        ": fill-tbl 5 0 do i i * tbl i cells + ! loop ;",
        ": show-tbl 5 0 do tbl i cells + @ . loop ;",
        "fill-tbl show-tbl",
    ]);
    assert!(t.contains("12 1  ok\n"), "{t}");
    assert!(t.contains("385  ok\n"), "{t}");
    assert!(t.ends_with("0 1 4 9 16  ok\n"), "{t}");
}

#[test]
fn a_long_session_does_not_run_out_of_anything() {
    // many definitions and many calls: the dictionary grows, the stacks stay balanced
    let mut lines = vec![];
    for i in 0..200 {
        lines.push(format!(": w{i} {i} + ;"));
    }
    lines.push(": run 0 w0 w1 w2 w199 ;".to_string());
    lines.push("run .".to_string());
    lines.push("depth .".to_string());
    let refs: Vec<&str> = lines.iter().map(|s| s.as_str()).collect();
    let t = session(&refs);
    assert!(t.ends_with("202  ok\ndepth .\n0  ok\n"), "{}", &t[t.len().saturating_sub(120)..]);
}

#[test]
fn input_longer_than_the_line_buffer_is_cut_not_crashed() {
    let long = "1 ".repeat(200);
    let t = session(&[&format!("{long}depth ."), "2 ."]);
    assert!(t.ends_with("2  ok\n"), "{}", &t[t.len().saturating_sub(100)..]);
}

#[test]
fn the_example_programs_run_from_a_disk() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/examples/forth/");
    let read = |n: &str| std::fs::read_to_string(format!("{dir}{n}")).unwrap();
    let (fizz, primes) = (read("fizzbuzz.fs"), read("primes.fs"));
    let t = on_disk(
        &[("fizzbuzz.fs", &fizz), ("primes.fs", &primes)],
        &["include fizzbuzz.fs", "15 fizzbuzz", "include primes.fs", "30 primes", "5000 primes"],
    );
    assert!(t.contains("1  2  Fizz 4  Buzz Fizz 7  8  Fizz Buzz 11  Fizz 13  14  FizzBuzz \n"), "{t}");
    assert!(t.contains("2 3 5 7 11 13 17 19 23 29 \n"), "{t}");
    assert!(t.contains("too big\n"), "{t}");
}

#[test]
fn the_prelude_is_what_the_image_embeds() {
    // forth.asm pulls prelude.fs in with .incbin; the last bytes of the image are that file
    let a = assembled();
    let prelude = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/examples/forth/prelude.fs")).unwrap();
    let start = a.symbols["prelude"] as usize - 0x100;
    assert_eq!(&a.image[start..start + prelude.len()], &prelude[..]);
    assert_eq!(a.symbols["prelude_end"] as usize - a.symbols["prelude"] as usize, prelude.len());
}

#[test]
fn forth_can_play_music() {
    let music = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/examples/forth/music.fs")).unwrap();
    let src = [
        "include music.fs",
        "0 440 square 4410 note  0 880 square 4410 note  1 220 triangle 8820 note  2 5 rest",
        "play .",
        "busy .",
        "counts @ . counts cell+ @ . counts 2 cells + @ .",
        "demo",
        "stop busy .",
    ];
    let mut r = run_with(&(src.join("\n") + "\n"), Some(disk_with(&[("music.fs", &music)])));
    assert_eq!(r.result, Ok(0), "{}", r.out);
    let t = r.out.strip_prefix(BANNER).unwrap().to_string();
    assert!(t.contains("play .\n0  ok\n"), "the song is accepted: {t}");
    assert!(t.contains("busy .\n3  ok\n"), "channels 0 and 1 are sounding (channel 2 has only a rest... which counts too): {t}");
    assert!(t.contains("counts @ . counts cell+ @ . counts 2 cells + @ .\n2 1 1  ok\n"), "{t}");
    assert!(t.contains("demo\n0  ok\n"), "{t}");
    assert!(t.ends_with("stop busy .\n0  ok\n"), "{t}");
    r.cpu.audio_finish();
    // the first song: channel 0 = A4 then A5 (4410 samples each), channel 1 = A3 triangle (8820): 8820 samples
    let h = r.heard.borrow();
    assert!(!h.is_empty() && h.iter().any(|&s| s != 0));
}

#[test]
fn forth_writes_notes_in_the_devices_format() {
    // NOTE stores a 16-bit tone (Hz + instrument) and a 16-bit duration, little-endian, in the channel's section
    let music = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/examples/forth/music.fs")).unwrap();
    let src = [
        "include music.fs",
        "3 1000 noise 700 note  3 0 sawtooth 65535 note  3 100 triangle 1 note",
        ": bytes ( n -- ) 0 ?do song section 3 * + i + c@ . loop ;",
        "12 bytes",
    ];
    let r = run_with(&(src.join("\n") + "\n"), Some(disk_with(&[("music.fs", &music)])));
    assert_eq!(r.result, Ok(0), "{}", r.out);
    // 1000 + 0xC000 = 0xC3E8, 700 = 0x02BC; 0x8000, 65535; 100, 1
    assert!(r.out.contains("12 bytes\n232 195 188 2 0 128 255 255 100 0 1 0  ok\n"), "{}", r.out);
}
