//! The C extension (RV64C without the floating-point forms): 16-bit instructions, each of which
//! means exactly one 32-bit instruction. [`expand`] turns one into the other, so the rest of the
//! CPU, and the disassembler, only know the 32-bit encodings.
//!
//! The floating-point loads and stores (`c.fld`, `c.fsd`, `c.fldsp`, `c.fsdsp`) are illegal, as the
//! machine has no F or D, and so are the reserved encodings: the all-zero halfword, `c.addi4spn`
//! with a zero immediate, `c.lwsp`/`c.ldsp`/`c.addiw` with `rd = x0`, `c.addi16sp`/`c.lui` with a
//! zero immediate, `c.jr` with `rs1 = x0`, and the reserved arithmetic forms. Hints (such as
//! `c.li x0, imm`) run as the instruction they expand to, which does nothing.

/// Is this the first halfword of a 32-bit instruction (rather than a compressed one)?
pub fn is_wide(half: u16) -> bool {
    half & 3 == 3
}

fn bits(h: u32, hi: u32, lo: u32) -> u32 {
    (h >> lo) & ((1 << (hi - lo + 1)) - 1)
}

/// Sign-extend the low `n` bits of `v`.
fn sext(v: u32, n: u32) -> u32 {
    (((v << (32 - n)) as i32) >> (32 - n)) as u32
}

/// A register named by a 3-bit field: x8..x15.
fn rp(h: u32, lo: u32) -> u32 {
    8 + bits(h, lo + 2, lo)
}

fn i_type(op: u32, rd: u32, f3: u32, rs1: u32, imm: u32) -> u32 {
    (imm & 0xFFF) << 20 | rs1 << 15 | f3 << 12 | rd << 7 | op
}

fn r_type(op: u32, rd: u32, f3: u32, rs1: u32, rs2: u32, f7: u32) -> u32 {
    f7 << 25 | rs2 << 20 | rs1 << 15 | f3 << 12 | rd << 7 | op
}

fn s_type(f3: u32, rs1: u32, rs2: u32, imm: u32) -> u32 {
    (imm >> 5 & 0x7F) << 25 | rs2 << 20 | rs1 << 15 | f3 << 12 | (imm & 31) << 7 | 0x23
}

fn b_type(f3: u32, rs1: u32, rs2: u32, imm: u32) -> u32 {
    (imm >> 12 & 1) << 31 | (imm >> 5 & 0x3F) << 25 | rs2 << 20 | rs1 << 15 | f3 << 12 | (imm >> 1 & 0xF) << 8 | (imm >> 11 & 1) << 7 | 0x63
}

fn jal(rd: u32, imm: u32) -> u32 {
    (imm >> 20 & 1) << 31 | (imm >> 1 & 0x3FF) << 21 | (imm >> 11 & 1) << 20 | (imm >> 12 & 0xFF) << 12 | rd << 7 | 0x6F
}

const LOAD: u32 = 0x03;
const OP_IMM: u32 = 0x13;
const OP_IMM_32: u32 = 0x1B;
const OP: u32 = 0x33;
const OP_32: u32 = 0x3B;
const JALR: u32 = 0x67;

