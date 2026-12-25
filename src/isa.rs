//! Instruction set: opcodes, encoding, decoding and textual formatting.
//!
//! Encoding (little-endian, 1..=10 bytes):
//!
//! ```text
//! byte 0   [ op:6 | sz:2 ]       sz = immediate width: 0=8, 1=16, 2=32, 3=64 bits
//! byte 1   [ rd:4 | rs:4 ]       only for forms with registers
//! bytes 2+ immediate (signed, sign-extended)  only for forms with an immediate
//! ```

use std::collections::HashMap;

/// Operand layout of an instruction.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Form {
    /// No operands.
    None,
    /// One register (stored in the `rd` nibble).
    R,
    /// Two registers.
    RR,
    /// Register and immediate.
    RI,
    /// Load: `rd` = data register, `rs` = base register, immediate offset.
    Ld,
    /// Store: `rd` = value register, `rs` = base register, immediate offset.
    St,
    /// PC-relative branch (offset from the end of the instruction).
    J,
    /// Immediate only (no registers).
    I,
}

impl Form {
    pub fn has_regs(self) -> bool {
        matches!(self, Form::R | Form::RR | Form::RI | Form::Ld | Form::St)
    }
    pub fn has_imm(self) -> bool {
        matches!(self, Form::RI | Form::Ld | Form::St | Form::J | Form::I)
    }
}

macro_rules! ops {
    ($( $name:ident = $code:literal, $mn:literal, $form:ident; )*) => {
        #[derive(Clone, Copy, PartialEq, Eq, Debug)]
        #[repr(u8)]
        pub enum Op { $( $name = $code, )* }

        impl Op {
            pub const ALL: &'static [Op] = &[ $( Op::$name, )* ];
            pub fn from_code(c: u8) -> Option<Op> {
                match c { $( $code => Some(Op::$name), )* _ => None }
            }
            pub fn mnemonic(self) -> &'static str {
                match self { $( Op::$name => $mn, )* }
            }
            pub fn form(self) -> Form {
                match self { $( Op::$name => Form::$form, )* }
            }
        }
    };
}

ops! {
    Nop     = 0,  "nop",     None;
    Halt    = 1,  "halt",    None;
    Ret     = 2,  "ret",     None;
    Iret    = 3,  "iret",    None;
    Ei      = 4,  "ei",      None;
    Di      = 5,  "di",      None;
    Wfi     = 6,  "wfi",     None;

    Push    = 8,  "push",    R;
    Pop     = 9,  "pop",     R;
    Not     = 10, "not",     R;
    Ramsize = 11, "ramsize", R;
    Time    = 12, "time",    R;
    Timems  = 13, "timems",  R;
    Pit     = 14, "pit",     R;
    Jr      = 16, "jr",      R;
    Callr   = 17, "callr",   R;

    Mov     = 18, "mov",     RR;
    Add     = 19, "add",     RR;
    Sub     = 20, "sub",     RR;
    Mul     = 21, "mul",     RR;
    Divu    = 22, "divu",    RR;
    Divs    = 23, "divs",    RR;
    Remu    = 24, "remu",    RR;
    Rems    = 25, "rems",    RR;
    And     = 26, "and",     RR;
    Or      = 27, "or",      RR;
    Xor     = 28, "xor",     RR;
    Shl     = 29, "shl",     RR;
    Shr     = 30, "shr",     RR;
    Sar     = 31, "sar",     RR;
    Cmp     = 32, "cmp",     RR;

    Li      = 33, "li",      RI;
    Addi    = 34, "addi",    RI;
    Andi    = 35, "andi",    RI;
    Ori     = 36, "ori",     RI;
    Xori    = 37, "xori",    RI;
    Shli    = 38, "shli",    RI;
    Shri    = 39, "shri",    RI;
    Sari    = 40, "sari",    RI;
    Cmpi    = 41, "cmpi",    RI;

    Ld8     = 42, "ld8",     Ld;
    Ld16    = 43, "ld16",    Ld;
    Ld32    = 44, "ld32",    Ld;
    Ld64    = 45, "ld64",    Ld;
    St8     = 46, "st8",     St;
    St16    = 47, "st16",    St;
    St32    = 48, "st32",    St;
    St64    = 49, "st64",    St;

    Jmp     = 50, "jmp",     J;
    Beq     = 51, "beq",     J;
    Bne     = 52, "bne",     J;
    Blt     = 53, "blt",     J;
    Bge     = 54, "bge",     J;
    Bltu    = 55, "bltu",    J;
    Bgeu    = 56, "bgeu",    J;
    Call    = 57, "call",    J;

    Trap    = 58, "trap",    I;
}

