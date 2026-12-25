//! Helpers for the RISC-V tests: an instruction encoder, a tiny ELF writer, a shared output
//! buffer and runners for this machine and for QEMU.
#![allow(dead_code)]

use std::cell::RefCell;
use std::io::{Cursor, Write};
use std::rc::Rc;
use vcomp::cpu::{Cpu, Fault};
use vcomp::platform::*;

// ---- registers ----
pub const ZERO: u32 = 0;
pub const RA: u32 = 1;
pub const SP: u32 = 2;
pub const T0: u32 = 5;
pub const T1: u32 = 6;
pub const T2: u32 = 7;
pub const A0: u32 = 10;
pub const A1: u32 = 11;
pub const A2: u32 = 12;
pub const A3: u32 = 13;

// ---- encoders ----
pub fn r_type(op: u32, rd: u32, f3: u32, rs1: u32, rs2: u32, f7: u32) -> u32 {
    op | rd << 7 | f3 << 12 | rs1 << 15 | rs2 << 20 | f7 << 25
}
pub fn i_type(op: u32, rd: u32, f3: u32, rs1: u32, imm: i32) -> u32 {
    op | rd << 7 | f3 << 12 | rs1 << 15 | ((imm as u32) & 0xFFF) << 20
}
pub fn s_type(op: u32, f3: u32, rs1: u32, rs2: u32, imm: i32) -> u32 {
    let i = imm as u32;
    op | (i & 31) << 7 | f3 << 12 | rs1 << 15 | rs2 << 20 | ((i >> 5) & 0x7F) << 25
}
pub fn b_type(f3: u32, rs1: u32, rs2: u32, imm: i32) -> u32 {
    let i = imm as u32;
    0x63 | ((i >> 11) & 1) << 7 | ((i >> 1) & 0xF) << 8 | f3 << 12 | rs1 << 15 | rs2 << 20 | ((i >> 5) & 0x3F) << 25 | ((i >> 12) & 1) << 31
}
pub fn u_type(op: u32, rd: u32, imm20: u32) -> u32 {
    op | rd << 7 | (imm20 & 0xFFFFF) << 12
}
pub fn j_type(rd: u32, imm: i32) -> u32 {
    let i = imm as u32;
    0x6F | rd << 7 | ((i >> 12) & 0xFF) << 12 | ((i >> 11) & 1) << 20 | ((i >> 1) & 0x3FF) << 21 | ((i >> 20) & 1) << 31
}

