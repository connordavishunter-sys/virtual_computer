//! Linear-sweep disassembler.

use crate::isa::decode;
use std::collections::HashMap;

/// One disassembled line.
pub struct Line {
    pub addr: u64,
    pub len: usize,
    pub text: String,
}

/// Disassemble `bytes`, which live at address `base`. Undecodable bytes become `.byte`.
pub fn disassemble(bytes: &[u8], base: u64, syms: Option<&HashMap<u64, String>>) -> Vec<Line> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        let addr = base.wrapping_add(i as u64);
        match decode(&bytes[i..]) {
            Ok(ins) => {
                out.push(Line { addr, len: ins.len as usize, text: ins.to_asm(addr, syms) });
                i += ins.len as usize;
            }
            Err(_) => {
                out.push(Line { addr, len: 1, text: format!(".byte {:#04x}", bytes[i]) });
                i += 1;
            }
        }
    }
    out
}