/// The 32-bit instruction a compressed one stands for, or None if it is illegal here.
pub fn expand(half: u16) -> Option<u32> {
    let h = half as u32;
    let rd = bits(h, 11, 7); // full-width rd/rs1 of the CI and CR forms
    let rs2 = bits(h, 6, 2);
    // the 6-bit immediate that CI instructions share: imm[5] = bit 12, imm[4:0] = bits 6:2
    let imm6 = bits(h, 12, 12) << 5 | bits(h, 6, 2);
    match (h & 3, bits(h, 15, 13)) {
        // ---- quadrant 0
        (0, 0) => {
            // c.addi4spn: nzuimm[5:4|9:6|2|3]
            let imm = bits(h, 12, 11) << 4 | bits(h, 10, 7) << 6 | bits(h, 6, 6) << 2 | bits(h, 5, 5) << 3;
            (imm != 0).then(|| i_type(OP_IMM, rp(h, 2), 0, 2, imm))
        }
        (0, 2) => {
            // c.lw
            let imm = bits(h, 5, 5) << 6 | bits(h, 12, 10) << 3 | bits(h, 6, 6) << 2;
            Some(i_type(LOAD, rp(h, 2), 2, rp(h, 7), imm))
        }
        (0, 3) => {
            // c.ld
            let imm = bits(h, 6, 5) << 6 | bits(h, 12, 10) << 3;
            Some(i_type(LOAD, rp(h, 2), 3, rp(h, 7), imm))
        }
        (0, 6) => {
            // c.sw
            let imm = bits(h, 5, 5) << 6 | bits(h, 12, 10) << 3 | bits(h, 6, 6) << 2;
            Some(s_type(2, rp(h, 7), rp(h, 2), imm))
        }
        (0, 7) => {
            // c.sd
            let imm = bits(h, 6, 5) << 6 | bits(h, 12, 10) << 3;
            Some(s_type(3, rp(h, 7), rp(h, 2), imm))
        }
        (0, _) => None, // c.fld, c.fsd and the reserved slot
        // ---- quadrant 1
        (1, 0) => Some(i_type(OP_IMM, rd, 0, rd, sext(imm6, 6))), // c.addi, c.nop
        (1, 1) => (rd != 0).then(|| i_type(OP_IMM_32, rd, 0, rd, sext(imm6, 6))), // c.addiw
        (1, 2) => Some(i_type(OP_IMM, rd, 0, 0, sext(imm6, 6))), // c.li
        (1, 3) => {
            if rd == 2 {
                // c.addi16sp: nzimm[9|4|6|8:7|5]
                let imm = bits(h, 12, 12) << 9 | bits(h, 4, 3) << 7 | bits(h, 5, 5) << 6 | bits(h, 2, 2) << 5 | bits(h, 6, 6) << 4;
                (imm != 0).then(|| i_type(OP_IMM, 2, 0, 2, sext(imm, 10)))
            } else {
                // c.lui: nzimm[17|16:12]
                let imm = bits(h, 12, 12) << 17 | bits(h, 6, 2) << 12;
                (imm != 0).then(|| sext(imm, 18) & 0xFFFF_F000 | rd << 7 | 0x37)
            }
        }
        (1, 4) => {
            let r = rp(h, 7);
            match bits(h, 11, 10) {
                0 => Some(i_type(OP_IMM, r, 5, r, imm6)),               // c.srli (shamt 0 is a hint)
                1 => Some(i_type(OP_IMM, r, 5, r, imm6 | 0x400)),       // c.srai
                2 => Some(i_type(OP_IMM, r, 7, r, sext(imm6, 6))),      // c.andi
                _ => {
                    let s = rp(h, 2);
                    match (bits(h, 12, 12), bits(h, 6, 5)) {
                        (0, 0) => Some(r_type(OP, r, 0, r, s, 0x20)), // c.sub
                        (0, 1) => Some(r_type(OP, r, 4, r, s, 0)),    // c.xor
                        (0, 2) => Some(r_type(OP, r, 6, r, s, 0)),    // c.or
                        (0, 3) => Some(r_type(OP, r, 7, r, s, 0)),    // c.and
                        (1, 0) => Some(r_type(OP_32, r, 0, r, s, 0x20)), // c.subw
                        (1, 1) => Some(r_type(OP_32, r, 0, r, s, 0)), // c.addw
                        _ => None,
                    }
                }
            }
        }
        (1, 5) => {
            // c.j: imm[11|4|9:8|10|6|7|3:1|5]
            let imm = bits(h, 12, 12) << 11
                | bits(h, 11, 11) << 4
                | bits(h, 10, 9) << 8
                | bits(h, 8, 8) << 10
                | bits(h, 7, 7) << 6
                | bits(h, 6, 6) << 7
                | bits(h, 5, 3) << 1
                | bits(h, 2, 2) << 5;
            Some(jal(0, sext(imm, 12)))
        }
        (1, 6) | (1, 7) => {
            // c.beqz, c.bnez: imm[8|4:3|7:6|2:1|5]
            let imm = bits(h, 12, 12) << 8 | bits(h, 11, 10) << 3 | bits(h, 6, 5) << 6 | bits(h, 4, 3) << 1 | bits(h, 2, 2) << 5;
            Some(b_type(bits(h, 15, 13) - 6, rp(h, 7), 0, sext(imm, 9)))
        }
        // ---- quadrant 2
        (2, 0) => Some(i_type(OP_IMM, rd, 1, rd, imm6)), // c.slli
        (2, 2) => {
            // c.lwsp: imm[5|4:2|7:6]
            let imm = bits(h, 12, 12) << 5 | bits(h, 6, 4) << 2 | bits(h, 3, 2) << 6;
            (rd != 0).then(|| i_type(LOAD, rd, 2, 2, imm))
        }
        (2, 3) => {
            // c.ldsp: imm[5|4:3|8:6]
            let imm = bits(h, 12, 12) << 5 | bits(h, 6, 5) << 3 | bits(h, 4, 2) << 6;
            (rd != 0).then(|| i_type(LOAD, rd, 3, 2, imm))
        }
        (2, 4) => match (bits(h, 12, 12), rs2) {
            (0, 0) => (rd != 0).then(|| i_type(JALR, 0, 0, rd, 0)), // c.jr
            (0, _) => Some(r_type(OP, rd, 0, 0, rs2, 0)),           // c.mv
            (_, 0) if rd == 0 => Some(0x0010_0073),                 // c.ebreak
            (_, 0) => Some(i_type(JALR, 1, 0, rd, 0)),              // c.jalr
            (_, _) => Some(r_type(OP, rd, 0, rd, rs2, 0)),          // c.add
        },
        (2, 6) => {
            // c.swsp: imm[5:2|7:6]
            let imm = bits(h, 12, 9) << 2 | bits(h, 8, 7) << 6;
            Some(s_type(2, 2, rs2, imm))
        }
        (2, 7) => {
            // c.sdsp: imm[5:3|8:6]
            let imm = bits(h, 12, 10) << 3 | bits(h, 9, 7) << 6;
            Some(s_type(3, 2, rs2, imm))
        }
        _ => None, // c.fldsp, c.fsdsp, reserved
    }
}