pub fn lui(rd: u32, imm20: u32) -> u32 {
    u_type(0x37, rd, imm20)
}
pub fn auipc(rd: u32, imm20: u32) -> u32 {
    u_type(0x17, rd, imm20)
}
pub fn addi(rd: u32, rs1: u32, imm: i32) -> u32 {
    i_type(0x13, rd, 0, rs1, imm)
}
pub fn addiw(rd: u32, rs1: u32, imm: i32) -> u32 {
    i_type(0x1B, rd, 0, rs1, imm)
}
pub fn slli(rd: u32, rs1: u32, sh: u32) -> u32 {
    i_type(0x13, rd, 1, rs1, sh as i32)
}
pub fn srli(rd: u32, rs1: u32, sh: u32) -> u32 {
    i_type(0x13, rd, 5, rs1, sh as i32)
}
pub fn add(rd: u32, rs1: u32, rs2: u32) -> u32 {
    r_type(0x33, rd, 0, rs1, rs2, 0)
}
pub fn sub(rd: u32, rs1: u32, rs2: u32) -> u32 {
    r_type(0x33, rd, 0, rs1, rs2, 0x20)
}
pub fn or(rd: u32, rs1: u32, rs2: u32) -> u32 {
    r_type(0x33, rd, 6, rs1, rs2, 0)
}
pub fn lb(rd: u32, rs1: u32, imm: i32) -> u32 {
    i_type(0x03, rd, 0, rs1, imm)
}
pub fn lw(rd: u32, rs1: u32, imm: i32) -> u32 {
    i_type(0x03, rd, 2, rs1, imm)
}
pub fn ld(rd: u32, rs1: u32, imm: i32) -> u32 {
    i_type(0x03, rd, 3, rs1, imm)
}
pub fn sb(rs1: u32, rs2: u32, imm: i32) -> u32 {
    s_type(0x23, 0, rs1, rs2, imm)
}
pub fn sw(rs1: u32, rs2: u32, imm: i32) -> u32 {
    s_type(0x23, 2, rs1, rs2, imm)
}
pub fn sd(rs1: u32, rs2: u32, imm: i32) -> u32 {
    s_type(0x23, 3, rs1, rs2, imm)
}
pub fn beq(rs1: u32, rs2: u32, imm: i32) -> u32 {
    b_type(0, rs1, rs2, imm)
}
pub fn bne(rs1: u32, rs2: u32, imm: i32) -> u32 {
    b_type(1, rs1, rs2, imm)
}
pub fn jal(rd: u32, imm: i32) -> u32 {
    j_type(rd, imm)
}
pub fn jalr(rd: u32, rs1: u32, imm: i32) -> u32 {
    i_type(0x67, rd, 0, rs1, imm)
}
pub fn csrrw(rd: u32, csr: u32, rs1: u32) -> u32 {
    i_type(0x73, rd, 1, rs1, csr as i32)
}
pub fn csrrs(rd: u32, csr: u32, rs1: u32) -> u32 {
    i_type(0x73, rd, 2, rs1, csr as i32)
}
pub fn csrrc(rd: u32, csr: u32, rs1: u32) -> u32 {
    i_type(0x73, rd, 3, rs1, csr as i32)
}
pub fn csrrwi(rd: u32, csr: u32, imm: u32) -> u32 {
    i_type(0x73, rd, 5, imm, csr as i32)
}
pub fn csrrsi(rd: u32, csr: u32, imm: u32) -> u32 {
    i_type(0x73, rd, 6, imm, csr as i32)
}
pub fn csrrci(rd: u32, csr: u32, imm: u32) -> u32 {
    i_type(0x73, rd, 7, imm, csr as i32)
}
pub const ECALL: u32 = 0x0000_0073;
pub const EBREAK: u32 = 0x0010_0073;
pub const MRET: u32 = 0x3020_0073;
pub const SRET: u32 = 0x1020_0073;
pub const WFI: u32 = 0x1050_0073;
pub const SFENCE_VMA: u32 = 0x1200_0073;
pub const NOP: u32 = 0x0000_0013;

/// Instructions that load the 64-bit constant `v` into `rd`.
pub fn li(rd: u32, v: u64) -> Vec<u32> {
    let sv = v as i64;
    if (-2048..2048).contains(&sv) {
        return vec![addi(rd, ZERO, sv as i32)];
    }
    if i32::try_from(sv).is_ok() {
        let lo = ((sv << 52) >> 52) as i32;
        let hi = ((sv - lo as i64) >> 12) as u32 & 0xFFFFF;
        let mut v = vec![lui(rd, hi)];
        if lo != 0 {
            v.push(addiw(rd, rd, lo));
        }
        return v;
    }
    // upper part, then shift in the lower 12 bits at a time
    let lo = ((sv << 52) >> 52) as i32;
    let rest = sv.wrapping_sub(lo as i64) >> 12;
    let mut v = li(rd, rest as u64);
    v.push(slli(rd, rd, 12));
    if lo != 0 {
        v.push(addi(rd, rd, lo));
    }
    v
}

pub fn bytes(code: &[u32]) -> Vec<u8> {
    code.iter().flat_map(|w| w.to_le_bytes()).collect()
}

