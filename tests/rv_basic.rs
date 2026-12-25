//! Directed tests of instruction semantics (the random differential test is rv_diff.rs), the
//! disassembler, and the `vcomp run` / `vcomp disasm` commands.

mod common;
use common::*;
use std::process::Command;
use vcomp::cpu::Fault;
use vcomp::disasm::disassemble;
use vcomp::platform::*;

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

fn vcomp(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_vcomp")).args(args).output().unwrap()
}

fn tmp(name: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("vcomp-basic-{}-{name}", std::process::id()))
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
        let o = vcomp(&["run", f.to_str().unwrap()]);
        assert_eq!(String::from_utf8_lossy(&o.stdout), "ok");
        assert_eq!(o.status.code(), Some(3), "{}", String::from_utf8_lossy(&o.stderr));
    }
    let o = vcomp(&["run", flat.to_str().unwrap(), "--max-steps", "5"]);
    assert!(!o.status.success() && String::from_utf8_lossy(&o.stderr).contains("step limit"));
    let o = vcomp(&["run", flat.to_str().unwrap(), "--trace"]);
    assert!(String::from_utf8_lossy(&o.stderr).contains("sb t1") || String::from_utf8_lossy(&o.stderr).contains("sb"), "trace shows instructions");
    let o = vcomp(&["disasm", flat.to_str().unwrap()]);
    assert!(String::from_utf8_lossy(&o.stdout).contains("80000000"), "{}", String::from_utf8_lossy(&o.stdout));
    let o = vcomp(&["run", "/no/such/file"]);
    assert!(!o.status.success());
    let _ = std::fs::remove_file(&flat);
    let _ = std::fs::remove_file(&elffile);
}
