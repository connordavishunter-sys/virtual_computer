//! A disassembler for the instructions the CPU runs (RV64IMAC, Zicsr and the privileged ones).

pub const REG_NAMES: [&str; 32] = [
    "zero", "ra", "sp", "gp", "tp", "t0", "t1", "t2", "s0", "s1", "a0", "a1", "a2", "a3", "a4", "a5", "a6", "a7", "s2",
    "s3", "s4", "s5", "s6", "s7", "s8", "s9", "s10", "s11", "t3", "t4", "t5", "t6",
];

pub fn reg_name(r: usize) -> &'static str {
    REG_NAMES[r & 31]
}

/// The name of a CSR, or its number in hex.
pub fn csr_name(addr: u32) -> String {
    match addr {
        0x100 => "sstatus",
        0x104 => "sie",
        0x105 => "stvec",
        0x106 => "scounteren",
        0x140 => "sscratch",
        0x141 => "sepc",
        0x142 => "scause",
        0x143 => "stval",
        0x144 => "sip",
        0x180 => "satp",
        0x300 => "mstatus",
        0x301 => "misa",
        0x302 => "medeleg",
        0x303 => "mideleg",
        0x304 => "mie",
        0x305 => "mtvec",
        0x306 => "mcounteren",
        0x340 => "mscratch",
        0x341 => "mepc",
        0x342 => "mcause",
        0x343 => "mtval",
        0x344 => "mip",
        0xB00 => "mcycle",
        0xB02 => "minstret",
        0xC00 => "cycle",
        0xC01 => "time",
        0xC02 => "instret",
        0xF11 => "mvendorid",
        0xF12 => "marchid",
        0xF13 => "mimpid",
        0xF14 => "mhartid",
        _ => return format!("{addr:#x}"),
    }
    .to_string()
}

/// Length in bytes of the instruction whose first halfword is `half`.
pub fn inst_len(half: u16) -> usize {
    if crate::rvc::is_wide(half) {
        4
    } else {
        2
    }
}