/// Programs are loaded at this address and execution starts here. The bytes below it
/// are reserved (zeroed) and not touched by the loader.
pub const LOAD_ADDR: u64 = 256;

// ---- Interrupt, fault and trap vectors ----
//
// The vector table lives at address 0 in the reserved area: one 64-bit handler address
// per vector, at address 8 * vector. A zero entry means "no handler installed".
//
// On entry to a handler the CPU pushes `pc` then `flags`, so [sp] = flags and [sp+8] = pc,
// clears the interrupt-enable flag and jumps to the handler. `iret` pops both. For faults
// the saved pc is the faulting instruction (it is retried unless the handler edits [sp+8]);
// for PIT interrupts and traps it is the next instruction.
//
// The CPU also writes FAULT_ARG_ADDR (cause-specific value) and FAULT_VEC_ADDR (vector).

pub const VEC_PIT: usize = 0;
/// Illegal instruction. Argument: the offending opcode byte.
pub const VEC_ILLEGAL: usize = 1;
/// Out-of-range memory access or instruction fetch. Argument: the address.
pub const VEC_MEMORY: usize = 2;
/// Division or remainder by zero.
pub const VEC_DIVIDE: usize = 3;
/// Keyboard interrupt (level-triggered, enabled by `KBD_CTRL`).
pub const VEC_KBD: usize = 4;
/// First trap vector: `trap n` uses vector `VEC_TRAP0 + n`. Argument: n.
pub const VEC_TRAP0: usize = 8;
pub const NUM_TRAPS: usize = 8;
pub const NUM_VECTORS: usize = 16;
pub const FAULT_ARG_ADDR: u64 = 0x80;
pub const FAULT_VEC_ADDR: u64 = 0x88;

pub fn vector_name(v: usize) -> String {
    match v {
        VEC_PIT => "pit".to_string(),
        VEC_ILLEGAL => "illegal instruction".to_string(),
        VEC_MEMORY => "memory fault".to_string(),
        VEC_DIVIDE => "divide error".to_string(),
        VEC_KBD => "keyboard".to_string(),
        v if (VEC_TRAP0..VEC_TRAP0 + NUM_TRAPS).contains(&v) => format!("trap {}", v - VEC_TRAP0),
        v => format!("vector {v}"),
    }
}

// ---- Memory-mapped devices ----
//
// Device registers live in the reserved area, just after the vector table and fault info,
// so they are reachable with a short offset from r0 (e.g. `st8 [r0 + CON_OUT], r2`) and never
// overlap RAM whatever its size. Each register is an 8-byte slot: access it at the start of
// the slot with any width (1, 2, 4 or 8 bytes). Anything else inside the window is a memory
// fault. Reading a write-only register gives 0; writing a read-only or unused one is ignored.

pub const MMIO_BASE: u64 = 0x90;
pub const MMIO_END: u64 = 0x100;
/// Write: print the low byte as a character.
pub const CON_OUT: u64 = 0x90;
/// Write: print the value as a signed decimal number.
pub const CON_DEC: u64 = 0x98;
/// Write: print the value as an unsigned decimal number.
pub const CON_UDEC: u64 = 0xA0;
/// Write: print the value as hex with a 0x prefix.
pub const CON_HEX: u64 = 0xA8;
/// Read: keyboard status, `KBD_READY` | `KBD_EOF`.
pub const KBD_STATUS: u64 = 0xB0;
/// Read: take the next key (0 if none is waiting; check `KBD_STATUS` first).
pub const KBD_DATA: u64 = 0xB8;
/// Write: stop the machine with the written value as the exit code.
pub const SYS_EXIT: u64 = 0xC0;
/// Read/write: keyboard control. Bit 0 `KBD_IRQ_EN` enables the keyboard interrupt.
pub const KBD_CTRL: u64 = 0xD0;
/// Read/write: RAM address of the framebuffer's pixel data (see `FB_CTRL`).
pub const FB_BASE: u64 = 0xD8;
/// Read/write: framebuffer width in pixels (1..=`FB_MAX_DIM`).
pub const FB_WIDTH: u64 = 0xE0;
/// Read/write: framebuffer height in pixels (1..=`FB_MAX_DIM`).
pub const FB_HEIGHT: u64 = 0xE8;
/// Read/write: framebuffer control. Bit 0 `FB_ENABLE` turns the display on.
pub const FB_CTRL: u64 = 0xF0;
/// `FB_CTRL` bit 0: show the framebuffer. Pixels are 32-bit little-endian `0x00RRGGBB`, row by
/// row from the top left, with no padding between rows. The display reads RAM directly, so
/// the guest just stores pixels; there is no flip or vsync.
pub const FB_ENABLE: u64 = 1;
/// Largest framebuffer width or height.
pub const FB_MAX_DIM: u64 = 512;

