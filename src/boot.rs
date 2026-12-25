//! Starting the machine the way a kernel expects to be started: firmware first, then the kernel.
//!
//! The firmware is OpenSBI's `fw_dynamic` build for the generic platform (the file QEMU ships as
//! `opensbi-riscv64-generic-fw_dynamic.bin`). It runs in machine mode from the start of RAM, sets
//! up the machine from the device tree, offers the supervisor binary interface (SBI: timers, the
//! console, power-off) and then enters the kernel in supervisor mode. This module is the loader
//! that comes before it: it puts the pieces in RAM and sets the registers the way OpenSBI expects.
//!
//! ```text
//! 0x8000_0000   OpenSBI                      pc starts here, in machine mode
//! 0x8020_0000   the kernel (its text offset) next_addr in the dynamic info
//!               the initial RAM disk         halfway up RAM, or after the kernel
//!   top - 2 MiB the device tree              a1
//!   top - 4 KiB the dynamic info             a2
//! ```
//!
//! Registers at the start: `a0` = hart id (0), `a1` = the device tree, `a2` = the dynamic info.

use crate::cpu::Cpu;
use crate::fdt::{machine_dtb, DtbConfig};
use crate::platform::RAM_BASE;
use std::path::PathBuf;

/// What to start.
pub struct BootImage<'a> {
    /// OpenSBI, a flat binary (loaded at the start of RAM) or an ELF file.
    pub firmware: &'a [u8],
    /// The kernel: a RISC-V Linux `Image`, any flat binary (loaded at 0x80200000), or an ELF file.
    pub kernel: &'a [u8],
    pub initrd: Option<&'a [u8]>,
    pub bootargs: &'a str,
}

/// Where everything went.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layout {
    /// Where the kernel was loaded, and where OpenSBI will enter it.
    pub kernel_addr: u64,
    pub kernel_entry: u64,
    pub initrd: Option<(u64, u64)>,
    pub dtb: u64,
    pub dtb_len: u64,
    pub info: u64,
}

/// The firmware: `$PEBBLE_FIRMWARE`, else OpenSBI where QEMU or the distribution put it.
pub fn find_firmware() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("PEBBLE_FIRMWARE") {
        return Some(PathBuf::from(p));
    }
    [
        "/usr/share/qemu/opensbi-riscv64-generic-fw_dynamic.bin",
        "/usr/share/opensbi/lp64/generic/firmware/fw_dynamic.bin",
        "/usr/lib/riscv64-linux-gnu/opensbi/generic/fw_dynamic.bin",
        "/usr/share/qemu-system-riscv/opensbi-riscv64-generic-fw_dynamic.bin",
        "/usr/local/share/qemu/opensbi-riscv64-generic-fw_dynamic.bin",
    ]
    .iter()
    .map(PathBuf::from)
    .find(|p| p.is_file())
}

/// The text of the error for when there is none.
pub const NO_FIRMWARE: &str = "no OpenSBI firmware found: give --firmware FILE (QEMU installs one as opensbi-riscv64-generic-fw_dynamic.bin) or set PEBBLE_FIRMWARE";

const MIB2: u64 = 2 << 20;

/// `fw_dynamic_info` (OpenSBI's `struct fw_dynamic_info`, version 2): what to run next.
const INFO_MAGIC: u64 = 0x4942_534f; // "OSBI"
const INFO_VERSION: u64 = 2;
const MODE_S: u64 = 1;
/// The kernel goes here when nothing says otherwise (OpenSBI's own default for `virt`).
const DEFAULT_KERNEL_OFFSET: u64 = 0x20_0000;

fn align_up(v: u64, a: u64) -> u64 {
    v.div_ceil(a) * a
}

fn align_down(v: u64, a: u64) -> u64 {
    v / a * a
}

