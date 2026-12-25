//! Pebble: a simple 64-bit virtual computer. A RISC-V (RV64IMAC, Sv39) CPU with a console,
//! keyboard, timer, disk, sound and display. [`tui`] is the full-screen terminal interface (the only
//! part that uses a dependency); everything else is the standard library alone.

pub mod alsa;
pub mod audio;
pub mod bus;
pub mod cpu;
pub mod disasm;
pub mod disk;
pub mod elf;
pub mod fs;
pub mod fs1;
pub mod platform;
pub mod rvc;
pub mod term;
pub mod tui;
pub mod util;