// ---- Disk ----
//
// The disk is driven by one register and a command block in RAM. Fill in a block of six 64-bit
// words, then store its RAM address to `DISK_CMD`. The command runs to completion before the
// store finishes (there is no interrupt or busy state), and the result is written back into the
// block. Loading `DISK_CMD` gives the status of the last command (0 before any).
//
//   +0  DISK_D_OP        in:  DISK_INFO, DISK_READ or DISK_WRITE
//   +8  DISK_D_SECTOR    in:  first sector
//   +16 DISK_D_ADDR      in:  RAM address of the buffer (count * 512 bytes)
//   +24 DISK_D_COUNT     in:  number of sectors (0 does nothing: the sector and address are ignored)
//   +32 DISK_D_STATUS    out: DISK_OK or a DISK_E_* error
//   +40 DISK_D_CAPACITY  out: disk size in sectors (0 with no disk attached)
//
// A block that is not entirely inside RAM is a memory fault. Every other problem is reported
// in the status, and a failed command changes neither the disk nor RAM.

/// Write: RAM address of a command block; running it is the effect. Read: last status.
pub const DISK_CMD: u64 = 0xC8;
/// Bytes per sector.
pub const DISK_SECTOR_SIZE: u64 = 512;
/// Size of the command block in bytes.
pub const DISK_BLOCK_SIZE: u64 = 48;
pub const DISK_D_OP: u64 = 0;
pub const DISK_D_SECTOR: u64 = 8;
pub const DISK_D_ADDR: u64 = 16;
pub const DISK_D_COUNT: u64 = 24;
pub const DISK_D_STATUS: u64 = 32;
pub const DISK_D_CAPACITY: u64 = 40;
/// Operation: just report the capacity.
pub const DISK_INFO: u64 = 0;
/// Operation: copy sectors from the disk into RAM.
pub const DISK_READ: u64 = 1;
/// Operation: copy sectors from RAM onto the disk.
pub const DISK_WRITE: u64 = 2;
/// Status: done.
pub const DISK_OK: u64 = 0;
/// Status: no disk is attached (start `vcomp` with `--disk`).
pub const DISK_E_NODISK: u64 = 1;
/// Status: the sectors are not all on the disk.
pub const DISK_E_RANGE: u64 = 2;
/// Status: the buffer is not all inside RAM.
pub const DISK_E_RAM: u64 = 3;
/// Status: unknown operation.
pub const DISK_E_OP: u64 = 4;
/// Status: the host failed to read or write the image.
pub const DISK_E_IO: u64 = 5;

// ---- Sound ----
//
// Four channels, each a ring of 2048 notes (8 KiB), mixed to mono 16-bit samples at 44.1 kHz. Like
// the disk it is driven by one register and a command block in RAM: fill in the block, then store
// its RAM address to `AUDIO_CMD`. The command runs at once; the result is written back into the
// block. Loading `AUDIO_CMD` gives the status of the last command (0 before any).
//
// A note is 4 bytes, little-endian: a 16-bit tone, then a 16-bit duration in samples (1/44100 s;
// 0 is skipped). The low 12 bits of the tone are the frequency in Hz (0 is a rest); bits 12-13
// are reserved (keep them 0); the top two bits pick the instrument.
//
// `AUDIO_PLAY` takes a buffer of up to 32 KiB split into four 8 KiB sections, one per channel,
// and appends each section's first `count` notes to that channel's ring. The device plays each
// ring in order, one note after another, and the channels in parallel. It is all or nothing: if
// any ring lacks room, nothing is queued and the status is `AUDIO_E_FULL`.
//
//   +0   AUDIO_D_OP     in:  AUDIO_INFO, AUDIO_PLAY or AUDIO_STOP
//   +8   AUDIO_D_STATUS out: AUDIO_OK or an AUDIO_E_* error
//   +16  AUDIO_D_ADDR   in:  RAM address of the buffer (AUDIO_PLAY)
//   +24  AUDIO_D_COUNT  in:  4 words: notes to queue from section 0, 1, 2, 3 (AUDIO_PLAY)
//   +56  AUDIO_D_FREE   out: 4 words: free note slots in each ring
//   +88  AUDIO_D_BUSY   out: bit c is set while channel c is sounding or has notes queued
//
// A block that is not entirely inside RAM is a memory fault. Every other problem is reported in
// the status, and a failed command queues nothing.

