//! Pebble: a simple 64-bit virtual computer. A RISC-V (RV64IMAC, Sv39) CPU with a console,
//! serial console, keyboard, timer, disk, sound and display, and the firmware loader and device tree that boot a kernel on it. [`tui`] is the full-screen terminal interface (the only
//! part that uses a dependency); everything else is the standard library alone.

pub mod alsa;
pub mod audio;
pub mod boot;
pub mod bus;
pub mod cpu;
pub mod disasm;
pub mod disk;
pub mod elf;
pub mod fdt;
pub mod fs;
pub mod fs1;
pub mod platform;
pub mod rvc;
pub mod term;
pub mod tui;
pub mod uart;
pub mod util;
pub mod virtio;