fn u64_at(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

/// A RISC-V Linux `Image` starts with a 64-byte header: `text_offset` at 8, `image_size` at 16
/// and the magic "RSC\x05" at 0x38.
fn image_header(k: &[u8]) -> Option<(u64, u64)> {
    (k.len() >= 64 && &k[0x38..0x3c] == b"RSC\x05").then(|| (u64_at(k, 8), u64_at(k, 16)))
}

/// Put the firmware, kernel, initial RAM disk and device tree in RAM and set the registers.
pub fn load(cpu: &mut Cpu, img: &BootImage) -> Result<Layout, String> {
    let ram = cpu.ram_size();
    if ram < 8 << 20 {
        return Err(format!("booting needs at least 8M of RAM (this machine has {})", crate::util::format_bytes(ram)));
    }
    let ram_end = RAM_BASE + ram;

    // firmware at the start of RAM
    let fw_end = if crate::elf::is_elf(img.firmware) {
        let elf = crate::elf::parse(img.firmware).map_err(|e| format!("firmware: {e}"))?;
        cpu.load_elf(img.firmware).map_err(|e| format!("firmware: {e}"))?;
        elf.segments.iter().map(|s| s.paddr + s.memsz as u64).max().unwrap_or(RAM_BASE)
    } else {
        cpu.load_at(RAM_BASE, img.firmware).map_err(|e| format!("firmware: {e}"))?;
        RAM_BASE + img.firmware.len() as u64
    };

    // the kernel
    let (kernel_addr, kernel_entry, kernel_end) = if crate::elf::is_elf(img.kernel) {
        let elf = crate::elf::parse(img.kernel).map_err(|e| format!("kernel: {e}"))?;
        cpu.load_elf(img.kernel).map_err(|e| format!("kernel: {e}"))?;
        let lo = elf.segments.iter().map(|s| s.paddr).min().unwrap_or(elf.entry);
        let hi = elf.segments.iter().map(|s| s.paddr + s.memsz as u64).max().unwrap_or(elf.entry);
        (lo, elf.entry, hi)
    } else {
        let (offset, size) = image_header(img.kernel).unwrap_or((DEFAULT_KERNEL_OFFSET, 0));
        let addr = RAM_BASE + offset;
        cpu.load_at(addr, img.kernel).map_err(|e| format!("kernel: {e}"))?;
        (addr, addr, addr + (img.kernel.len() as u64).max(size))
    };
    if kernel_addr < fw_end {
        return Err(format!("the kernel at {kernel_addr:#x} overlaps the firmware, which ends at {fw_end:#x}"));
    }

    // the initial RAM disk: halfway up RAM like QEMU, or right after the kernel if that is later
    let initrd = match img.initrd {
        None => None,
        Some(data) => {
            let start = align_up(kernel_end.max(kernel_addr + (ram / 2).min(128 << 20)), 4096);
            cpu.load_at(start, data).map_err(|e| format!("initrd: {e}"))?;
            Some((start, start + data.len() as u64))
        }
    };

    // the device tree near the top of RAM, with room after it: OpenSBI adds to it in place
    let dtb = machine_dtb(&DtbConfig { ram, bootargs: img.bootargs.to_string(), initrd });
    let dtb_len = dtb.len() as u64;
    let info = ram_end - 4096;
    let dtb_addr = align_down(ram_end - 0x1_0000 - dtb_len, MIB2);
    let floor = initrd.map_or(kernel_end, |(_, end)| end).max(kernel_end);
    if dtb_addr < floor {
        return Err(format!("not enough RAM: the kernel and initrd end at {floor:#x} and the device tree would be at {dtb_addr:#x}; give more with --ram"));
    }
    cpu.load_at(dtb_addr, &dtb)?;

    let mut words = Vec::new();
    for w in [INFO_MAGIC, INFO_VERSION, kernel_entry, MODE_S, 0 /* options */, 0 /* boot hart */] {
        words.extend_from_slice(&w.to_le_bytes());
    }
    cpu.load_at(info, &words)?;

    cpu.pc = RAM_BASE;
    cpu.regs[10] = 0;
    cpu.regs[11] = dtb_addr;
    cpu.regs[12] = info;
    Ok(Layout { kernel_addr, kernel_entry, initrd, dtb: dtb_addr, dtb_len, info })
}
