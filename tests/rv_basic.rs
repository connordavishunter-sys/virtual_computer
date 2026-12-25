//! Directed tests of instruction semantics (the random differential test is rv_diff.rs), the
//! disassembler, and the `pebble run` / `pebble disasm` commands.

mod common;
use common::*;
use std::process::Command;
use pebble::cpu::Fault;
use pebble::disasm::disassemble;
use pebble::platform::*;

fn regs_after(code: &[u32]) -> [u64; 32] {
    let mut c = code.to_vec();
    c.push(jal(ZERO, 0));
    let r = run(&c, code.len() as u64 + 1);
    assert_eq!(r.result, Err(Fault::StepLimit));
    r.cpu.regs
}

#[test]
fn x0_is_always_zero_and_immediates_sign_extend() {
    let r = regs_after(&[addi(ZERO, ZERO, 5), addi(A0, ZERO, -1), addiw(A1, ZERO, -2048)]);
    assert_eq!(r[0], 0);
    assert_eq!(r[A0 as usize], u64::MAX);
    assert_eq!(r[A1 as usize], (-2048i64) as u64);
}

#[test]
fn li_builds_any_64_bit_constant() {
    for v in [0u64, 1, 0x7ff, 0x800, 0xfff, 0x1000, 0x7fff_ffff, 0x8000_0000, 0xffff_ffff, 0x1_0000_0000, 0x1234_5678_9abc_def0, u64::MAX, 1 << 63, (-2048i64) as u64, 0xdead_beef_0000_0800] {
        assert_eq!(regs_after(&li(A0, v))[A0 as usize], v, "{v:#x}");
    }
}

#[test]
fn division_follows_the_spec_at_its_edges() {
    let div = |f3: u32, f7: u32, a: u64, b: u64, w: bool| {
        let mut c = li(A1, a);
        c.extend(li(A2, b));
        c.push(r_type(if w { 0x3b } else { 0x33 }, A0, f3, A1, A2, f7));
        regs_after(&c)[A0 as usize]
    };
    let min = i64::MIN as u64;
    assert_eq!(div(4, 1, 7, 0, false), u64::MAX, "div by zero");
    assert_eq!(div(5, 1, 7, 0, false), u64::MAX, "divu by zero");
    assert_eq!(div(6, 1, 7, 0, false), 7, "rem by zero is the dividend");
    assert_eq!(div(4, 1, min, u64::MAX, false), min, "overflow");
    assert_eq!(div(6, 1, min, u64::MAX, false), 0, "overflow remainder");
    assert_eq!(div(4, 1, (-7i64) as u64, 2, false), (-3i64) as u64, "rounds toward zero");
    assert_eq!(div(6, 1, (-7i64) as u64, 2, false), (-1i64) as u64);
    assert_eq!(div(4, 1, 0x8000_0000, u64::MAX, true), 0xffff_ffff_8000_0000, "divw overflow, sign-extended");
    assert_eq!(div(0, 1, 0xffff_ffff, 0xffff_ffff, true), 1, "mulw");
}

#[test]
fn loads_and_stores_of_every_size_and_signedness() {
    let base = RAM_BASE + 0x2000;
    let mut c = li(T0, base);
    c.extend(li(T1, 0x8182_8384_8586_8788));
    c.push(sd(T0, T1, 0));
    for (i, (f3, off)) in [(0, 0), (4, 0), (1, 6), (5, 6), (2, 4), (6, 4), (3, 0)].iter().enumerate() {
        c.push(i_type(0x03, 10 + i as u32, *f3, T0, *off)); // lb lbu lh lhu lw lwu ld into a0..a6
    }
    let r = regs_after(&c);
    assert_eq!(r[10], 0xffff_ffff_ffff_ff88);
    assert_eq!(r[11], 0x88);
    assert_eq!(r[12], 0xffff_ffff_ffff_8182);
    assert_eq!(r[13], 0x8182);
    assert_eq!(r[14], 0xffff_ffff_8182_8384);
    assert_eq!(r[15], 0x8182_8384);
    assert_eq!(r[16], 0x8182_8384_8586_8788);
}

