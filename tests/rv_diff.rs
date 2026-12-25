//! Differential tests: the same program runs on this machine and on QEMU's `virt` machine, and
//! everything it can observe has to match. They need `qemu-system-riscv64`; without it they pass
//! after saying so. `PEBBLE_DIFF_N` sets how many random programs to try (default 24) and
//! `PEBBLE_DIFF_SEED` runs one seed on its own (with `PEBBLE_DIFF_COUNT` instructions, and
//! `PEBBLE_DIFF_DUMP=FILE` saving the program).

mod common;
use common::*;
use pebble::platform::RAM_BASE;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn pick<T: Copy>(&mut self, xs: &[T]) -> T {
        xs[self.below(xs.len() as u64) as usize]
    }
    /// A register from the pool x1..x28.
    fn reg(&mut self) -> u32 {
        1 + self.below(28) as u32
    }
    /// A register that may also be x0.
    fn reg0(&mut self) -> u32 {
        self.below(29) as u32
    }
    fn value(&mut self) -> u64 {
        const SPECIAL: [u64; 14] = [
            0,
            1,
            2,
            u64::MAX,
            i64::MIN as u64,
            i64::MAX as u64,
            0x7FFF_FFFF,
            0x8000_0000,
            0xFFFF_FFFF,
            0xFFFF_FFFF_8000_0000,
            0x1_0000_0000,
            63,
            64,
            0xFFF,
        ];
        match self.below(4) {
            0 => self.pick(&SPECIAL),
            1 => self.next() & 0xFF,
            _ => self.next(),
        }
    }
}

/// Encoders for compressed instructions, for the random programs. Registers named with a prime
/// (`rd'`) are x8..x15 and are given here as 0..7.
mod rvc {
    fn ci(f3: u32, rd: u32, imm6: u32, op: u32) -> u16 {
        (f3 << 13 | (imm6 >> 5 & 1) << 12 | rd << 7 | (imm6 & 31) << 2 | op) as u16
    }
    pub fn addi(rd: u32, imm6: u32) -> u16 { ci(0, rd, imm6, 1) }
    pub fn addiw(rd: u32, imm6: u32) -> u16 { ci(1, rd, imm6, 1) }
    pub fn li(rd: u32, imm6: u32) -> u16 { ci(2, rd, imm6, 1) }
    pub fn lui(rd: u32, imm6: u32) -> u16 { ci(3, rd, imm6, 1) }
    pub fn slli(rd: u32, sh: u32) -> u16 { ci(0, rd, sh, 2) }
    pub fn addi16sp(n: u32) -> u16 {
        (3 << 13 | (n >> 9 & 1) << 12 | 2 << 7 | (n >> 4 & 1) << 6 | (n >> 6 & 1) << 5 | (n >> 7 & 3) << 3 | (n >> 5 & 1) << 2 | 1) as u16
    }
    pub fn addi4spn(rd: u32, n: u32) -> u16 {
        ((n >> 4 & 3) << 11 | (n >> 6 & 15) << 7 | (n >> 2 & 1) << 6 | (n >> 3 & 1) << 5 | rd << 2) as u16
    }
    /// funct2 = 0 srli, 1 srai, 2 andi
    pub fn shift_andi(f2: u32, rd: u32, imm6: u32) -> u16 {
        (4 << 13 | (imm6 >> 5 & 1) << 12 | f2 << 10 | rd << 7 | (imm6 & 31) << 2 | 1) as u16
    }
    /// 0 sub, 1 xor, 2 or, 3 and; with `w`: 0 subw, 1 addw (only 0 and 1)
    pub fn alu(w: bool, f: u32, rd: u32, rs2: u32) -> u16 {
        (4 << 13 | (w as u32) << 12 | 3 << 10 | rd << 7 | f << 5 | rs2 << 2 | 1) as u16
    }
    pub fn mv(rd: u32, rs2: u32) -> u16 { (4 << 13 | rd << 7 | rs2 << 2 | 2) as u16 }
    pub fn add(rd: u32, rs2: u32) -> u16 { (4 << 13 | 1 << 12 | rd << 7 | rs2 << 2 | 2) as u16 }
    pub fn lw(rd: u32, rs1: u32, off: u32) -> u16 {
        (2 << 13 | (off >> 3 & 7) << 10 | rs1 << 7 | (off >> 2 & 1) << 6 | (off >> 6 & 1) << 5 | rd << 2) as u16
    }
    pub fn ld(rd: u32, rs1: u32, off: u32) -> u16 {
        (3 << 13 | (off >> 3 & 7) << 10 | rs1 << 7 | (off >> 6 & 3) << 5 | rd << 2) as u16
    }
    pub fn sw(rs2: u32, rs1: u32, off: u32) -> u16 { lw(rs2, rs1, off) | 4 << 13 }
    pub fn sd(rs2: u32, rs1: u32, off: u32) -> u16 { ld(rs2, rs1, off) | 4 << 13 }
    pub fn lwsp(rd: u32, off: u32) -> u16 {
        (2 << 13 | (off >> 5 & 1) << 12 | rd << 7 | (off >> 2 & 7) << 4 | (off >> 6 & 3) << 2 | 2) as u16
    }
    pub fn ldsp(rd: u32, off: u32) -> u16 {
        (3 << 13 | (off >> 5 & 1) << 12 | rd << 7 | (off >> 3 & 3) << 5 | (off >> 6 & 7) << 2 | 2) as u16
    }
    pub fn swsp(rs2: u32, off: u32) -> u16 {
        (6 << 13 | (off >> 2 & 15) << 9 | (off >> 6 & 3) << 7 | rs2 << 2 | 2) as u16
    }
    pub fn sdsp(rs2: u32, off: u32) -> u16 {
        (7 << 13 | (off >> 3 & 7) << 10 | (off >> 6 & 7) << 7 | rs2 << 2 | 2) as u16
    }
}