/// A minimal ELF64 RISC-V executable with one loadable segment at `base`, entered at `base`.
pub fn elf(base: u64, image: &[u8]) -> Vec<u8> {
    let mut e = Vec::new();
    e.extend_from_slice(b"\x7fELF\x02\x01\x01\x00");
    e.extend_from_slice(&[0; 8]);
    e.extend_from_slice(&2u16.to_le_bytes()); // ET_EXEC
    e.extend_from_slice(&243u16.to_le_bytes()); // EM_RISCV
    e.extend_from_slice(&1u32.to_le_bytes());
    e.extend_from_slice(&base.to_le_bytes()); // entry
    e.extend_from_slice(&64u64.to_le_bytes()); // phoff
    e.extend_from_slice(&0u64.to_le_bytes()); // shoff
    e.extend_from_slice(&0u32.to_le_bytes()); // flags
    e.extend_from_slice(&64u16.to_le_bytes()); // ehsize
    e.extend_from_slice(&56u16.to_le_bytes()); // phentsize
    e.extend_from_slice(&1u16.to_le_bytes()); // phnum
    e.extend_from_slice(&64u16.to_le_bytes()); // shentsize
    e.extend_from_slice(&0u16.to_le_bytes()); // shnum
    e.extend_from_slice(&0u16.to_le_bytes()); // shstrndx
    // program header
    e.extend_from_slice(&1u32.to_le_bytes()); // PT_LOAD
    e.extend_from_slice(&7u32.to_le_bytes()); // RWX
    e.extend_from_slice(&120u64.to_le_bytes()); // offset
    e.extend_from_slice(&base.to_le_bytes()); // vaddr
    e.extend_from_slice(&base.to_le_bytes()); // paddr
    e.extend_from_slice(&(image.len() as u64).to_le_bytes());
    e.extend_from_slice(&(image.len() as u64).to_le_bytes());
    e.extend_from_slice(&0x1000u64.to_le_bytes());
    assert_eq!(e.len(), 120);
    e.extend_from_slice(image);
    e
}

// ---- running ----

/// A write target that tests can read back.
#[derive(Clone, Default)]
pub struct Buf(pub Rc<RefCell<Vec<u8>>>);

impl Write for Buf {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.borrow_mut().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Buf {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.borrow()).into_owned()
    }
    pub fn bytes(&self) -> Vec<u8> {
        self.0.borrow().clone()
    }
}

pub struct Run {
    pub cpu: Cpu,
    pub out: Buf,
    pub result: Result<i32, Fault>,
}

impl Run {
    pub fn text(&self) -> String {
        self.out.text()
    }
}

/// A machine with `ram` bytes of RAM, `input` on the keyboard and the flat `image` at `RAM_BASE`.
pub fn machine(ram: usize, input: &[u8], image: &[u8]) -> (Cpu, Buf) {
    let out = Buf::default();
    let mut cpu = Cpu::new(ram, Box::new(Cursor::new(input.to_vec())), Box::new(out.clone()));
    cpu.load_image(image).unwrap();
    (cpu, out)
}

/// Run `code` (at `RAM_BASE`, in machine mode) until it stops or `max_steps` pass.
pub fn run(code: &[u32], max_steps: u64) -> Run {
    run_bytes(&bytes(code), max_steps)
}

pub fn run_bytes(image: &[u8], max_steps: u64) -> Run {
    let (mut cpu, out) = machine(1 << 20, b"", image);
    let result = cpu.run(max_steps);
    Run { cpu, out, result }
}

/// Code that stops the machine with exit code `code_reg`'s value... in the simplest form:
/// stores `a0` to SYS_EXIT. Needs t6 as scratch.
pub fn exit_with_a0() -> Vec<u32> {
    let mut v = li(31, DEV_BASE + SYS_EXIT);
    v.push(sd(31, A0, 0));
    v.push(jal(ZERO, 0)); // spin if it somehow did not stop
    v
}

/// The CPU QEMU is asked to be: RV64IMA with S and U modes, and none of the extensions this
/// machine does not have, so that what is visible to a program is the same.
pub const QEMU_CPU: &str = "rv64,c=false,f=false,d=false,h=false,zfa=false,zfh=false,zfhmin=false,zca=false,zcb=false,zcd=false,zcf=false,zcmp=false,zcmt=false,v=false,sstc=false,smaia=false,ssaia=false,svpbmt=false,svnapot=false,sscofpmf=false,smstateen=false,sv48=false,sv57=false,svadu=false,svade=false,zicboz=false,zicbom=false,zicbop=false,zawrs=false,zimop=false,zcmop=false,ziccrse=false,zicfilp=false,zicfiss=false,zicond=false,zihintntl=false,zihintpause=false,zba=false,zbb=false,zbc=false,zbs=false,zbkb=false,zkr=false,smepmp=false,ssnpm=false,smnpm=false,zalasr=false,zama16b=false,zabha=false,zacas=false,zfbfmin=false,zvfbfmin=false";