#[test]
fn a_trap_without_a_handler_ends_the_run_with_the_cause() {
    let r = run(&[0x0000_0000], 10);
    assert_eq!(r.result, Err(Fault::NoHandler { cause: 2, pc: RAM_BASE, tval: 0 }));
    let r = run(&[addi(T0, ZERO, 1), ld(A0, T0, 0)], 10);
    assert!(matches!(r.result, Err(Fault::NoHandler { cause: 5, tval: 1, .. })), "{:?}", r.result);
}

#[test]
fn the_disassembler_names_instructions() {
    let at = |w: u32| disassemble(w, RAM_BASE);
    assert_eq!(at(addi(A0, A1, -5)), "addi a0, a1, -5");
    assert_eq!(at(ld(A0, SP, 16)), "ld a0, 16(sp)");
    assert_eq!(at(sd(SP, RA, 8)), "sd ra, 8(sp)");
    assert_eq!(at(ECALL), "ecall");
    assert_eq!(at(MRET), "mret");
    assert_eq!(at(WFI), "wfi");
    assert!(at(0).contains("illegal") || at(0).contains("unknown") || at(0).starts_with('.'), "{}", at(0));
    assert!(at(jal(ZERO, 8)).contains("0x80000008"), "{}", at(jal(ZERO, 8)));
    assert!(at(csrrw(ZERO, 0x305, T0)).contains("mtvec"));
}

#[test]
fn compressed_instructions_run_and_are_shown_as_what_they_expand_to() {
    use pebble::rvc::expand;
    // c.li a0, 7 ; c.addi a0, 1 ; c.slli a0, 2 ; c.mv a1, a0 ; c.add a1, a0 ; c.nop ; jal x0, . (4 bytes)
    let halves: [u16; 6] = [0x451d, 0x0505, 0x050a, 0x85aa, 0x95aa, 0x0001];
    let mut image: Vec<u8> = halves.iter().flat_map(|h| h.to_le_bytes()).collect();
    image.extend(jal(ZERO, 0).to_le_bytes());
    let r = run_bytes(&image, 7);
    assert_eq!(r.cpu.regs[A0 as usize], 32);
    assert_eq!(r.cpu.regs[A1 as usize], 64);
    assert_eq!(r.cpu.pc, RAM_BASE + 12, "stopped on the jal after six 2-byte instructions");
    assert_eq!(expand(0x451d), Some(addi(A0, ZERO, 7)));
    assert_eq!(expand(0x8082), Some(jalr(ZERO, RA, 0)), "c.jr ra");
    assert_eq!(expand(0x9002), Some(EBREAK));
    // all-zero, c.fld, c.fsd, c.jr x0, c.lwsp x0
    for illegal in [0x0000u16, 0x2000, 0xa000, 0x8002, 0x4002] {
        assert!(expand(illegal).is_none(), "{illegal:#06x}");
    }
    let at = |w: u32| disassemble(w, RAM_BASE);
    assert_eq!(at(0x451d), "li a0, 7");
    assert_eq!(at(0x8082), "ret");
    assert!(at(0x0000).starts_with(".short"), "{}", at(0));
    // a compressed instruction that traps reports the 16 bits, not an expansion
    let r = run_bytes(&0x2000u16.to_le_bytes(), 3);
    assert_eq!(r.result, Err(Fault::NoHandler { cause: 2, pc: RAM_BASE, tval: 0x2000 }));
    // the length of what the disassembler is shown
    assert_eq!(pebble::disasm::inst_len(0x0001), 2);
    assert_eq!(pebble::disasm::inst_len(0x0013), 4);
}

