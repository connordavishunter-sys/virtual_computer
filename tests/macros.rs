//! Assembler macros: .macro / .endm, parameters, defaults, \@ and errors.

use std::cell::RefCell;
use std::io::{Cursor, Write};
use std::rc::Rc;
use vcomp::asm::{assemble, assemble_file};
use vcomp::cpu::Cpu;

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

/// Assemble and run; returns what the program printed.
fn output(src: &str) -> String {
    let a = assemble(src).unwrap_or_else(|e| panic!("assembly failed: {e}"));
    let buf = Buf::default();
    let mut cpu = Cpu::new(1 << 16, Box::new(Cursor::new(Vec::new())), Box::new(buf.clone()));
    cpu.load_image(&a.image).unwrap();
    assert_eq!(cpu.run(1_000_000), Ok(0));
    let s = String::from_utf8_lossy(&buf.0.borrow()).to_string();
    s
}

fn image(src: &str) -> Vec<u8> {
    assemble(src).unwrap_or_else(|e| panic!("assembly failed: {e}")).image
}

fn error(src: &str) -> String {
    match assemble(src) {
        Ok(_) => panic!("expected an error from:\n{src}"),
        Err(e) => e.to_string(),
    }
}

#[test]
fn a_macro_expands_to_exactly_what_was_written_by_hand() {
    let with = image(".macro inc r\naddi \\r, 1\n.endm\nli r1, 5\ninc r1\ninc r1\nhalt\n");
    let by_hand = image("li r1, 5\naddi r1, 1\naddi r1, 1\nhalt\n");
    assert_eq!(with, by_hand);
}

#[test]
fn parameters_are_substituted_wherever_they_appear() {
    let src = r#"
        .macro put reg, port
        st8 [r0 + \port], \reg      ; a comment that mentions \reg is harmless
        .endm
        li r2, 'o'
        put r2, CON_OUT
        li r2, 'k'
        put r2, CON_OUT
        halt"#;
    assert_eq!(output(src), "ok");
}

#[test]
fn defaults_fill_in_missing_or_empty_arguments() {
    let src = r#"
        .macro say ch=65, port=CON_OUT
        li r1, \ch
        st8 [r0 + \port], r1
        .endm
        say             ; both defaults: 'A'
        say 66          ; second default
        say , CON_OUT   ; empty first argument takes its default
        say 'z'
        halt"#;
    assert_eq!(output(src), "ABAz");
}

#[test]
fn local_labels_are_unique_per_expansion() {
    // each use has its own `top` and `done`: without \@ the second use would be a duplicate label
    let src = r#"
        .macro repeat_char ch, n
        li r2, \n
        li r1, \ch
top\@:  st8 [r0 + CON_OUT], r1
        addi r2, -1
        bne top\@
        jmp done\@
        halt                    ; never reached
done\@:
        .endm
        repeat_char 'a', 3
        repeat_char 'b', 2
        halt"#;
    assert_eq!(output(src), "aaabb");
}

#[test]
fn macros_can_use_macros_and_labels_can_precede_a_call() {
    let src = r#"
        .macro out c
        li r1, \c
        st8 [r0 + CON_OUT], r1
        .endm
        .macro out2 a, b
        out \a
        out \b
        .endm
        start:  out2 'h', 'i'
        OUT2 '!', 10            ; names are case-insensitive, like instructions
        halt"#;
    assert_eq!(output(src), "hi!\n");
    assert!(assemble(&format!("{src}\njmp start")).unwrap().symbols.contains_key("start"));
}

#[test]
fn arguments_keep_quotes_commas_and_brackets() {
    let src = r#"
        .macro keep text, mem
        .data
msg\@:  .string \text
        .text
        li r5, msg\@
        ld64 r6, \mem
        .endm
        keep "a, b: c", [r0 + 0x2000]
        halt"#;
    let a = assemble(src).unwrap();
    // the string was emitted whole, with its comma, colon and space
    let at = a.image.windows(8).position(|w| w == b"a, b: c\0").expect("string is in the image");
    assert!(at > 0);
}

#[test]
fn string_escapes_survive_unless_they_name_a_parameter() {
    // \n and \\ are not parameters here, so they reach .string untouched
    let src = ".macro line text\n.data\ns\\@: .string \"\\text\\n|\\\\n\"\n.text\n.endm\nline hi\nhalt\n";
    let a = assemble(src).unwrap();
    assert!(a.image.windows(7).any(|w| w == b"hi\n|\\n\0"), "{:?}", a.image);
    // ... but with a parameter called n, "\n" is that parameter: the documented catch
    let src = ".macro g n\n.data\n.string \"a\\n\"\n.text\n.endm\ng X\nhalt\n";
    let a = assemble(src).unwrap();
    assert!(a.image.windows(3).any(|w| w == b"aX\0"), "{:?}", a.image);
}

#[test]
fn a_parameter_followed_by_letters_needs_the_separator() {
    // \reg2 would be the parameter "reg2"; \reg\()2 is the argument followed by a 2
    let with = image(".macro twice reg\nmov \\reg\\()2, \\reg\n.endm\ntwice r1\nhalt\n");
    // mov r12, r1
    assert_eq!(with, image("mov r12, r1\nhalt\n"));
}

