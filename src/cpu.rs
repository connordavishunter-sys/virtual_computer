//! The CPU: a 64-bit RISC-V hart (RV64IMAC, Zicsr, Zifencei) with machine, supervisor and user
//! modes and Sv39 paging, wired to the [`Bus`].
//!
//! It resets in machine mode at [`RAM_BASE`] with `a0` = hart id (0), `a1` = 0 and `sp` at the
//! top of RAM (convenient for bare-metal programs; firmware does not rely on it).
//!
//! What is deliberately simple:
//! * Misaligned loads and stores just work (atomics fault, as the spec says).
//! * PMP registers exist and read back what was written, but nothing is enforced.
//! * The page-table walker sets accessed and dirty bits itself, and the TLB is flushed whenever
//!   `satp` is written or `sfence.vma` runs (address-space ids are not used to keep entries).
//! * There is no floating point. Compressed instructions are expanded to 32-bit ones by
//!   [`crate::rvc`] after the fetch; an instruction may start on any 2-byte boundary, so the
//!   instruction-address-misaligned exception cannot happen.

use crate::bus::{Bus, Timebase};
use crate::disk::Storage;
use crate::platform::*;
use std::fmt;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

// ---- privilege modes ----
pub const PRV_U: u8 = 0;
pub const PRV_S: u8 = 1;
pub const PRV_M: u8 = 3;

// ---- exception causes ----
pub const EXC_INST_MISALIGNED: u64 = 0;
pub const EXC_INST_ACCESS: u64 = 1;
pub const EXC_ILLEGAL: u64 = 2;
pub const EXC_BREAKPOINT: u64 = 3;
pub const EXC_LOAD_MISALIGNED: u64 = 4;
pub const EXC_LOAD_ACCESS: u64 = 5;
pub const EXC_STORE_MISALIGNED: u64 = 6;
pub const EXC_STORE_ACCESS: u64 = 7;
pub const EXC_ECALL_U: u64 = 8;
pub const EXC_ECALL_S: u64 = 9;
pub const EXC_ECALL_M: u64 = 11;
pub const EXC_INST_PAGE: u64 = 12;
pub const EXC_LOAD_PAGE: u64 = 13;
pub const EXC_STORE_PAGE: u64 = 15;

/// Set in a cause that is an interrupt.
pub const CAUSE_INTERRUPT: u64 = 1 << 63;

// ---- interrupt bits in mip / mie ----
pub const MIP_SSIP: u64 = 1 << 1;
pub const MIP_MSIP: u64 = 1 << 3;
pub const MIP_STIP: u64 = 1 << 5;
pub const MIP_MTIP: u64 = 1 << 7;
pub const MIP_SEIP: u64 = 1 << 9;
pub const MIP_MEIP: u64 = 1 << 11;
const MIP_S_BITS: u64 = MIP_SSIP | MIP_STIP | MIP_SEIP;
const MIE_MASK: u64 = MIP_S_BITS | MIP_MSIP | MIP_MTIP | MIP_MEIP;

// ---- mstatus ----
pub const MSTATUS_SIE: u64 = 1 << 1;
pub const MSTATUS_MIE: u64 = 1 << 3;
pub const MSTATUS_SPIE: u64 = 1 << 5;
pub const MSTATUS_MPIE: u64 = 1 << 7;
pub const MSTATUS_SPP: u64 = 1 << 8;
pub const MSTATUS_MPP: u64 = 3 << 11;
pub const MSTATUS_MPRV: u64 = 1 << 17;
pub const MSTATUS_SUM: u64 = 1 << 18;
pub const MSTATUS_MXR: u64 = 1 << 19;
pub const MSTATUS_TVM: u64 = 1 << 20;
pub const MSTATUS_TW: u64 = 1 << 21;
pub const MSTATUS_TSR: u64 = 1 << 22;
/// UXL and SXL read as 2 (64-bit): they are fixed.
const MSTATUS_XL: u64 = (2 << 32) | (2 << 34);
const MSTATUS_WRITABLE: u64 = MSTATUS_SIE
    | MSTATUS_MIE
    | MSTATUS_SPIE
    | MSTATUS_MPIE
    | MSTATUS_SPP
    | MSTATUS_MPP
    | MSTATUS_MPRV
    | MSTATUS_SUM
    | MSTATUS_MXR
    | MSTATUS_TVM
    | MSTATUS_TW
    | MSTATUS_TSR;
const SSTATUS_WRITABLE: u64 = MSTATUS_SIE | MSTATUS_SPIE | MSTATUS_SPP | MSTATUS_SUM | MSTATUS_MXR;
const SSTATUS_VISIBLE: u64 = SSTATUS_WRITABLE | (2 << 32);

/// medeleg bits that can be set: everything but ecall from M-mode and the reserved causes.
const MEDELEG_MASK: u64 = 0xB3FF;

// ---- page table entries ----
const PTE_V: u64 = 1;
const PTE_R: u64 = 2;
const PTE_W: u64 = 4;
const PTE_X: u64 = 8;
const PTE_U: u64 = 16;
const PTE_A: u64 = 64;
const PTE_D: u64 = 128;

const MISA: u64 = (2 << 62) | 1 | (1 << 2) | (1 << 8) | (1 << 12) | (1 << 18) | (1 << 20);

/// The hardware is polled (host clock, devices) once per this many steps. Power of two.
const POLL_INTERVAL: u64 = 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fault {
    /// A trap was taken to a handler at address 0, which means none was installed.
    NoHandler { cause: u64, pc: u64, tval: u64 },
    /// `wfi` would sleep forever: nothing that is enabled can wake the hart.
    WfiDeadlock,
    StepLimit,
    Io(String),
}

/// A name for a trap cause, e.g. `store page fault` or `machine timer interrupt`.
pub fn cause_name(cause: u64) -> String {
    let code = cause & !CAUSE_INTERRUPT;
    if cause & CAUSE_INTERRUPT != 0 {
        return match code {
            1 => "supervisor software interrupt",
            3 => "machine software interrupt",
            5 => "supervisor timer interrupt",
            7 => "machine timer interrupt",
            9 => "supervisor external interrupt",
            11 => "machine external interrupt",
            _ => return format!("interrupt {code}"),
        }
        .to_string();
    }
    match code {
        0 => "instruction address misaligned",
        1 => "instruction access fault",
        2 => "illegal instruction",
        3 => "breakpoint",
        4 => "load address misaligned",
        5 => "load access fault",
        6 => "store address misaligned",
        7 => "store access fault",
        8 => "ecall from U-mode",
        9 => "ecall from S-mode",
        11 => "ecall from M-mode",
        12 => "instruction page fault",
        13 => "load page fault",
        15 => "store page fault",
        _ => return format!("exception {code}"),
    }
    .to_string()
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Fault::NoHandler { cause, pc, tval } => write!(
                f,
                "{} at pc {pc:#x} (tval {tval:#x}), but no trap handler is installed (the vector register is zero)",
                cause_name(*cause)
            ),
            Fault::WfiDeadlock => write!(f, "wfi would sleep forever (no enabled interrupt can arrive)"),
            Fault::StepLimit => write!(f, "step limit reached"),
            Fault::Io(e) => write!(f, "i/o error: {e}"),
        }
    }
}

impl std::error::Error for Fault {}

/// What one call to [`Cpu::step`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Executed the instruction `inst` located at `pc`.
    Executed { pc: u64, inst: u32 },
    /// Took a trap instead: an exception raised by the instruction at `pc`, or an interrupt that
    /// arrived before it. `cause` has [`CAUSE_INTERRUPT`] set for interrupts.
    Trapped { pc: u64, cause: u64, tval: u64 },
    /// The program stopped (a write to `SYS_EXIT`) with this exit code.
    Halted(i32),
}

/// An exception: its cause and the value for `xtval`.
#[derive(Clone, Copy, Debug)]
struct Exc {
    cause: u64,
    tval: u64,
}