#[test]
fn the_disasm_command_steps_by_instruction_length() {
    let mut image: Vec<u8> = 0x0001u16.to_le_bytes().to_vec(); // c.nop
    image.extend(addi(A0, ZERO, 1).to_le_bytes()); // at offset 2
    image.extend(0x8082u16.to_le_bytes()); // c.jr ra at offset 6
    let f = tmp("c.bin");
    std::fs::write(&f, image).unwrap();
    let o = pebble(&["disasm", f.to_str().unwrap()]);
    let text = String::from_utf8_lossy(&o.stdout).to_string();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 3, "{text}");
    assert!(lines[0].starts_with("80000000: 0001") && lines[1].starts_with("80000002: 00100513") && lines[2].starts_with("80000006: 8082"), "{text}");
    let _ = std::fs::remove_file(&f);
}

fn pebble(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_pebble")).args(args).output().unwrap()
}

fn tmp(name: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("pebble-basic-{}-{name}", std::process::id()))
}

#[test]
fn the_run_command_runs_flat_binaries_and_elf_files() {
    let mut code = li(T0, DEV_BASE + CON_OUT);
    code.push(addi(T1, ZERO, b'o' as i32));
    code.push(sb(T0, T1, 0));
    code.push(addi(T1, ZERO, b'k' as i32));
    code.push(sb(T0, T1, 0));
    code.extend(li(T0, DEV_BASE + SYS_EXIT));
    code.push(addi(T1, ZERO, 3));
    code.push(sd(T0, T1, 0));
    code.push(jal(ZERO, 0));
    let flat = tmp("flat.bin");
    let elffile = tmp("prog.elf");
    std::fs::write(&flat, bytes(&code)).unwrap();
    std::fs::write(&elffile, elf(RAM_BASE, &bytes(&code))).unwrap();
    for f in [&flat, &elffile] {
        let o = pebble(&["run", f.to_str().unwrap()]);
        assert_eq!(String::from_utf8_lossy(&o.stdout), "ok");
        assert_eq!(o.status.code(), Some(3), "{}", String::from_utf8_lossy(&o.stderr));
    }
    let o = pebble(&["run", flat.to_str().unwrap(), "--max-steps", "5"]);
    assert!(!o.status.success() && String::from_utf8_lossy(&o.stderr).contains("step limit"));
    let o = pebble(&["run", flat.to_str().unwrap(), "--trace"]);
    assert!(String::from_utf8_lossy(&o.stderr).contains("sb t1") || String::from_utf8_lossy(&o.stderr).contains("sb"), "trace shows instructions");
    let o = pebble(&["disasm", flat.to_str().unwrap()]);
    assert!(String::from_utf8_lossy(&o.stdout).contains("80000000"), "{}", String::from_utf8_lossy(&o.stdout));
    let o = pebble(&["run", "/no/such/file"]);
    assert!(!o.status.success());
    let _ = std::fs::remove_file(&flat);
    let _ = std::fs::remove_file(&elffile);
}

#[test]
fn the_volume_option_wants_a_number_from_0_to_100() {
    let dir = tmp("volume");
    std::fs::create_dir_all(&dir).unwrap();
    let prog = dir.join("p.bin");
    let mut code = li(T0, DEV_BASE + pebble::platform::SYS_EXIT);
    code.extend([sd(T0, ZERO, 0), jal(ZERO, 0)]);
    std::fs::write(&prog, bytes(&code)).unwrap();
    for bad in ["101", "-5", "loud"] {
        let o = pebble(&["run", prog.to_str().unwrap(), "--volume", bad]);
        assert!(!o.status.success(), "{bad}");
        assert!(String::from_utf8_lossy(&o.stderr).contains("--volume"), "{bad}: {}", String::from_utf8_lossy(&o.stderr));
    }
    let o = pebble(&["run", prog.to_str().unwrap(), "--volume", "50%"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let o = pebble(&["run", prog.to_str().unwrap(), "--volume"]);
    assert!(!o.status.success());
}