fn pair(a: u16, b: u16) -> u32 {
    a as u32 | (b as u32) << 16
}

/// Two compressed instructions (4 bytes, so one unit), or a base-register setup and two memory
/// ones. The registers x1..x28 are the pool; x8..x15 are the ones the short forms can name.
fn compressed_unit(rng: &mut Rng) -> Vec<u32> {
    let (r, imm6) = (1 + rng.below(28) as u32, rng.below(64) as u32);
    let p = |rng: &mut Rng| rng.below(8) as u32; // rd' or rs2'
    let one = |rng: &mut Rng| -> u16 {
        let (r, imm6) = (1 + rng.below(28) as u32, rng.below(64) as u32);
        match rng.below(16) {
            0 => rvc::addi(r, imm6),
            1 => rvc::addiw(r, imm6),
            2 => rvc::li(r, imm6),
            3 => rvc::lui(if r == 2 { 3 } else { r }, if imm6 == 0 { 1 } else { imm6 }),
            4 => rvc::slli(r, imm6),
            5 => rvc::addi16sp((16 * (1 + rng.below(31) as u32)) | ((rng.below(2) as u32) << 9)),
            6 => rvc::addi4spn(p(rng), 4 * (1 + rng.below(255) as u32)),
            7 => rvc::shift_andi(rng.below(3) as u32, p(rng), imm6),
            8 => rvc::alu(false, rng.below(4) as u32, p(rng), p(rng)),
            9 => rvc::alu(true, rng.below(2) as u32, p(rng), p(rng)),
            10 => rvc::mv(r, 1 + rng.below(28) as u32),
            11 => rvc::add(r, 1 + rng.below(28) as u32),
            12 => 0x0001, // c.nop
            _ => rvc::addi(r, imm6),
        }
    };
    if rng.below(3) != 0 {
        let (a, b) = (one(rng), one(rng));
        return vec![pair(a, b)];
    }
    // memory: sp-relative or through x8 (set to the scratch area first). The base is never an
    // operand's destination, so both instructions see it.
    if rng.below(2) == 0 {
        let x = |rng: &mut Rng| 1 + rng.below(7) as u32; // rd' = x9..x15
        let mem = |rng: &mut Rng| match rng.below(4) {
            0 => rvc::lw(x(rng), 0, 4 * rng.below(32) as u32),
            1 => rvc::ld(x(rng), 0, 8 * rng.below(32) as u32),
            2 => rvc::sw(rng.below(8) as u32, 0, 4 * rng.below(32) as u32),
            _ => rvc::sd(rng.below(8) as u32, 0, 8 * rng.below(32) as u32),
        };
        let (a, b) = (mem(rng), mem(rng));
        vec![addi(8, 30, 0), pair(a, b)]
    } else {
        let x = |rng: &mut Rng| 3 + rng.below(25) as u32; // not x2
        let mem = |rng: &mut Rng| match rng.below(4) {
            0 => rvc::lwsp(x(rng), 4 * rng.below(64) as u32),
            1 => rvc::ldsp(x(rng), 8 * rng.below(64) as u32),
            2 => rvc::swsp(rng.below(32) as u32, 4 * rng.below(64) as u32),
            _ => rvc::sdsp(rng.below(32) as u32, 8 * rng.below(64) as u32),
        };
        let (a, b) = (mem(rng), mem(rng));
        let _ = (r, imm6);
        vec![addi(2, 30, 0), pair(a, b)]
    }
}