#[test]
fn the_section_in_force_is_restored_after_an_expansion() {
    let src = r#"
        .macro str s
        .data
m\@:    .string \s
        .text
        .endm
        .macro in_data_then_back
        .data
        .endm
        .data
tail:   .byte 1
        in_data_then_back
        .byte 2                 ; still in .data: the macro's own .data/.text switches don't leak
        .text
        str "hello"
        halt"#;
    let a = assemble(src).unwrap();
    // code first, then data in source order: the two bytes, then the string
    let code_len = (a.text_end - 0x100) as usize;
    assert_eq!(&a.image[code_len..code_len + 2], &[1, 2]);
    assert_eq!(&a.image[code_len + 2..code_len + 8], b"hello\0");
}

#[test]
fn macros_from_an_included_file_are_available_afterwards() {
    let dir = std::env::temp_dir().join(format!("vcomp-macro-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("m.asm"), ".macro bump r\naddi \\r, 1\n.endm\n").unwrap();
    std::fs::write(dir.join("main.asm"), ".include \"m.asm\"\nli r1, 1\nbump r1\nhalt\n").unwrap();
    let a = assemble_file(dir.join("main.asm").to_str().unwrap()).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(a.image, image("li r1, 1\naddi r1, 1\nhalt\n"));
}

#[test]
fn definition_errors() {
    let cases = [
        (".macro\nhalt\n.endm\n", "needs a name"),
        (".macro 9lives\n.endm\n", "needs a name"),
        (".macro li x\n.endm\n", "instruction or register name"),
        (".macro r3\n.endm\n", "instruction or register name"),
        (".macro m\n.endm\n.macro M\n.endm\n", "defined twice"),
        (".macro m a, a\n.endm\n", "two parameters called 'a'"),
        (".macro m a b\n.endm\n", "bad parameter"),
        (".macro m =3\n.endm\n", "bad parameter"),
        (".macro m\n.macro n\n.endm\n.endm\n", "cannot be nested"),
        (".endm\n", "without a matching .macro"),
        ("x: .macro m\n.endm\n", "first thing on its line"),
        (".macro m\n.endm junk\n", "takes no operands"),
    ];
    for (src, want) in cases {
        let e = error(src);
        assert!(e.contains(want), "{src:?}: expected {want:?} in {e:?}");
    }
    let e = error("nop\n.macro never_closed\nnop\n");
    assert!(e.starts_with("line 2:") && e.contains("has no .endm"), "{e}");
}

#[test]
fn use_errors_point_at_the_call_and_name_the_macro() {
    let e = error(".macro m a\nmov \\a, bogus\n.endm\nnop\nm r1\n");
    assert!(e.starts_with("line 5:"), "the line of the call: {e}");
    assert!(e.contains("expected a register") && e.contains("in macro 'm', body line 1"), "{e}");

    // an error found late (an undefined symbol) still says which macro it came from
    let e = error(".macro jumper t\njmp \\t\n.endm\nnop\nnop\njumper nowhere\n");
    assert!(e.starts_with("line 6:") && e.contains("undefined symbol 'nowhere'") && e.contains("in macro 'jumper'"), "{e}");

    let e = error(".macro m a, b\n.endm\nm 1, 2, 3\n");
    assert!(e.contains("takes at most 2 argument(s), got 3"), "{e}");
    let e = error(".macro m a, b=1\n.endm\nm\n");
    assert!(e.contains("needs a value for 'a'"), "{e}");
    let e = error("m 1\n");
    assert!(e.contains("unknown instruction 'm'"), "defined after use or never: {e}");
    let e = error("m 1\n.macro m a\n.endm\n");
    assert!(e.contains("unknown instruction 'm'"), "macros must be defined before use: {e}");
}

#[test]
fn recursion_is_an_error_not_a_hang() {
    let e = error(".macro again\nagain\n.endm\nagain\n");
    assert!(e.contains("deep") && e.contains("again"), "{e}");
    // mutual recursion, and a blow-up that is shallow but huge
    let e = error(".macro a\nb\n.endm\n.macro b\na\n.endm\na\n");
    assert!(e.contains("deep"), "{e}");
    let mut src = String::from(".macro m0\nnop\n.endm\n");
    for i in 1..=25 {
        src.push_str(&format!(".macro m{i}\nm{}\nm{}\n.endm\n", i - 1, i - 1));
    }
    let e = error(&format!("{src}m25\n"));
    assert!(e.contains("too many lines"), "{e}");
}

#[test]
fn errors_inside_included_macros_still_name_the_caller_and_macro() {
    let dir = std::env::temp_dir().join(format!("vcomp-macro-err-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("m.asm"), ".macro bad\nnonsense\n.endm\n").unwrap();
    std::fs::write(dir.join("main.asm"), ".include \"m.asm\"\nnop\nbad\n").unwrap();
    let e = assemble_file(dir.join("main.asm").to_str().unwrap()).err().expect("an error").to_string();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(e.starts_with("line 3:") && e.contains("unknown instruction 'nonsense'") && e.contains("macro 'bad'"), "{e}");
}

#[test]
fn the_example_macro_library_assembles_and_the_demo_runs() {
    let a = assemble_file(concat!(env!("CARGO_MANIFEST_DIR"), "/examples/macro_demo.asm")).unwrap();
    let buf = Buf::default();
    let mut cpu = Cpu::new(1 << 20, Box::new(Cursor::new(Vec::new())), Box::new(buf.clone()));
    cpu.load_image(&a.image).unwrap();
    assert_eq!(cpu.run(10_000_000), Ok(0));
    let out = String::from_utf8_lossy(&buf.0.borrow()).to_string();
    assert_eq!(
        out,
        "1 2 fizz 4 buzz fizz 7 8 fizz buzz 11 fizz 13 14 fizzbuzz\nsum of 1..10 = 55\n"
    );
}