fn exc(cause: u64, tval: u64) -> Exc {
    Exc { cause, tval }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Access {
    Fetch,
    Load,
    Store,
}

impl Access {
    fn page_fault(self) -> u64 {
        match self {
            Access::Fetch => EXC_INST_PAGE,
            Access::Load => EXC_LOAD_PAGE,
            Access::Store => EXC_STORE_PAGE,
        }
    }
    fn access_fault(self) -> u64 {
        match self {
            Access::Fetch => EXC_INST_ACCESS,
            Access::Load => EXC_LOAD_ACCESS,
            Access::Store => EXC_STORE_ACCESS,
        }
    }
}

#[derive(Clone, Copy)]
struct TlbEntry {
    vpn: u64,
    /// Physical page number.
    ppn: u64,
    /// The leaf entry's flag bits.
    flags: u64,
}

const TLB_SIZE: usize = 256;
const TLB_EMPTY: TlbEntry = TlbEntry { vpn: u64::MAX, ppn: 0, flags: 0 };

pub struct Cpu {
    pub regs: [u64; 32],
    pub pc: u64,
    pub prv: u8,
    pub bus: Bus,
    /// Calls to [`Cpu::step`] made so far (instructions plus traps taken).
    pub steps: u64,
    instret: u64,
    cycle_off: u64,
    instret_off: u64,
    mstatus: u64,
    medeleg: u64,
    mideleg: u64,
    mie: u64,
    mtvec: u64,
    mscratch: u64,
    mepc: u64,
    mcause: u64,
    mtval: u64,
    mcounteren: u64,
    mcountinhibit: u64,
    /// The writable (software) bits of `mip`: SSIP, STIP and SEIP.
    mip_sw: u64,
    /// The bits the hardware drives, as of the last poll.
    hw_mip: u64,
    stvec: u64,
    sscratch: u64,
    sepc: u64,
    scause: u64,
    stval: u64,
    scounteren: u64,
    satp: u64,
    pmpcfg: [u64; 2],
    pmpaddr: [u64; 16],
    /// Address reserved by the last `lr`.
    reservation: Option<u64>,
    tlb: Box<[TlbEntry; TLB_SIZE]>,
}

fn illegal(inst: u32) -> Exc {
    exc(EXC_ILLEGAL, inst as u64)
}

impl Cpu {
    /// A CPU with `ram_size` bytes of RAM.
    pub fn new(ram_size: usize, inp: Box<dyn Read + Send>, out: Box<dyn Write>) -> Cpu {
        let mut cpu = Cpu {
            regs: [0; 32],
            pc: RAM_BASE,
            prv: PRV_M,
            bus: Bus::new(ram_size, inp, out),
            steps: 0,
            instret: 0,
            cycle_off: 0,
            instret_off: 0,
            mstatus: 0,
            medeleg: 0,
            mideleg: 0,
            mie: 0,
            mtvec: 0,
            mscratch: 0,
            mepc: 0,
            mcause: 0,
            mtval: 0,
            mcounteren: 0,
            mcountinhibit: 0,
            mip_sw: 0,
            hw_mip: 0,
            stvec: 0,
            sscratch: 0,
            sepc: 0,
            scause: 0,
            stval: 0,
            scounteren: 0,
            satp: 0,
            pmpcfg: [0; 2],
            pmpaddr: [0; 16],
            reservation: None,
            tlb: Box::new([TLB_EMPTY; TLB_SIZE]),
        };
        cpu.regs[2] = RAM_BASE + ram_size as u64;
        cpu
    }

    /// A CPU wired to the process's stdin/stdout.
    pub fn with_stdio(ram_size: usize) -> Cpu {
        Cpu::new(ram_size, Box::new(std::io::stdin()), Box::new(std::io::stdout()))
    }

    /// Attach a disk. Without one, disk commands report `DISK_E_NODISK`. The disk is outside the
    /// machine: it is not part of a snapshot, and it survives `load_state`.
    pub fn attach_disk(&mut self, disk: Box<dyn Storage>) {
        self.bus.attach_disk(disk);
    }

    /// Detach and return the disk, if there is one.
    pub fn detach_disk(&mut self) -> Option<Box<dyn Storage>> {
        self.bus.detach_disk()
    }

    /// Send the sound device's output to `sink` (a WAV file, a player, a buffer).
    pub fn attach_audio(&mut self, sink: Box<dyn crate::audio::AudioSink>) {
        self.bus.audio.add_sink(sink);
    }

    /// Choose what times the sound device (default: the host's clock).
    pub fn set_audio_clock(&mut self, clock: crate::audio::Clock) {
        self.bus.set_audio_clock(clock);
    }

    /// Let the sound device catch up with its clock.
    pub fn audio_tick(&mut self) {
        self.bus.audio.sync(self.steps);
    }

    /// Play out everything queued, close the sinks, and return any problems they reported.
    pub fn audio_finish(&mut self) -> Vec<String> {
        self.bus.audio.finish()
    }

    /// The sound device, for a host that wants to look at it.
    pub fn audio(&self) -> &crate::audio::Audio {
        &self.bus.audio
    }

    /// Choose what drives `mtime`: the host's clock (default) or the instruction count. `mtime`
    /// restarts from zero.
    pub fn set_timebase(&mut self, tb: Timebase) {
        self.bus.set_timebase(tb);
    }

    /// A flag another thread can set to make a sleeping `wfi` return (spuriously, as far as the
    /// guest can tell). The CPU never clears it; whoever sets it clears it.
    pub fn wake_handle(&self) -> Arc<AtomicBool> {
        self.bus.wake.clone()
    }

    /// Use `flag` as the wake flag (see [`Cpu::wake_handle`]), so one flag can outlive a CPU.
    pub fn set_wake_handle(&mut self, flag: Arc<AtomicBool>) {
        self.bus.wake = flag;
    }

    /// The framebuffer, if the guest has enabled it with a valid size and address.
    pub fn framebuffer(&self) -> Option<Framebuffer<'_>> {
        let f = self.bus.fb;
        if f.ctrl & FB_ENABLE == 0 || !(1..=FB_MAX_DIM).contains(&f.width) || !(1..=FB_MAX_DIM).contains(&f.height) {
            return None;
        }
        let r = self.bus.ram_range(f.base, f.width * f.height * 4)?;
        Some(Framebuffer { width: f.width as usize, height: f.height as usize, pixels: &self.bus.ram[r] })
    }

    /// RAM, from [`RAM_BASE`].
    pub fn mem(&self) -> &[u8] {
        &self.bus.ram
    }

    pub fn ram_size(&self) -> u64 {
        self.bus.ram.len() as u64
    }

    /// Copy `bytes` to physical address `addr`, which must be inside RAM.
    pub fn load_at(&mut self, addr: u64, bytes: &[u8]) -> Result<(), String> {
        let r = self
            .bus
            .ram_range(addr, bytes.len() as u64)
            .ok_or_else(|| format!("{} bytes at {addr:#x} do not fit in RAM ({RAM_BASE:#x}..{:#x})", bytes.len(), RAM_BASE + self.ram_size()))?;
        self.bus.ram[r].copy_from_slice(bytes);
        Ok(())
    }

    /// Copy a flat program image to [`RAM_BASE`] and point `pc` at it.
    pub fn load_image(&mut self, image: &[u8]) -> Result<(), String> {
        self.load_at(RAM_BASE, image)?;
        self.pc = RAM_BASE;
        Ok(())
    }

    /// Load an ELF64 RISC-V executable: its segments go to their physical addresses and `pc`
    /// starts at its entry point. Returns the symbol table (name, address) it carried.
    pub fn load_elf(&mut self, bytes: &[u8]) -> Result<Vec<(String, u64)>, String> {
        let elf = crate::elf::parse(bytes)?;
        for seg in &elf.segments {
            self.load_at(seg.paddr, &bytes[seg.offset..seg.offset + seg.filesz])?;
            // memsz beyond filesz is zero (RAM starts zeroed, but a reload may not be)
            if seg.memsz > seg.filesz {
                let r = self
                    .bus
                    .ram_range(seg.paddr + seg.filesz as u64, (seg.memsz - seg.filesz) as u64)
                    .ok_or("a segment's zero-filled part does not fit in RAM")?;
                self.bus.ram[r].fill(0);
            }
        }
        self.pc = elf.entry;
        Ok(elf.symbols)
    }

    pub fn flush(&mut self) {
        self.bus.flush();
    }

    /// Read RAM at physical address `addr` (None outside RAM). Device registers are not read.
    pub fn peek(&self, addr: u64, len: u64) -> Option<u64> {
        if len > 8 {
            return None;
        }
        let r = self.bus.ram_range(addr, len)?;
        let mut buf = [0u8; 8];
        buf[..len as usize].copy_from_slice(&self.bus.ram[r]);
        Some(u64::from_le_bytes(buf))
    }

    /// Write RAM at physical address `addr`. Returns false outside RAM.
    pub fn poke(&mut self, addr: u64, len: u64, val: u64) -> bool {
        match self.bus.ram_range(addr, len) {
            Some(r) if len <= 8 => {
                self.bus.ram[r].copy_from_slice(&val.to_le_bytes()[..len as usize]);
                true
            }
            _ => false,
        }
    }

    /// The exit code, once the program has stopped.
    pub fn halted(&self) -> Option<i32> {
        self.bus.halted
    }

    // ---------------------------------------------------------------- translation

    fn flush_tlb(&mut self) {
        self.tlb.fill(TLB_EMPTY);
    }

    /// May a page with these flags be used for `acc` at privilege `eff`?
    fn page_allows(&self, flags: u64, acc: Access, eff: u64) -> bool {
        let user_page = flags & PTE_U != 0;
        if eff == PRV_U as u64 {
            if !user_page {
                return false;
            }
        } else if user_page && (acc == Access::Fetch || self.mstatus & MSTATUS_SUM == 0) {
            return false;
        }
        match acc {
            Access::Fetch => flags & PTE_X != 0,
            Access::Load => flags & PTE_R != 0 || (flags & PTE_X != 0 && self.mstatus & MSTATUS_MXR != 0),
            Access::Store => flags & PTE_W != 0,
        }
    }

    /// Virtual to physical address.
    #[inline]
    fn translate(&mut self, va: u64, acc: Access) -> Result<u64, Exc> {
        let eff = if acc != Access::Fetch && self.mstatus & MSTATUS_MPRV != 0 {
            (self.mstatus >> 11) & 3
        } else {
            self.prv as u64
        };
        if eff == PRV_M as u64 || self.satp >> 60 == 0 {
            return Ok(va);
        }
        let vpn = va >> 12;
        let e = self.tlb[(vpn as usize) & (TLB_SIZE - 1)];
        if e.vpn == vpn && self.page_allows(e.flags, acc, eff) && (acc != Access::Store || e.flags & PTE_D != 0) {
            return Ok((e.ppn << 12) | (va & 0xFFF));
        }
        self.walk(va, acc, eff)
    }

    /// The Sv39 page-table walk, filling the TLB.
    fn walk(&mut self, va: u64, acc: Access, eff: u64) -> Result<u64, Exc> {
        let page_fault = exc(acc.page_fault(), va);
        let access_fault = exc(acc.access_fault(), va);
        // bits 63:39 must all equal bit 38
        if ((va as i64) << 25 >> 25) as u64 != va {
            return Err(page_fault);
        }
        let mut table = (self.satp & ((1 << 44) - 1)) << 12;
        for level in (0..3u32).rev() {
            let idx = (va >> (12 + 9 * level)) & 0x1FF;
            let pte_addr = table + idx * 8;
            let pte = self.bus.ram_range(pte_addr, 8).map(|_| self.bus.load(pte_addr, 8).unwrap()).ok_or(access_fault)?;
            if pte & PTE_V == 0 || (pte & PTE_R == 0 && pte & PTE_W != 0) || pte >> 54 != 0 {
                return Err(page_fault);
            }
            let ppn = (pte >> 10) & ((1 << 44) - 1);
            if pte & (PTE_R | PTE_X) == 0 {
                // a pointer to the next level
                if level == 0 {
                    return Err(page_fault);
                }
                table = ppn << 12;
                continue;
            }
            // a leaf
            let low = (1u64 << (9 * level)) - 1;
            if ppn & low != 0 || !self.page_allows(pte, acc, eff) {
                return Err(page_fault);
            }
            let mut new = pte | PTE_A;
            if acc == Access::Store {
                new |= PTE_D;
            }
            if new != pte {
                if self.bus.ram_range(pte_addr, 8).is_none() {
                    return Err(access_fault);
                }
                self.bus.store(pte_addr, 8, new).map_err(|_| access_fault)?;
            }
            let phys_ppn = (ppn & !low) | ((va >> 12) & low);
            let vpn = va >> 12;
            self.tlb[(vpn as usize) & (TLB_SIZE - 1)] = TlbEntry { vpn, ppn: phys_ppn, flags: new };
            return Ok((phys_ppn << 12) | (va & 0xFFF));
        }
        Err(page_fault)
    }

    /// The physical address `va` maps to as the program running now would see it, without
    /// changing anything (no accessed or dirty bits, no TLB fill, no faults). None if it is not
    /// mapped. In machine mode, or with paging off, addresses are physical.
    pub fn debug_translate(&self, va: u64) -> Option<u64> {
        if self.prv == PRV_M || self.satp >> 60 == 0 {
            return Some(va);
        }
        if ((va as i64) << 25 >> 25) as u64 != va {
            return None;
        }
        let mut table = (self.satp & ((1 << 44) - 1)) << 12;
        for level in (0..3u32).rev() {
            let pte_addr = table + ((va >> (12 + 9 * level)) & 0x1FF) * 8;
            let r = self.bus.ram_range(pte_addr, 8)?;
            let pte = u64::from_le_bytes(self.bus.ram[r].try_into().ok()?);
            if pte & PTE_V == 0 {
                return None;
            }
            let ppn = (pte >> 10) & ((1 << 44) - 1);
            if pte & (PTE_R | PTE_X) == 0 {
                table = ppn << 12;
                continue;
            }
            let low = (1u64 << (9 * level)) - 1;
            let phys_ppn = (ppn & !low) | ((va >> 12) & low);
            return Some((phys_ppn << 12) | (va & 0xFFF));
        }
        None
    }

    fn is_io(&self, pa: u64) -> bool {
        pa.wrapping_sub(RAM_BASE) >= self.bus.ram.len() as u64
    }

    /// A load as the running program sees it, through translation.
    fn load_mem(&mut self, va: u64, len: u64) -> Result<u64, Exc> {
        if (va & 0xFFF) + len > 0x1000 {
            // crosses a page: translate each byte
            let mut v = 0u64;
            for i in 0..len {
                v |= self.load_mem(va.wrapping_add(i), 1)? << (8 * i);
            }
            return Ok(v);
        }
        let pa = self.translate(va, Access::Load)?;
        let io = self.is_io(pa);
        self.bus.steps = self.steps;
        let r = self.bus.load(pa, len).map_err(|_| exc(EXC_LOAD_ACCESS, va));
        if io {
            self.hw_mip = self.bus.hw_mip();
        }
        r
    }

    /// A store as the running program sees it, through translation.
    fn store_mem(&mut self, va: u64, len: u64, val: u64) -> Result<(), Exc> {
        if (va & 0xFFF) + len > 0x1000 {
            // translate every byte first so that a fault stores nothing
            for i in 0..len {
                self.translate(va.wrapping_add(i), Access::Store)?;
            }
            for i in 0..len {
                self.store_mem(va.wrapping_add(i), 1, val >> (8 * i))?;
            }
            return Ok(());
        }
        let pa = self.translate(va, Access::Store)?;
        let io = self.is_io(pa);
        self.bus.steps = self.steps;
        let r = self.bus.store(pa, len, val).map_err(|_| exc(EXC_STORE_ACCESS, va));
        if io {
            self.hw_mip = self.bus.hw_mip();
        }
        r
    }

    /// Read the halfword of RAM at virtual address `addr` as an instruction fetch.
    fn fetch16(&mut self, addr: u64) -> Result<u16, Exc> {
        let pa = self.translate(addr, Access::Fetch)?;
        let off = pa.wrapping_sub(RAM_BASE);
        match self.bus.ram.get(off as usize..off.wrapping_add(2) as usize) {
            Some(b) if off < self.bus.ram.len() as u64 => Ok(u16::from_le_bytes(b.try_into().unwrap())),
            _ => Err(exc(EXC_INST_ACCESS, addr)),
        }
    }

    /// The instruction at `pc` as it is encoded (a compressed one in the low 16 bits) and its
    /// length in bytes. An instruction may straddle a page boundary; each half is translated and
    /// checked on its own, and a fault in the second reports the address of that half.
    fn fetch(&mut self) -> Result<(u32, u64), Exc> {
        let pc = self.pc;
        if pc & 1 != 0 {
            return Err(exc(EXC_INST_MISALIGNED, pc));
        }
        let lo = self.fetch16(pc)?;
        if !crate::rvc::is_wide(lo) {
            return Ok((lo as u32, 2));
        }
        let hi = self.fetch16(pc.wrapping_add(2))?;
        Ok((lo as u32 | (hi as u32) << 16, 4))
    }

    // ---------------------------------------------------------------- CSRs

    fn mip(&self) -> u64 {
        self.mip_sw | self.hw_mip
    }

    fn counter_enabled(&self, bit: u32) -> bool {
        match self.prv {
            PRV_M => true,
            PRV_S => self.mcounteren >> bit & 1 != 0,
            _ => self.mcounteren >> bit & 1 != 0 && self.scounteren >> bit & 1 != 0,
        }
    }

    /// Read a CSR without any privilege checks. None if there is no such register.
    pub fn csr_peek(&mut self, addr: u16) -> Option<u64> {
        Some(match addr {
            0x100 => (self.mstatus & SSTATUS_VISIBLE) | (2 << 32),
            0x104 => self.mie & self.mideleg & MIP_S_BITS,
            0x105 => self.stvec,
            0x106 => self.scounteren,
            0x10A => 0,
            0x140 => self.sscratch,
            0x141 => self.sepc,
            0x142 => self.scause,
            0x143 => self.stval,
            0x144 => self.mip() & self.mideleg & MIP_S_BITS,
            0x180 => self.satp,
            0x300 => self.mstatus | MSTATUS_XL,
            0x301 => MISA,
            0x302 => self.medeleg,
            0x303 => self.mideleg,
            0x304 => self.mie,
            0x305 => self.mtvec,
            0x306 => self.mcounteren,
            0x30A => 0,
            0x320 => self.mcountinhibit,
            0x340 => self.mscratch,
            0x341 => self.mepc,
            0x342 => self.mcause,
            0x343 => self.mtval,
            0x344 => self.mip(),
            0x3A0 => self.pmpcfg[0],
            0x3A2 => self.pmpcfg[1],
            0x3B0..=0x3BF => self.pmpaddr[(addr - 0x3B0) as usize],
            0x3C0..=0x3EF => 0,
            0xB00 | 0xC00 => self.steps.wrapping_add(self.cycle_off),
            0xB02 | 0xC02 => self.instret.wrapping_add(self.instret_off),
            0xC01 => self.bus.mtime(),
            0xB03..=0xB1F | 0xC03..=0xC1F | 0x323..=0x33F => 0,
            0xF11..=0xF15 => 0,
            _ => return None,
        })
    }

    /// Write a CSR without privilege checks. None if there is no such register or it is read-only.
    pub fn csr_poke(&mut self, addr: u16, v: u64) -> Option<()> {
        match addr {
            0x100 => self.mstatus = (self.mstatus & !SSTATUS_WRITABLE) | (v & SSTATUS_WRITABLE),
            0x104 => self.mie = (self.mie & !self.mideleg) | (v & self.mideleg & MIP_S_BITS),
            0x105 => self.stvec = legal_tvec(v, self.stvec),
            0x106 => self.scounteren = v & 7,
            0x10A => {}
            0x140 => self.sscratch = v,
            0x141 => self.sepc = v & !1,
            0x142 => self.scause = v,
            0x143 => self.stval = v,
            0x144 => self.mip_sw = (self.mip_sw & !(self.mideleg & MIP_SSIP)) | (v & self.mideleg & MIP_SSIP),
            0x180 => {
                let mode = v >> 60;
                if mode == 0 || mode == 8 {
                    self.satp = v & !(0xF << 60) | (mode << 60);
                    self.flush_tlb();
                }
            }
            0x300 => {
                let mut new = (self.mstatus & !MSTATUS_WRITABLE) | (v & MSTATUS_WRITABLE);
                if (new & MSTATUS_MPP) >> 11 == 2 {
                    new = (new & !MSTATUS_MPP) | (self.mstatus & MSTATUS_MPP);
                }
                self.mstatus = new;
            }
            0x301 => {}
            0x302 => self.medeleg = v & MEDELEG_MASK,
            0x303 => self.mideleg = v & MIP_S_BITS,
            0x304 => self.mie = v & MIE_MASK,
            0x305 => self.mtvec = legal_tvec(v, self.mtvec),
            0x306 => self.mcounteren = v & 7,
            0x30A => {}
            0x320 => self.mcountinhibit = v & 5,
            0x340 => self.mscratch = v,
            0x341 => self.mepc = v & !1,
            0x342 => self.mcause = v,
            0x343 => self.mtval = v,
            0x344 => self.mip_sw = v & MIP_S_BITS,
            0x3A0 => self.pmpcfg[0] = v,
            0x3A2 => self.pmpcfg[1] = v,
            0x3B0..=0x3BF => self.pmpaddr[(addr - 0x3B0) as usize] = v & ((1 << 54) - 1),
            0x3C0..=0x3EF => {}
            0xB00 => self.cycle_off = v.wrapping_sub(self.steps),
            0xB02 => self.instret_off = v.wrapping_sub(self.instret),
            0xB03..=0xB1F | 0x323..=0x33F => {}
            _ => return None,
        }
        Some(())
    }

    /// The architectural read of a CSR from the running program: privilege and gating checked.
    fn csr_read(&mut self, addr: u16) -> Option<u64> {
        if (self.prv as u16) < (addr >> 8) & 3 {
            return None;
        }
        match addr {
            0x180 if self.prv == PRV_S && self.mstatus & MSTATUS_TVM != 0 => return None,
            0xC00..=0xC02 if !self.counter_enabled((addr & 3) as u32) => return None,
            0xC03..=0xC1F if !self.counter_enabled((addr & 0x1F) as u32) => return None,
            _ => {}
        }
        if addr == 0x3A1 || addr == 0x3A3 {
            return None; // odd pmpcfg registers do not exist on RV64
        }
        self.bus.steps = self.steps;
        self.csr_peek(addr)
    }

    fn csr_write(&mut self, addr: u16, v: u64) -> Option<()> {
        if (self.prv as u16) < (addr >> 8) & 3 || (addr >> 10) & 3 == 3 {
            return None;
        }
        if addr == 0x180 && self.prv == PRV_S && self.mstatus & MSTATUS_TVM != 0 {
            return None;
        }
        self.csr_poke(addr, v)
    }

    // ---------------------------------------------------------------- traps

    /// Which interrupt, if any, is taken now.
    fn pending_interrupt(&self) -> Option<u64> {
        let pend = self.mip() & self.mie;
        if pend == 0 {
            return None;
        }
        let m_ok = self.prv < PRV_M || self.mstatus & MSTATUS_MIE != 0;
        let s_ok = self.prv < PRV_S || (self.prv == PRV_S && self.mstatus & MSTATUS_SIE != 0);
        let mut take = if m_ok { pend & !self.mideleg } else { 0 };
        if take == 0 && s_ok {
            take = pend & self.mideleg;
        }
        // priority: MEI, MSI, MTI, SEI, SSI, STI
        [11u64, 3, 7, 9, 1, 5].into_iter().find(|c| take >> c & 1 != 0)
    }

    /// Enter a trap handler. `cause` includes [`CAUSE_INTERRUPT`] for interrupts.
    fn take_trap(&mut self, cause: u64, tval: u64) -> Result<(), Fault> {
        let interrupt = cause & CAUSE_INTERRUPT != 0;
        let code = cause & !CAUSE_INTERRUPT;
        let deleg = if interrupt { self.mideleg } else { self.medeleg };
        let to_s = self.prv <= PRV_S && deleg >> code & 1 != 0;
        let tvec = if to_s { self.stvec } else { self.mtvec };
        if tvec & !3 == 0 {
            return Err(Fault::NoHandler { cause, pc: self.pc, tval });
        }
        let target = (tvec & !3) + if interrupt && tvec & 3 == 1 { 4 * code } else { 0 };
        if to_s {
            self.sepc = self.pc;
            self.scause = cause;
            self.stval = tval;
            let sie = self.mstatus & MSTATUS_SIE != 0;
            self.mstatus &= !(MSTATUS_SPIE | MSTATUS_SIE | MSTATUS_SPP);
            if sie {
                self.mstatus |= MSTATUS_SPIE;
            }
            if self.prv == PRV_S {
                self.mstatus |= MSTATUS_SPP;
            }
            self.prv = PRV_S;
        } else {
            self.mepc = self.pc;
            self.mcause = cause;
            self.mtval = tval;
            let mie = self.mstatus & MSTATUS_MIE != 0;
            self.mstatus &= !(MSTATUS_MPIE | MSTATUS_MIE | MSTATUS_MPP);
            if mie {
                self.mstatus |= MSTATUS_MPIE;
            }
            self.mstatus |= (self.prv as u64) << 11;
            self.prv = PRV_M;
        }
        self.pc = target;
        self.reservation = None;
        Ok(())
    }

    fn mret(&mut self) {
        let mpp = ((self.mstatus & MSTATUS_MPP) >> 11) as u8;
        let mpie = self.mstatus & MSTATUS_MPIE != 0;
        self.mstatus &= !(MSTATUS_MIE | MSTATUS_MPIE | MSTATUS_MPP);
        if mpie {
            self.mstatus |= MSTATUS_MIE;
        }
        self.mstatus |= MSTATUS_MPIE;
        if mpp != PRV_M {
            self.mstatus &= !MSTATUS_MPRV;
        }
        self.prv = mpp;
        self.pc = self.mepc;
        self.reservation = None;
    }

    fn sret(&mut self) {
        let spp = if self.mstatus & MSTATUS_SPP != 0 { PRV_S } else { PRV_U };
        let spie = self.mstatus & MSTATUS_SPIE != 0;
        self.mstatus &= !(MSTATUS_SIE | MSTATUS_SPIE | MSTATUS_SPP);
        if spie {
            self.mstatus |= MSTATUS_SIE;
        }
        self.mstatus |= MSTATUS_SPIE;
        self.mstatus &= !MSTATUS_MPRV;
        self.prv = spp;
        self.pc = self.sepc;
        self.reservation = None;
    }

    // ---------------------------------------------------------------- wfi

    /// Sleep until an enabled interrupt is pending or the host sets the wake flag. It is a fault
    /// if nothing could ever wake the hart.
    fn wfi(&mut self) -> Result<(), Fault> {
        loop {
            self.bus.steps = self.steps;
            self.hw_mip = self.bus.hw_mip();
            self.bus.audio.sync(self.steps);
            if self.mip() & self.mie != 0 || self.bus.wake.load(Ordering::Relaxed) {
                return Ok(());
            }
            let kbd_on = self.bus.kbd_ctrl & KBD_IRQ_EN != 0 || self.bus.uart.wants_input();
            let timer_src = self.mie & MIP_MTIP != 0 && self.bus.mtimecmp != u64::MAX;
            let pcm_on = self.bus.pcm_wakes_wfi();
            let dev_src = self.mie & (MIP_SEIP | MIP_MEIP) != 0 && (self.bus.pit_next.is_some() || kbd_on || pcm_on);
            if !timer_src && !dev_src {
                return Err(Fault::WfiDeadlock);
            }
            // (the PIT runs on the host clock, so a running PIT still needs real time to pass)
            if timer_src && self.bus.pit_next.is_none() && matches!(self.bus.timebase, Timebase::Steps(_)) {
                // with an instruction-counted clock the only thing that can happen while the hart
                // sleeps is the timer (or a key, which the next pass of the loop notices): let the
                // clock jump to the deadline
                let target = self.bus.mtimecmp;
                self.bus.set_mtime(target);
                continue;
            }
            self.bus.flush();
            // sleep in short slices so a wake request is noticed promptly
            let slice = Duration::from_millis(20);
            let mut timeout = slice;
            if timer_src {
                timeout = timeout.min(self.bus.until_timer().unwrap_or(slice));
            }
            if let Some(n) = self.bus.pit_next {
                timeout = timeout.min(n.saturating_duration_since(std::time::Instant::now()));
            }
            if pcm_on {
                // wake when the stream reaches its low-water mark (a little early is fine: the loop looks again)
                let water = self.bus.pcm_water as usize;
                timeout = timeout.min(self.bus.audio.until_pcm_at_most(water).max(Duration::from_millis(1)));
            }
            if kbd_on {
                self.bus.kbd.wait(timeout);
            } else {
                std::thread::sleep(timeout);
            }
        }
    }

    // ---------------------------------------------------------------- execution

    #[inline]
    fn set_reg(&mut self, r: u32, v: u64) {
        self.regs[r as usize] = v;
        self.regs[0] = 0;
    }

    /// Run one step: take a pending interrupt, or execute one instruction (or take the
    /// exception it raises).
    pub fn step(&mut self) -> Result<Step, Fault> {
        if let Some(code) = self.bus.halted {
            return Ok(Step::Halted(code));
        }
        if let Some(e) = self.bus.io_error.take() {
            return Err(Fault::Io(e));
        }
        self.steps += 1;
        self.bus.steps = self.steps;
        if self.steps & (POLL_INTERVAL - 1) == 0 {
            self.hw_mip = self.bus.hw_mip();
            self.bus.audio.sync(self.steps);
        }
        if let Some(code) = self.pending_interrupt() {
            let (pc, cause) = (self.pc, CAUSE_INTERRUPT | code);
            self.take_trap(cause, 0)?;
            return Ok(Step::Trapped { pc, cause, tval: 0 });
        }
        let pc = self.pc;
        let (inst, len) = match self.fetch() {
            Ok(i) => i,
            Err(e) => return self.trap(e),
        };
        let wide = if len == 4 { Some(inst) } else { crate::rvc::expand(inst as u16) };
        let result = match wide {
            Some(w) => self.exec(w, inst, len),
            None => Err(illegal(inst).into()),
        };
        match result {
            Ok(()) => {
                self.instret += 1;
                match self.bus.halted {
                    Some(code) => Ok(Step::Halted(code)),
                    None => Ok(Step::Executed { pc, inst }),
                }
            }
            Err(Outcome::Exc(e)) => self.trap(e),
            Err(Outcome::Fault(f)) => Err(f),
        }
    }

    fn trap(&mut self, e: Exc) -> Result<Step, Fault> {
        let pc = self.pc;
        self.take_trap(e.cause, e.tval)?;
        Ok(Step::Trapped { pc, cause: e.cause, tval: e.tval })
    }

    /// Run until the program halts or `max_steps` steps have been taken in total.
    pub fn run(&mut self, max_steps: u64) -> Result<i32, Fault> {
        loop {
            if self.steps >= max_steps {
                return Err(Fault::StepLimit);
            }
            if let Step::Halted(code) = self.step()? {
                return Ok(code);
            }
        }
    }

    /// Execute `inst`, a 32-bit instruction; `raw` is how it was encoded (a halfword if it was
    /// compressed) and `len` how long that is. A trap reports `raw`.
    fn exec(&mut self, inst: u32, raw: u32, len: u64) -> Result<(), Outcome> {
        let pc = self.pc;
        let mut next = pc.wrapping_add(len);
        let rd = (inst >> 7) & 31;
        let f3 = (inst >> 12) & 7;
        let rs1 = (inst >> 15) & 31;
        let rs2 = (inst >> 20) & 31;
        let f7 = inst >> 25;
        let a = self.regs[rs1 as usize];
        let b = self.regs[rs2 as usize];
        let imm_i = ((inst as i32) >> 20) as i64 as u64;
        match inst & 0x7F {
            0x37 => self.set_reg(rd, (inst & 0xFFFF_F000) as i32 as i64 as u64),
            0x17 => self.set_reg(rd, pc.wrapping_add((inst & 0xFFFF_F000) as i32 as i64 as u64)),
            0x6F => {
                let imm = ((((inst as i32) >> 31) as i64 as u64) << 20)
                    | (((inst >> 12) & 0xFF) as u64) << 12
                    | (((inst >> 20) & 1) as u64) << 11
                    | (((inst >> 21) & 0x3FF) as u64) << 1;
                let target = pc.wrapping_add(imm);
                if target & 1 != 0 {
                    return Err(exc(EXC_INST_MISALIGNED, target).into());
                }
                self.set_reg(rd, next);
                next = target;
            }
            0x67 if f3 == 0 => {
                let target = a.wrapping_add(imm_i) & !1;
                if target & 1 != 0 {
                    return Err(exc(EXC_INST_MISALIGNED, target).into());
                }
                self.set_reg(rd, next);
                next = target;
            }
            0x63 => {
                let taken = match f3 {
                    0 => a == b,
                    1 => a != b,
                    4 => (a as i64) < (b as i64),
                    5 => (a as i64) >= (b as i64),
                    6 => a < b,
                    7 => a >= b,
                    _ => return Err(illegal(raw).into()),
                };
                if taken {
                    let imm = (((inst as i32) >> 31) as i64 as u64) << 12
                        | (((inst >> 7) & 1) as u64) << 11
                        | (((inst >> 25) & 0x3F) as u64) << 5
                        | (((inst >> 8) & 0xF) as u64) << 1;
                    let target = pc.wrapping_add(imm);
                    if target & 1 != 0 {
                        return Err(exc(EXC_INST_MISALIGNED, target).into());
                    }
                    next = target;
                }
            }
            0x03 => {
                let addr = a.wrapping_add(imm_i);
                let v = match f3 {
                    0 => self.load_mem(addr, 1)? as i8 as i64 as u64,
                    1 => self.load_mem(addr, 2)? as i16 as i64 as u64,
                    2 => self.load_mem(addr, 4)? as i32 as i64 as u64,
                    3 => self.load_mem(addr, 8)?,
                    4 => self.load_mem(addr, 1)?,
                    5 => self.load_mem(addr, 2)?,
                    6 => self.load_mem(addr, 4)?,
                    _ => return Err(illegal(raw).into()),
                };
                self.set_reg(rd, v);
            }
            0x23 => {
                let imm = (((inst as i32) >> 25) as i64 as u64) << 5 | ((inst >> 7) & 31) as u64;
                let addr = a.wrapping_add(imm);
                match f3 {
                    0..=3 => self.store_mem(addr, 1 << f3, b)?,
                    _ => return Err(illegal(raw).into()),
                }
            }
            0x13 => {
                let sh = (inst >> 20) & 63;
                let v = match f3 {
                    0 => a.wrapping_add(imm_i),
                    1 if inst >> 26 == 0 => a << sh,
                    2 => ((a as i64) < (imm_i as i64)) as u64,
                    3 => (a < imm_i) as u64,
                    4 => a ^ imm_i,
                    5 if inst >> 26 == 0 => a >> sh,
                    5 if inst >> 26 == 0x10 => ((a as i64) >> sh) as u64,
                    6 => a | imm_i,
                    7 => a & imm_i,
                    _ => return Err(illegal(raw).into()),
                };
                self.set_reg(rd, v);
            }
            0x1B => {
                let sh = (inst >> 20) & 31;
                let v = match f3 {
                    0 => a.wrapping_add(imm_i) as i32,
                    1 if f7 == 0 => ((a as u32) << sh) as i32,
                    5 if f7 == 0 => ((a as u32) >> sh) as i32,
                    5 if f7 == 0x20 => (a as i32) >> sh,
                    _ => return Err(illegal(raw).into()),
                };
                self.set_reg(rd, v as i64 as u64);
            }
            0x33 => {
                let v = match (f7, f3) {
                    (0, 0) => a.wrapping_add(b),
                    (0x20, 0) => a.wrapping_sub(b),
                    (0, 1) => a << (b & 63),
                    (0, 2) => ((a as i64) < (b as i64)) as u64,
                    (0, 3) => (a < b) as u64,
                    (0, 4) => a ^ b,
                    (0, 5) => a >> (b & 63),
                    (0x20, 5) => ((a as i64) >> (b & 63)) as u64,
                    (0, 6) => a | b,
                    (0, 7) => a & b,
                    (1, 0) => a.wrapping_mul(b),
                    (1, 1) => (((a as i64 as i128) * (b as i64 as i128)) >> 64) as u64,
                    (1, 2) => (((a as i64 as i128) * (b as u128 as i128)) >> 64) as u64,
                    (1, 3) => (((a as u128) * (b as u128)) >> 64) as u64,
                    (1, 4) => {
                        if b == 0 {
                            u64::MAX
                        } else {
                            (a as i64).wrapping_div(b as i64) as u64
                        }
                    }
                    (1, 5) => a.checked_div(b).unwrap_or(u64::MAX),
                    (1, 6) => {
                        if b == 0 {
                            a
                        } else {
                            (a as i64).wrapping_rem(b as i64) as u64
                        }
                    }
                    (1, 7) => a.checked_rem(b).unwrap_or(a),
                    _ => return Err(illegal(raw).into()),
                };
                self.set_reg(rd, v);
            }
            0x3B => {
                let (wa, wb) = (a as i32, b as i32);
                let v = match (f7, f3) {
                    (0, 0) => wa.wrapping_add(wb),
                    (0x20, 0) => wa.wrapping_sub(wb),
                    (0, 1) => ((a as u32) << (b & 31)) as i32,
                    (0, 5) => ((a as u32) >> (b & 31)) as i32,
                    (0x20, 5) => wa >> (b & 31),
                    (1, 0) => wa.wrapping_mul(wb),
                    (1, 4) => {
                        if wb == 0 {
                            -1
                        } else {
                            wa.wrapping_div(wb)
                        }
                    }
                    (1, 5) => ((a as u32).checked_div(b as u32).unwrap_or(u32::MAX)) as i32,
                    (1, 6) => {
                        if wb == 0 {
                            wa
                        } else {
                            wa.wrapping_rem(wb)
                        }
                    }
                    (1, 7) => ((a as u32).checked_rem(b as u32).unwrap_or(a as u32)) as i32,
                    _ => return Err(illegal(raw).into()),
                };
                self.set_reg(rd, v as i64 as u64);
            }
            0x0F => match f3 {
                0 => {} // fence
                1 => {} // fence.i: instruction fetches always see memory
                _ => return Err(illegal(raw).into()),
            },
            0x2F => self.amo(inst, rd, f3, rs1, rs2, a, b)?,
            0x73 => return self.system(inst, rd, f3, rs1, rs2, f7, a),
            _ => return Err(illegal(raw).into()),
        }
        self.pc = next;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn amo(&mut self, inst: u32, rd: u32, f3: u32, _rs1: u32, rs2: u32, a: u64, b: u64) -> Result<(), Outcome> {
        let (size, w) = match f3 {
            2 => (4u64, true),
            3 => (8u64, false),
            _ => return Err(illegal(inst).into()),
        };
        let op = inst >> 27;
        let is_lr = op == 0x02;
        if is_lr && rs2 != 0 || !matches!(op, 0x00 | 0x01 | 0x02 | 0x03 | 0x04 | 0x08 | 0x0C | 0x10 | 0x14 | 0x18 | 0x1C) {
            return Err(illegal(inst).into());
        }
        if a & (size - 1) != 0 {
            let cause = if is_lr { EXC_LOAD_MISALIGNED } else { EXC_STORE_MISALIGNED };
            return Err(exc(cause, a).into());
        }
        if op == 0x03 && self.reservation != Some(a) {
            // no reservation: the store-conditional fails without touching memory
            self.reservation = None;
            self.set_reg(rd, 1);
            return Ok(());
        }
        let acc = if is_lr { Access::Load } else { Access::Store };
        let pa = self.translate(a, acc)?;
        if self.bus.ram_range(pa, size).is_none() {
            return Err(exc(acc.access_fault(), a).into());
        }
        let rd_val = |v: u64| if w { v as i32 as i64 as u64 } else { v };
        match op {
            0x02 => {
                let v = self.bus.load(pa, size).unwrap();
                self.reservation = Some(a);
                self.set_reg(rd, rd_val(v));
            }
            0x03 => {
                self.bus.store(pa, size, b).unwrap();
                self.set_reg(rd, 0);
                self.reservation = None;
            }
            _ => {
                let old = self.bus.load(pa, size).unwrap();
                let (x, y) = if w { (old as i32 as i64, b as i32 as i64) } else { (old as i64, b as i64) };
                let (ux, uy) = if w { (old as u32 as u64, b as u32 as u64) } else { (old, b) };
                let new = match op {
                    0x01 => b,
                    0x00 => old.wrapping_add(b),
                    0x04 => old ^ b,
                    0x0C => old & b,
                    0x08 => old | b,
                    0x10 => if x < y { old } else { b },
                    0x14 => if x > y { old } else { b },
                    0x18 => if ux < uy { old } else { b },
                    _ => if ux > uy { old } else { b },
                };
                self.bus.store(pa, size, new).unwrap();
                self.set_reg(rd, rd_val(old));
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn system(&mut self, inst: u32, rd: u32, f3: u32, rs1: u32, rs2: u32, f7: u32, a: u64) -> Result<(), Outcome> {
        let pc = self.pc;
        if f3 == 0 {
            match inst {
                0x0000_0073 => {
                    let cause = match self.prv {
                        PRV_U => EXC_ECALL_U,
                        PRV_S => EXC_ECALL_S,
                        _ => EXC_ECALL_M,
                    };
                    return Err(exc(cause, 0).into());
                }
                0x0010_0073 => return Err(exc(EXC_BREAKPOINT, pc).into()),
                0x3020_0073 => {
                    if self.prv != PRV_M {
                        return Err(illegal(inst).into());
                    }
                    self.mret();
                    return Ok(());
                }
                0x1020_0073 => {
                    if self.prv == PRV_U || (self.prv == PRV_S && self.mstatus & MSTATUS_TSR != 0) {
                        return Err(illegal(inst).into());
                    }
                    self.sret();
                    return Ok(());
                }
                0x1050_0073 => {
                    if self.prv == PRV_U || (self.prv == PRV_S && self.mstatus & MSTATUS_TW != 0) {
                        return Err(illegal(inst).into());
                    }
                    self.wfi().map_err(Outcome::Fault)?;
                }
                _ if f7 == 0x09 && rd == 0 => {
                    // sfence.vma
                    if self.prv == PRV_U || (self.prv == PRV_S && self.mstatus & MSTATUS_TVM != 0) {
                        return Err(illegal(inst).into());
                    }
                    self.flush_tlb();
                }
                _ => return Err(illegal(inst).into()),
            }
            self.pc = pc.wrapping_add(4);
            return Ok(());
        }
        if f3 == 4 {
            return Err(illegal(inst).into());
        }
        let addr = (inst >> 20) as u16;
        let imm_form = f3 >= 5;
        let src = if imm_form { rs1 as u64 } else { a };
        let write = match f3 & 3 {
            1 => true,
            _ => rs1 != 0, // csrrs/csrrc with x0 or a zero immediate only read
        };
        let _ = rs2;
        let old = if f3 & 3 == 1 && rd == 0 { 0 } else { self.csr_read(addr).ok_or_else(|| illegal(inst))? };
        if write {
            // mip.SEIP reads as the OR of the software bit and the interrupt controller's line, but
            // only the software bit takes part in a set or clear: otherwise `csrs mip, STIP` (what
            // firmware does to hand a timer interrupt to a kernel) would copy a passing external
            // interrupt into the software bit, and it would never go away
            let old = if addr == 0x344 && f3 & 3 != 1 { (old & !MIP_SEIP) | (self.mip_sw & MIP_SEIP) } else { old };
            let new = match f3 & 3 {
                1 => src,
                2 => old | src,
                _ => old & !src,
            };
            self.csr_write(addr, new).ok_or_else(|| illegal(inst))?;
        }
        self.set_reg(rd, old);
        self.pc = pc.wrapping_add(4);
        Ok(())
    }
}

/// Why an instruction did not complete normally.
enum Outcome {
    Exc(Exc),
    Fault(Fault),
}

impl From<Exc> for Outcome {
    fn from(e: Exc) -> Outcome {
        Outcome::Exc(e)
    }
}

/// A write to `mtvec`/`stvec` with a reserved mode (2 or 3) is ignored.
fn legal_tvec(v: u64, old: u64) -> u64 {
    if v & 3 > 1 {
        old
    } else {
        v
    }
}

/// A view of the guest's framebuffer: `width * height` pixels of `0x00RRGGBB`, little-endian.
pub struct Framebuffer<'a> {
    pub width: usize,
    pub height: usize,
    pub pixels: &'a [u8],
}

// ---------------------------------------------------------------- snapshots

/// The first seven bytes of a snapshot; the eighth is the format version.
const SNAP_MAGIC: &[u8; 7] = b"VCSNAP\0";
const SNAP_VERSION: u8 = 5;

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn bytes(&mut self, n: usize) -> Result<&'a [u8], String> {
        if self.0.len() < n {
            return Err("snapshot is truncated".to_string());
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }
    fn u64(&mut self) -> Result<u64, String> {
        Ok(u64::from_le_bytes(self.bytes(8)?.try_into().unwrap()))
    }
}

/// The RAM size recorded in a snapshot, so a machine of the right size can be built for it.
pub fn snapshot_ram_size(data: &[u8]) -> Result<usize, String> {
    let mut r = Reader(data);
    let head = r.bytes(8).map_err(|_| "not a pebble snapshot".to_string())?;
    if &head[..7] != SNAP_MAGIC || head[7] != SNAP_VERSION {
        return Err("not a pebble snapshot for this machine (an older format is not read)".to_string());
    }
    usize::try_from(r.u64()?).map_err(|_| "snapshot RAM size is too large".to_string())
}

impl Cpu {
    /// Serialize the machine: registers, CSRs, timers, device registers and all of RAM (runs of
    /// zeros are stored compactly). Pending keyboard input, console output and the contents of
    /// the disk are not part of it: the disk is outside the machine and keeps whatever it holds.
    pub fn save_state(&mut self) -> Vec<u8> {
        let mut o = Vec::with_capacity(2048);
        let mut put = |v: u64| o.extend_from_slice(&v.to_le_bytes());
        let b = &self.bus;
        let remaining = b.pit_next.map(|n| n.saturating_duration_since(std::time::Instant::now()).as_millis() as u64);
        put(b.ram.len() as u64);
        for v in [
            self.pc,
            self.prv as u64,
            self.steps,
            self.instret,
            self.cycle_off,
            self.instret_off,
            self.mstatus,
            self.medeleg,
            self.mideleg,
            self.mie,
            self.mtvec,
            self.mscratch,
            self.mepc,
            self.mcause,
            self.mtval,
            self.mcounteren,
            self.mcountinhibit,
            self.mip_sw,
            self.stvec,
            self.sscratch,
            self.sepc,
            self.scause,
            self.stval,
            self.scounteren,
            self.satp,
        ] {
            put(v);
        }
        self.pmpcfg.iter().chain(self.pmpaddr.iter()).chain(self.regs.iter()).for_each(|v| put(*v));
        put(self.reservation.is_some() as u64);
        put(self.reservation.unwrap_or(0));
        put(b.halted.is_some() as u64);
        put(b.halted.unwrap_or(0) as i64 as u64);
        put(b.pit_period_ms);
        put(b.pit_pending as u64);
        put(remaining.is_some() as u64);
        put(remaining.unwrap_or(0));
        put(b.kbd_ctrl);
        b.uart.to_words().iter().for_each(|w| put(*w));
        for v in [b.fb.base, b.fb.width, b.fb.height, b.fb.ctrl, b.disk_status] {
            put(v);
        }
        put(b.mtime());
        put(b.mtimecmp);
        put(b.msip as u64);
        b.plic.priority.iter().for_each(|v| put(*v as u64));
        b.plic.enable.iter().chain(b.plic.threshold.iter()).for_each(|v| put(*v as u64));
        put(b.plic.claimed as u64);
        b.virtio.to_words().iter().for_each(|w| put(*w));
        let mut out = SNAP_MAGIC.to_vec();
        out.push(SNAP_VERSION);
        out.append(&mut o);
        let mem = &self.bus.ram;
        let mut i = 0;
        while i < mem.len() {
            let z = mem[i..].iter().take_while(|b| **b == 0).count();
            let start = i + z;
            // a literal run ends at the next stretch of 16+ zeros (shorter gaps aren't worth a chunk)
            let mut end = start;
            while end < mem.len() {
                if mem[end] == 0 && end + 16 <= mem.len() && mem[end..end + 16].iter().all(|b| *b == 0) {
                    break;
                }
                end += 1;
            }
            out.extend_from_slice(&(z as u64).to_le_bytes());
            out.extend_from_slice(&((end - start) as u64).to_le_bytes());
            out.extend_from_slice(&mem[start..end]);
            i = end;
        }
        out
    }

    /// Replace the machine's state with a snapshot. The RAM size must match. The keyboard and
    /// console connections are kept; on error nothing changes.
    pub fn load_state(&mut self, data: &[u8]) -> Result<(), String> {
        let ram = snapshot_ram_size(data)?;
        if ram != self.bus.ram.len() {
            return Err(format!("snapshot has {ram} bytes of RAM but this machine has {}", self.bus.ram.len()));
        }
        let mut r = Reader(&data[16..]);
        let mut v = [0u64; 25];
        for x in v.iter_mut() {
            *x = r.u64()?;
        }
        let mut pmpcfg = [0u64; 2];
        let mut pmpaddr = [0u64; 16];
        let mut regs = [0u64; 32];
        for x in pmpcfg.iter_mut().chain(pmpaddr.iter_mut()).chain(regs.iter_mut()) {
            *x = r.u64()?;
        }
        let (has_res, res) = (r.u64()?, r.u64()?);
        let (has_halt, halt) = (r.u64()?, r.u64()?);
        let (pit_period, pit_pending) = (r.u64()?, r.u64()? != 0);
        let (has_next, next) = (r.u64()?, r.u64()?);
        let kbd_ctrl = r.u64()?;
        let mut uart = [0u64; 8];
        for x in uart.iter_mut() {
            *x = r.u64()?;
        }
        let mut fbv = [0u64; 5];
        for x in fbv.iter_mut() {
            *x = r.u64()?;
        }
        let (mtime, mtimecmp, msip) = (r.u64()?, r.u64()?, r.u64()? != 0);
        let mut plic = crate::bus::Plic::default();
        for x in plic.priority.iter_mut() {
            *x = r.u64()? as u32;
        }
        for x in plic.enable.iter_mut().chain(plic.threshold.iter_mut()) {
            *x = r.u64()? as u32;
        }
        plic.claimed = r.u64()? as u32;
        let mut virtio = [0u64; crate::virtio::WORDS];
        for x in virtio.iter_mut() {
            *x = r.u64()?;
        }
        let mut chunks = Vec::new();
        let mut covered = 0usize;
        while covered < ram {
            let zeros = usize::try_from(r.u64()?).map_err(|_| "bad RAM chunk".to_string())?;
            let lits = usize::try_from(r.u64()?).map_err(|_| "bad RAM chunk".to_string())?;
            let total = zeros.checked_add(lits).filter(|t| *t <= ram - covered).ok_or("RAM chunk overruns RAM")?;
            chunks.push((zeros, r.bytes(lits)?));
            covered += total;
        }
        if regs[0] != 0 || ![0, 1, 3].contains(&v[1]) {
            return Err("snapshot is corrupt".to_string());
        }
        // everything checked: apply
        let mut at = 0usize;
        for (zeros, lits) in &chunks {
            self.bus.ram[at..at + zeros].fill(0);
            at += zeros;
            self.bus.ram[at..at + lits.len()].copy_from_slice(lits);
            at += lits.len();
        }
        self.pc = v[0];
        self.prv = v[1] as u8;
        self.steps = v[2];
        self.instret = v[3];
        self.cycle_off = v[4];
        self.instret_off = v[5];
        self.mstatus = v[6];
        self.medeleg = v[7];
        self.mideleg = v[8];
        self.mie = v[9];
        self.mtvec = v[10];
        self.mscratch = v[11];
        self.mepc = v[12];
        self.mcause = v[13];
        self.mtval = v[14];
        self.mcounteren = v[15];
        self.mcountinhibit = v[16];
        self.mip_sw = v[17];
        self.stvec = v[18];
        self.sscratch = v[19];
        self.sepc = v[20];
        self.scause = v[21];
        self.stval = v[22];
        self.scounteren = v[23];
        self.satp = v[24];
        self.pmpcfg = pmpcfg;
        self.pmpaddr = pmpaddr;
        self.regs = regs;
        self.reservation = (has_res != 0).then_some(res);
        self.flush_tlb();
        let b = &mut self.bus;
        b.halted = (has_halt != 0).then_some(halt as i64 as i32);
        b.pit_period_ms = pit_period;
        b.pit_pending = pit_pending;
        b.pit_next = (has_next != 0).then(|| std::time::Instant::now() + Duration::from_millis(next));
        b.kbd_ctrl = kbd_ctrl;
        b.uart = crate::uart::Uart::from_words(uart);
        b.fb = crate::bus::FbRegs { base: fbv[0], width: fbv[1], height: fbv[2], ctrl: fbv[3] };
        b.disk_status = fbv[4];
        b.steps = self.steps;
        b.set_mtime(mtime);
        b.mtimecmp = mtimecmp;
        b.msip = msip;
        b.plic = plic;
        b.virtio = crate::virtio::VirtioBlk::from_words(virtio);
        // sound is not part of a snapshot: whatever was playing stops
        b.audio.reset();
        b.audio_status = 0;
        b.pcm_status = 0;
        b.pcm_ctrl = 0;
        b.pcm_water = 0;
        if b.kbd_ctrl & KBD_IRQ_EN != 0 {
            b.kbd.poll();
        }
        self.hw_mip = self.bus.hw_mip();
        Ok(())
    }
}