const SCRATCH: u64 = RAM_BASE + 0x8000;
const MEM_SPAN: u64 = 0x300;
/// Registers x30 (scratch base) and x31 (tail) are not random; x29 holds an AMO address.
const DUMP_AT: i32 = 0x400;

fn random_program(seed: u64, count: usize, target: Target) -> Vec<u8> {
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mut p: Vec<u32> = Vec::new();
    // x30 = scratch, x29 = scratch (an always-valid AMO address), x1..x28 random
    p.extend(li(30, SCRATCH));
    p.push(addi(29, 30, 0));
    for r in 1..=28 {
        let v = rng.value();
        p.extend(li(r, v));
    }
    let mut body: Vec<Vec<u32>> = Vec::new();
    for i in 0..count {
        let left = count - i - 1;
        let (rd, rs1, rs2) = (rng.reg(), rng.reg0(), rng.reg0());
        let unit = match rng.below(125) {
            0..=24 => {
                // register-register, including the M extension and the W forms
                let (op, f3, f7) = rng.pick(&[
                    (0x33, 0, 0), (0x33, 0, 0x20), (0x33, 1, 0), (0x33, 2, 0), (0x33, 3, 0), (0x33, 4, 0),
                    (0x33, 5, 0), (0x33, 5, 0x20), (0x33, 6, 0), (0x33, 7, 0), (0x33, 0, 1), (0x33, 1, 1),
                    (0x33, 2, 1), (0x33, 3, 1), (0x33, 4, 1), (0x33, 5, 1), (0x33, 6, 1), (0x33, 7, 1),
                    (0x3B, 0, 0), (0x3B, 0, 0x20), (0x3B, 1, 0), (0x3B, 5, 0), (0x3B, 5, 0x20), (0x3B, 0, 1),
                    (0x3B, 4, 1), (0x3B, 5, 1), (0x3B, 6, 1), (0x3B, 7, 1),
                ]);
                vec![r_type(op, rd, f3, rs1, rs2, f7)]
            }
            25..=44 => {
                let imm = (rng.next() as i32) >> 20; // -2048..2047
                match rng.below(14) {
                    0 => vec![i_type(0x13, rd, 0, rs1, imm)],
                    1 => vec![i_type(0x13, rd, 2, rs1, imm)],
                    2 => vec![i_type(0x13, rd, 3, rs1, imm)],
                    3 => vec![i_type(0x13, rd, 4, rs1, imm)],
                    4 => vec![i_type(0x13, rd, 6, rs1, imm)],
                    5 => vec![i_type(0x13, rd, 7, rs1, imm)],
                    6 => vec![i_type(0x13, rd, 1, rs1, rng.below(64) as i32)],
                    7 => vec![i_type(0x13, rd, 5, rs1, rng.below(64) as i32)],
                    8 => vec![i_type(0x13, rd, 5, rs1, 0x400 | rng.below(64) as i32)],
                    9 => vec![i_type(0x1B, rd, 0, rs1, imm)],
                    10 => vec![i_type(0x1B, rd, 1, rs1, rng.below(32) as i32)],
                    11 => vec![i_type(0x1B, rd, 5, rs1, rng.below(32) as i32)],
                    12 => vec![i_type(0x1B, rd, 5, rs1, 0x400 | rng.below(32) as i32)],
                    _ => vec![i_type(0x13, rd, 0, rs1, imm)],
                }
            }
            45..=49 => {
                let imm = rng.below(1 << 20) as u32;
                vec![if rng.below(2) == 0 { lui(rd, imm) } else { auipc(rd, imm) }]
            }
            50..=64 => {
                // loads and stores in the scratch area, aligned most of the time
                let size = rng.pick(&[1u64, 2, 4, 8]);
                let mut off = rng.below(MEM_SPAN);
                if rng.below(4) != 0 {
                    off &= !(size - 1);
                }
                if rng.below(2) == 0 {
                    let f3 = match size {
                        1 => rng.pick(&[0, 4]),
                        2 => rng.pick(&[1, 5]),
                        4 => rng.pick(&[2, 6]),
                        _ => 3,
                    };
                    vec![i_type(0x03, rd, f3, 30, off as i32)]
                } else {
                    let f3 = size.trailing_zeros();
                    vec![s_type(0x23, f3, 30, rng.reg0(), off as i32)]
                }
            }
            65..=76 if left > 0 => {
                let k = 1 + rng.below(left.min(3) as u64) as i32;
                let f3 = rng.pick(&[0, 1, 4, 5, 6, 7]);
                vec![b_type(f3, rs1, rs2, 4 * (k + 1))]
            }
            77..=79 if left > 0 => {
                let k = 1 + rng.below(left.min(3) as u64) as i32;
                vec![jal(rng.reg0(), 4 * (k + 1))]
            }
            80..=89 => {
                // atomics on an aligned scratch address
                let w = rng.below(2) == 0;
                let size = if w { 4 } else { 8 };
                let variant = rng.below(8);
                // A lone lr and a lone sc stay in different halves of the area: whether an sc
                // succeeds after an lr of another size, or after the value changed, is up to the
                // implementation (QEMU compares values), so they must never meet.
                let off = match variant {
                    0 => rng.below(0x100),
                    1 => 0x100 + rng.below(0x100),
                    _ => rng.below(MEM_SPAN),
                };
                let off = (off & !(size - 1)) as i32;
                let f3 = if w { 2 } else { 3 };
                let order = rng.below(4) as u32;
                let prep = addi(29, 30, off);
                match variant {
                    0 => vec![prep, r_type(0x2F, rd, f3, 29, 0, 0x02 << 2 | order)],
                    1 => vec![prep, r_type(0x2F, rd, f3, 29, rs2, 0x03 << 2 | order)],
                    2 => vec![
                        prep,
                        r_type(0x2F, rd, f3, 29, 0, 0x02 << 2 | order),
                        r_type(0x2F, rng.reg(), f3, 29, rs2, 0x03 << 2 | order),
                    ],
                    _ => {
                        let op = rng.pick(&[0x01u32, 0x00, 0x04, 0x0C, 0x08, 0x10, 0x14, 0x18, 0x1C]);
                        vec![prep, r_type(0x2F, rd, f3, 29, rs2, op << 2 | order)]
                    }
                }
            }
            90..=94 => {
                // mscratch is the one CSR with no side effects
                match rng.below(5) {
                    0 => vec![csrrw(rd, 0x340, rs1)],
                    1 => vec![csrrs(rd, 0x340, rs1)],
                    2 => vec![csrrc(rd, 0x340, rs1)],
                    3 => vec![csrrwi(rd, 0x340, rng.below(32) as u32)],
                    _ => vec![csrrsi(rd, 0x340, rng.below(32) as u32)],
                }
            }
            95..=99 => vec![0x0FF0_000F], // fence
            _ => compressed_unit(&mut rng),
        };
        body.push(unit);
    }
    // a branch must land on the first word of a unit, so translate "skip k units" into words:
    // the generator above counted units, so patch the offsets now
    let starts: Vec<usize> = body
        .iter()
        .scan(0usize, |acc, u| {
            let s = *acc;
            *acc += u.len();
            Some(s)
        })
        .collect();
    let total: usize = body.iter().map(|u| u.len()).sum();
    let units = body.len();
    for (i, unit) in body.iter_mut().enumerate() {
        let last = unit.len() - 1;
        let w = unit[last];
        let kind = w & 0x7F;
        if kind == 0x63 || kind == 0x6F {
            // the placeholder offset was 4 * (k + 1): recover k and aim at unit i + 1 + k
            let words = if kind == 0x63 {
                let (b12, b11, b10_5, b4_1) = (w >> 31, (w >> 7) & 1, (w >> 25) & 0x3F, (w >> 8) & 0xF);
                ((b12 << 12 | b11 << 11 | b10_5 << 5 | b4_1 << 1) as i32) / 4
            } else {
                let (b20, b19_12, b11, b10_1) = (w >> 31, (w >> 12) & 0xFF, (w >> 20) & 1, (w >> 21) & 0x3FF);
                ((b20 << 20 | b19_12 << 12 | b11 << 11 | b10_1 << 1) as i32) / 4
            };
            let k = (words - 1) as usize;
            let target_unit = i + 1 + k;
            let target = if target_unit >= units { total } else { starts[target_unit] };
            let here = starts[i] + last;
            let off = 4 * (target as i32 - here as i32);
            *unit.last_mut().unwrap() = if kind == 0x63 {
                b_type((w >> 12) & 7, (w >> 15) & 31, (w >> 20) & 31, off)
            } else {
                j_type((w >> 7) & 31, off)
            };
        }
    }
    p.extend(body.into_iter().flatten());
    // dump x1..x30 next to the scratch area, then write out the first 0x500 bytes of it
    for r in 1..=30u32 {
        p.push(s_type(0x23, 3, 30, r, DUMP_AT + 8 * (r as i32 - 1)));
    }
    p.push(addi(5, 30, 0));
    p.push(addi(6, 30, 0x500));
    let mut loop_body = vec![i_type(0x03, 7, 4, 5, 0)];
    loop_body.extend(target.putc(7));
    loop_body.push(addi(5, 5, 1));
    let n = loop_body.len() as i32;
    loop_body.push(bne(5, 6, -4 * n));
    p.extend(loop_body);
    p.extend(target.exit());
    bytes(&p)
}