/// Write: RAM address of a command block; running it is the effect. Read: last status.
pub const AUDIO_CMD: u64 = 0xF8;
/// Samples per second.
pub const AUDIO_SAMPLE_RATE: u64 = 44_100;
pub const AUDIO_CHANNELS: u64 = 4;
/// Bytes per note.
pub const AUDIO_NOTE_SIZE: u64 = 4;
/// Bytes per channel section of the buffer, and per ring.
pub const AUDIO_SECTION_SIZE: u64 = 8192;
/// Notes a ring holds.
pub const AUDIO_RING_NOTES: u64 = 2048;
/// Bytes in a whole buffer: four sections.
pub const AUDIO_BUFFER_SIZE: u64 = 32768;
/// Size of the command block in bytes.
pub const AUDIO_BLOCK_SIZE: u64 = 96;
pub const AUDIO_D_OP: u64 = 0;
pub const AUDIO_D_STATUS: u64 = 8;
pub const AUDIO_D_ADDR: u64 = 16;
pub const AUDIO_D_COUNT: u64 = 24;
pub const AUDIO_D_FREE: u64 = 56;
pub const AUDIO_D_BUSY: u64 = 88;
/// Operation: just report the free space and which channels are busy.
pub const AUDIO_INFO: u64 = 0;
/// Operation: queue notes.
pub const AUDIO_PLAY: u64 = 1;
/// Operation: silence everything and empty all four rings.
pub const AUDIO_STOP: u64 = 2;
/// Status: done.
pub const AUDIO_OK: u64 = 0;
/// Status: unknown operation.
pub const AUDIO_E_OP: u64 = 1;
/// Status: a section holds more than 2048 notes.
pub const AUDIO_E_COUNT: u64 = 2;
/// Status: a section is not all inside RAM.
pub const AUDIO_E_RAM: u64 = 3;
/// Status: a ring has too little room for its notes.
pub const AUDIO_E_FULL: u64 = 4;
/// Tone bits 0-11: the frequency in Hz.
pub const AUDIO_FREQ_MASK: u64 = 0x0FFF;
/// Tone bits 14-15: the instrument.
pub const AUDIO_TRIANGLE: u64 = 0x0000;
pub const AUDIO_SQUARE: u64 = 0x4000;
pub const AUDIO_SAW: u64 = 0x8000;
pub const AUDIO_NOISE: u64 = 0xC000;

/// `KBD_CTRL` bit 0: raise `VEC_KBD` while a key is waiting or the input has closed.
pub const KBD_IRQ_EN: u64 = 1;
/// `KBD_STATUS` bit 0: a key is waiting.
pub const KBD_READY: u64 = 1;
/// `KBD_STATUS` bit 1: input is closed and every key has been read.
pub const KBD_EOF: u64 = 2;

/// Longest possible instruction in bytes (op + regs + 64-bit immediate).
pub const MAX_LEN: usize = 10;

/// A decoded instruction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Instr {
    pub op: Op,
    pub rd: u8,
    pub rs: u8,
    /// Sign-extended immediate (0 when the form has none).
    pub imm: i64,
    /// Encoded length in bytes.
    pub len: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodeError {
    /// The first byte does not encode a valid instruction.
    Illegal(u8),
    /// The instruction runs past the end of the available bytes.
    Truncated,
}

/// Smallest size code (0..=3) whose signed range contains `v`.
pub fn fit_size(v: i64) -> u8 {
    if i8::try_from(v).is_ok() {
        0
    } else if i16::try_from(v).is_ok() {
        1
    } else if i32::try_from(v).is_ok() {
        2
    } else {
        3
    }
}

/// Encoded length for a form with the given immediate size code.
pub fn encoded_len(form: Form, sz: u8) -> u64 {
    1 + form.has_regs() as u64 + if form.has_imm() { 1u64 << sz } else { 0 }
}

