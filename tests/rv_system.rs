//! The bare-metal programs in tests/riscv (C, built by tests/riscv/build.sh and committed):
//! control registers, traps and delegation, interrupts and Sv39 translation. Each prints a
//! transcript. The transcript must equal the one checked in under tests/riscv/expected, and, when
//! QEMU is installed, what the same program prints on QEMU's `virt` machine, except for the lines
//! listed in `DIFFERENT`: places where this machine deliberately differs (it implements fewer
//! optional bits than QEMU does).
//!
//! `PEBBLE_BLESS=1 cargo test --test rv_system` rewrites the expected files from this machine's
//! output; check them against QEMU (the second test) before committing.

mod common;
use common::*;

const PROGRAMS: &[&str] = &["csr", "traps", "irq", "mmu", "c", "cexh"];

/// Transcript lines that start with one of these are not compared with QEMU.
const DIFFERENT: &[&str] = &[
    "marchid",           // QEMU's own architecture id
    "medeleg ones",      // QEMU can delegate more causes (hypervisor, software check)
    "mideleg ones",      // and has the hypervisor's interrupt bits
    "mie ones",          // and platform-level local interrupts
    "mip ones",
    "mcounteren ones",   // and 16 more performance counters
    "scounteren ones",
    // cexh: these four jump into QEMU's PCI window, where fetches read all ones (illegal
    // instruction) and here they are an access fault; the digest covers the whole transcript.
    "8482 ",
    "8c02 ",
    "9482 ",
    "9c02 ",
    "digest",
];

/// What the checked-in file holds. cexh prints 49152 lines: only its digest is kept.
fn golden(name: &str, transcript: &str) -> String {
    if name == "cexh" {
        transcript.lines().last().map(|l| format!("{l}\n")).unwrap_or_default()
    } else {
        transcript.to_string()
    }
}

fn dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/riscv")
}

fn mine(name: &str) -> String {
    let elf = std::fs::read(dir().join(format!("bin/{name}.elf"))).unwrap();
    let out = run_elf(&elf, 4_000_000_000).unwrap_or_else(|e| panic!("{name}: {e}"));
    String::from_utf8(out).unwrap()
}

fn filtered(s: &str) -> String {
    s.lines().filter(|l| !DIFFERENT.iter().any(|d| l.starts_with(d))).map(|l| format!("{l}\n")).collect()
}

#[test]
fn transcripts_are_as_expected() {
    for name in PROGRAMS {
        let got = golden(name, &mine(name));
        let path = dir().join(format!("expected/{name}.out"));
        if std::env::var("PEBBLE_BLESS").is_ok() {
            std::fs::write(&path, &got).unwrap();
            continue;
        }
        let want = std::fs::read_to_string(&path).unwrap_or_else(|_| panic!("{} is missing (PEBBLE_BLESS=1 makes it)", path.display()));
        if got != want {
            let at = got.lines().zip(want.lines()).position(|(a, b)| a != b).unwrap_or(0);
            panic!(
                "{name}: line {} differs\n  got:  {}\n  want: {}",
                at + 1,
                got.lines().nth(at).unwrap_or("(end)"),
                want.lines().nth(at).unwrap_or("(end)")
            );
        }
        assert!(got.lines().count() > 0 && (name == &"cexh" || got.lines().count() > 10), "{name}: the transcript is suspiciously short");
    }
}

#[test]
fn transcripts_match_qemu() {
    if !have_qemu() {
        eprintln!("qemu-system-riscv64 is not installed: skipping");
        return;
    }
    for name in PROGRAMS {
        let elf = std::fs::read(dir().join(format!("bin/{name}.qemu.elf"))).unwrap();
        let theirs = String::from_utf8(run_qemu(&elf, name).unwrap()).unwrap();
        let (a, b) = (filtered(&mine(name)), filtered(&theirs));
        if a != b {
            let at = a.lines().zip(b.lines()).position(|(x, y)| x != y).unwrap_or(0);
            panic!(
                "{name}: line {} differs from QEMU\n  pebble: {}\n  qemu:  {}",
                at + 1,
                a.lines().nth(at).unwrap_or("(end)"),
                b.lines().nth(at).unwrap_or("(end)")
            );
        }
    }
}