fn compare(seed: u64, count: usize) -> Result<(), String> {
    let mine = run_elf(&elf(RAM_BASE, &random_program(seed, count, Target::Pebble)), 5_000_000)?;
    let theirs = run_qemu(&elf(RAM_BASE, &random_program(seed, count, Target::Qemu)), &format!("s{seed}"))?;
    if mine == theirs {
        assert_eq!(mine.len(), 0x500, "seed {seed}: the program should write the whole dump");
        assert!(mine[DUMP_AT as usize..].iter().any(|b| *b != 0), "seed {seed}: the registers should not all be zero");
        return Ok(());
    }
    let at = mine.iter().zip(&theirs).position(|(a, b)| a != b).unwrap_or(mine.len().min(theirs.len()));
    let place = if at >= DUMP_AT as usize {
        format!("register x{} (byte {})", 1 + (at - DUMP_AT as usize) / 8, (at - DUMP_AT as usize) % 8)
    } else {
        format!("scratch memory at offset {at:#x}")
    };
    Err(format!(
        "seed {seed}: outputs differ at {place}; pebble has {} bytes, qemu {} (mine {:#04x?}, theirs {:#04x?})",
        mine.len(),
        theirs.len(),
        mine.get(at),
        theirs.get(at)
    ))
}

#[test]
fn random_programs_behave_like_qemu() {
    if !have_qemu() {
        eprintln!("qemu-system-riscv64 is not installed: skipping");
        return;
    }
    if let Ok(s) = std::env::var("PEBBLE_DIFF_SEED") {
        let count = std::env::var("PEBBLE_DIFF_COUNT").ok().and_then(|v| v.parse().ok()).unwrap_or(600);
        if let Ok(path) = std::env::var("PEBBLE_DIFF_DUMP") {
            std::fs::write(&path, elf(RAM_BASE, &random_program(s.parse().unwrap(), count, Target::Pebble))).unwrap();
        }
        compare(s.parse().unwrap(), count).unwrap();
        return;
    }
    let n: u64 = std::env::var("PEBBLE_DIFF_N").ok().and_then(|v| v.parse().ok()).unwrap_or(24);
    let failures: Vec<String> = (1..=n).filter_map(|seed| compare(seed, 600).err()).collect();
    assert!(failures.is_empty(), "{} of {n} programs differ:\n{}", failures.len(), failures.join("\n"));
}