/// One instruction as text. `pc` is only used to show branch and jump targets. A compressed
/// instruction (anything whose low two bits are not both set, in the low 16 bits of `inst`) is
/// shown as the 32-bit instruction it stands for.
pub fn disassemble(inst: u32, pc: u64) -> String {
    if !crate::rvc::is_wide(inst as u16) {
        return match crate::rvc::expand(inst as u16) {
            Some(w) => disassemble(w, pc),
            None => format!(".short {:#06x}", inst & 0xFFFF),
        };
    }
    let r = |n: u32| reg_name(n as usize);
    let rd = (inst >> 7) & 31;
    let f3 = (inst >> 12) & 7;
    let rs1 = (inst >> 15) & 31;
    let rs2 = (inst >> 20) & 31;
    let f7 = inst >> 25;
    let imm_i = (inst as i32) >> 20;
    let imm_s = ((inst as i32) >> 25 << 5) | ((inst >> 7) & 31) as i32;
    let imm_b = (((inst as i32) >> 31) << 12) | (((inst >> 7) & 1) << 11) as i32 | (((inst >> 25) & 0x3F) << 5) as i32 | (((inst >> 8) & 0xF) << 1) as i32;
    let imm_j = (((inst as i32) >> 31) << 20)
        | (((inst >> 12) & 0xFF) << 12) as i32
        | (((inst >> 20) & 1) << 11) as i32
        | (((inst >> 21) & 0x3FF) << 1) as i32;
    let bad = || format!(".word {inst:#010x}");
    match inst & 0x7F {
        0x37 => format!("lui {}, {:#x}", r(rd), inst >> 12),
        0x17 => format!("auipc {}, {:#x}", r(rd), inst >> 12),
        0x6F => {
            let t = pc.wrapping_add(imm_j as i64 as u64);
            if rd == 0 { format!("j {t:#x}") } else { format!("jal {}, {t:#x}", r(rd)) }
        }
        0x67 if f3 == 0 => {
            if rd == 0 && rs1 == 1 && imm_i == 0 {
                "ret".to_string()
            } else if rd == 0 && imm_i == 0 {
                format!("jr {}", r(rs1))
            } else {
                format!("jalr {}, {imm_i}({})", r(rd), r(rs1))
            }
        }
        0x63 => {
            let m = ["beq", "bne", "", "", "blt", "bge", "bltu", "bgeu"][f3 as usize];
            if m.is_empty() {
                return bad();
            }
            format!("{m} {}, {}, {:#x}", r(rs1), r(rs2), pc.wrapping_add(imm_b as i64 as u64))
        }
        0x03 => {
            let m = ["lb", "lh", "lw", "ld", "lbu", "lhu", "lwu", ""][f3 as usize];
            if m.is_empty() {
                return bad();
            }
            format!("{m} {}, {imm_i}({})", r(rd), r(rs1))
        }
        0x23 => {
            let m = ["sb", "sh", "sw", "sd"].get(f3 as usize).copied().unwrap_or("");
            if m.is_empty() {
                return bad();
            }
            format!("{m} {}, {imm_s}({})", r(rs2), r(rs1))
        }
        0x13 => {
            let sh = (inst >> 20) & 63;
            match f3 {
                0 if rs1 == 0 => format!("li {}, {imm_i}", r(rd)),
                0 if imm_i == 0 => format!("mv {}, {}", r(rd), r(rs1)),
                0 => format!("addi {}, {}, {imm_i}", r(rd), r(rs1)),
                1 if inst >> 26 == 0 => format!("slli {}, {}, {sh}", r(rd), r(rs1)),
                2 => format!("slti {}, {}, {imm_i}", r(rd), r(rs1)),
                3 => format!("sltiu {}, {}, {imm_i}", r(rd), r(rs1)),
                4 => format!("xori {}, {}, {imm_i}", r(rd), r(rs1)),
                5 if inst >> 26 == 0 => format!("srli {}, {}, {sh}", r(rd), r(rs1)),
                5 if inst >> 26 == 0x10 => format!("srai {}, {}, {sh}", r(rd), r(rs1)),
                6 => format!("ori {}, {}, {imm_i}", r(rd), r(rs1)),
                7 => format!("andi {}, {}, {imm_i}", r(rd), r(rs1)),
                _ => bad(),
            }
        }
        0x1B => {
            let sh = (inst >> 20) & 31;
            match (f3, f7) {
                (0, _) => format!("addiw {}, {}, {imm_i}", r(rd), r(rs1)),
                (1, 0) => format!("slliw {}, {}, {sh}", r(rd), r(rs1)),
                (5, 0) => format!("srliw {}, {}, {sh}", r(rd), r(rs1)),
                (5, 0x20) => format!("sraiw {}, {}, {sh}", r(rd), r(rs1)),
                _ => bad(),
            }
        }
        0x33 | 0x3B => {
            let w = if inst & 0x7F == 0x3B { "w" } else { "" };
            let m = match (f7, f3) {
                (0, 0) => "add",
                (0x20, 0) => "sub",
                (0, 1) => "sll",
                (0, 2) => "slt",
                (0, 3) => "sltu",
                (0, 4) => "xor",
                (0, 5) => "srl",
                (0x20, 5) => "sra",
                (0, 6) => "or",
                (0, 7) => "and",
                (1, 0) => "mul",
                (1, 1) => "mulh",
                (1, 2) => "mulhsu",
                (1, 3) => "mulhu",
                (1, 4) => "div",
                (1, 5) => "divu",
                (1, 6) => "rem",
                (1, 7) => "remu",
                _ => return bad(),
            };
            format!("{m}{w} {}, {}, {}", r(rd), r(rs1), r(rs2))
        }
        0x0F => if f3 == 1 { "fence.i".to_string() } else { "fence".to_string() },
        0x2F => {
            let w = match f3 {
                2 => "w",
                3 => "d",
                _ => return bad(),
            };
            let m = match inst >> 27 {
                0x02 => "lr",
                0x03 => "sc",
                0x01 => "amoswap",
                0x00 => "amoadd",
                0x04 => "amoxor",
                0x0C => "amoand",
                0x08 => "amoor",
                0x10 => "amomin",
                0x14 => "amomax",
                0x18 => "amominu",
                0x1C => "amomaxu",
                _ => return bad(),
            };
            let order = match (inst >> 25) & 3 {
                0 => "",
                1 => ".rl",
                2 => ".aq",
                _ => ".aqrl",
            };
            if inst >> 27 == 2 {
                format!("{m}.{w}{order} {}, ({})", r(rd), r(rs1))
            } else {
                format!("{m}.{w}{order} {}, {}, ({})", r(rd), r(rs2), r(rs1))
            }
        }
        0x73 => match inst {
            0x0000_0073 => "ecall".to_string(),
            0x0010_0073 => "ebreak".to_string(),
            0x3020_0073 => "mret".to_string(),
            0x1020_0073 => "sret".to_string(),
            0x1050_0073 => "wfi".to_string(),
            _ if f7 == 0x09 && rd == 0 => format!("sfence.vma {}, {}", r(rs1), r(rs2)),
            _ if f3 == 0 || f3 == 4 => bad(),
            _ => {
                let csr = csr_name(inst >> 20);
                let m = ["", "csrrw", "csrrs", "csrrc", "", "csrrwi", "csrrsi", "csrrci"][f3 as usize];
                if f3 >= 5 {
                    format!("{m} {}, {csr}, {rs1}", r(rd))
                } else {
                    format!("{m} {}, {csr}, {}", r(rd), r(rs1))
                }
            }
        },
        _ => bad(),
    }
}