/// Append the encoding of an instruction. `sz` is ignored for forms without an immediate.
pub fn encode_into(out: &mut Vec<u8>, op: Op, rd: u8, rs: u8, imm: i64, sz: u8) {
    let form = op.form();
    let sz = if form.has_imm() { sz } else { 0 };
    out.push(((op as u8) << 2) | sz);
    if form.has_regs() {
        out.push(((rd & 15) << 4) | (rs & 15));
    }
    if form.has_imm() {
        out.extend_from_slice(&imm.to_le_bytes()[..1usize << sz]);
    }
}

/// Decode one instruction from the start of `bytes`.
pub fn decode(bytes: &[u8]) -> Result<Instr, DecodeError> {
    let b0 = *bytes.first().ok_or(DecodeError::Truncated)?;
    let op = Op::from_code(b0 >> 2).ok_or(DecodeError::Illegal(b0))?;
    let sz = b0 & 3;
    let form = op.form();
    if !form.has_imm() && sz != 0 {
        return Err(DecodeError::Illegal(b0));
    }
    let mut i = 1usize;
    let (mut rd, mut rs) = (0u8, 0u8);
    if form.has_regs() {
        let b = *bytes.get(1).ok_or(DecodeError::Truncated)?;
        rd = b >> 4;
        rs = b & 15;
        if form == Form::R && rs != 0 {
            return Err(DecodeError::Illegal(b0));
        }
        i = 2;
    }
    let mut imm = 0i64;
    if form.has_imm() {
        let n = 1usize << sz;
        let s = bytes.get(i..i + n).ok_or(DecodeError::Truncated)?;
        let mut buf = [0u8; 8];
        buf[..n].copy_from_slice(s);
        let shift = 64 - 8 * (n as u32);
        imm = ((u64::from_le_bytes(buf) << shift) as i64) >> shift;
        i += n;
    }
    Ok(Instr { op, rd, rs, imm, len: i as u8 })
}

pub fn reg_name(r: u8) -> String {
    match r {
        14 => "sp".to_string(),
        15 => "lr".to_string(),
        n => format!("r{n}"),
    }
}

fn fmt_imm(v: i64) -> String {
    if (-256..=255).contains(&v) {
        v.to_string()
    } else if v >= 0 {
        format!("{:#x}", v)
    } else {
        format!("-{:#x}", v.unsigned_abs())
    }
}

/// Memory offsets: decimal when small, hex otherwise (device and table addresses read better).
fn fmt_offset(v: u64) -> String {
    if v < 16 {
        v.to_string()
    } else {
        format!("{v:#x}")
    }
}

fn fmt_mem(base: u8, imm: i64) -> String {
    let b = reg_name(base);
    match imm {
        0 => format!("[{b}]"),
        i if i > 0 => format!("[{b} + {}]", fmt_offset(i as u64)),
        i => format!("[{b} - {}]", fmt_offset(i.unsigned_abs())),
    }
}

impl Instr {
    /// Absolute branch target when this is a `J`-form instruction located at `pc`.
    pub fn branch_target(&self, pc: u64) -> u64 {
        pc.wrapping_add(self.len as u64).wrapping_add(self.imm as u64)
    }

    /// Assembly text. `syms` maps addresses to names for branch targets (display only).
    pub fn to_asm(&self, pc: u64, syms: Option<&HashMap<u64, String>>) -> String {
        let mn = self.op.mnemonic();
        match self.op.form() {
            Form::None => mn.to_string(),
            Form::R => format!("{mn} {}", reg_name(self.rd)),
            Form::RR => format!("{mn} {}, {}", reg_name(self.rd), reg_name(self.rs)),
            Form::RI => format!("{mn} {}, {}", reg_name(self.rd), fmt_imm(self.imm)),
            Form::Ld => format!("{mn} {}, {}", reg_name(self.rd), fmt_mem(self.rs, self.imm)),
            Form::St => format!("{mn} {}, {}", fmt_mem(self.rs, self.imm), reg_name(self.rd)),
            Form::I => format!("{mn} {}", fmt_imm(self.imm)),
            Form::J => {
                let t = self.branch_target(pc);
                match syms.and_then(|s| s.get(&t)) {
                    Some(name) => format!("{mn} {t:#x} <{name}>"),
                    None => format!("{mn} {t:#x}"),
                }
            }
        }
    }
}