/// Is QEMU's RISC-V system emulator installed?
pub fn have_qemu() -> bool {
    std::process::Command::new("qemu-system-riscv64")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Run an ELF on QEMU's `virt` machine (no firmware) and return what it wrote to the serial port.
/// The program stops the machine by writing 0x5555 to the test device at 0x100000.
pub fn run_qemu(elf: &[u8], tag: &str) -> Result<Vec<u8>, String> {
    let dir = std::env::temp_dir();
    let id = format!("{}-{tag}", std::process::id());
    let (elf_path, out_path) = (dir.join(format!("vcomp-q-{id}.elf")), dir.join(format!("vcomp-q-{id}.out")));
    std::fs::write(&elf_path, elf).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_file(&out_path);
    let mut child = std::process::Command::new("qemu-system-riscv64")
        .args(["-machine", "virt", "-cpu", QEMU_CPU, "-smp", "1", "-m", "64M", "-bios", "none", "-display", "none", "-monitor", "none", "-serial"])
        .arg(format!("file:{}", out_path.display()))
        .arg("-kernel")
        .arg(&elf_path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let start = std::time::Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait().map_err(|e| e.to_string())? {
            break s;
        }
        if start.elapsed().as_secs() > 20 {
            let _ = child.kill();
            let _ = child.wait();
            return Err("qemu timed out".to_string());
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    };
    let mut err = String::new();
    if let Some(mut e) = child.stderr.take() {
        std::io::Read::read_to_string(&mut e, &mut err).ok();
    }
    let out = std::fs::read(&out_path).unwrap_or_default();
    let _ = std::fs::remove_file(&elf_path);
    let _ = std::fs::remove_file(&out_path);
    if !status.success() && out.is_empty() {
        return Err(format!("qemu failed: {status}: {err}"));
    }
    Ok(out)
}

/// Run an ELF on this machine and return what it wrote to the console. The console it uses is
/// whatever the program writes to; for programs shared with QEMU see `Target`.
pub fn run_elf(elf: &[u8], max_steps: u64) -> Result<Vec<u8>, String> {
    let out = Buf::default();
    let mut cpu = Cpu::new(64 << 20, Box::new(Cursor::new(Vec::new())), Box::new(out.clone()));
    cpu.load_elf(elf)?;
    match cpu.run(max_steps) {
        Ok(_) => Ok(out.bytes()),
        Err(f) => Err(format!("{f} (pc {:#x})", cpu.pc)),
    }
}

/// Where a program writes its output and how it stops, which differs between the two machines.
#[derive(Clone, Copy)]
pub enum Target {
    Vcomp,
    Qemu,
}

impl Target {
    /// Code that prints the low byte of `byte_reg`. Clobbers t6 (x31).
    pub fn putc(self, byte_reg: u32) -> Vec<u32> {
        let (base, off) = match self {
            Target::Vcomp => (DEV_BASE + CON_OUT, 0),
            Target::Qemu => (0x1000_0000, 0),
        };
        let mut v = li(31, base);
        v.push(sb(31, byte_reg, off));
        v
    }
    /// Code that stops the machine (exit code 0). Clobbers t5, t6.
    pub fn exit(self) -> Vec<u32> {
        let mut v = match self {
            Target::Vcomp => {
                let mut v = li(31, DEV_BASE + SYS_EXIT);
                v.push(sd(31, ZERO, 0));
                v
            }
            Target::Qemu => {
                let mut v = li(31, 0x10_0000);
                v.extend(li(30, 0x5555));
                v.push(sw(31, 30, 0));
                v
            }
        };
        v.push(jal(ZERO, 0));
        v
    }
}
