//! The platform devices as a guest sees them: the console, keyboard, disk, sound, timers, the
//! interrupt controller and snapshots. The programs are hand-encoded (tests/common) or small C
//! programs built in tests/riscv.

mod common;
use common::*;
use std::cell::RefCell;
use std::io::Cursor;
use std::rc::Rc;
use pebble::audio::{note, tone, Clock, VecSink};
use pebble::cpu::{Cpu, Fault, Step};
use pebble::disk::Storage;
use pebble::platform::*;

/// Code that stores the constant `v` to the 8-byte slot at physical address `addr`.
fn store64(addr: u64, v: u64) -> Vec<u32> {
    let mut c = li(30, addr);
    c.extend(li(29, v));
    c.push(sd(30, 29, 0));
    c
}

/// Code that loads the 8-byte slot at `addr` into `rd`.
fn load64(rd: u32, addr: u64) -> Vec<u32> {
    let mut c = li(30, addr);
    c.push(ld(rd, 30, 0));
    c
}

fn dev(off: u64) -> u64 {
    DEV_BASE + off
}

fn finish(mut code: Vec<u32>) -> Vec<u32> {
    code.extend(store64(dev(SYS_EXIT), 0));
    code.push(jal(ZERO, 0));
    code
}

fn q(cpu: &Cpu, addr: u64) -> u64 {
    cpu.peek(addr, 8).unwrap()
}

// ---------------------------------------------------------------- console and system

#[test]
fn the_console_prints_bytes_decimal_and_hex() {
    let mut c = Vec::new();
    c.extend(store64(dev(CON_OUT), b'h' as u64));
    c.extend(store64(dev(CON_OUT), b'i' as u64));
    c.extend(store64(dev(CON_DEC), (-42i64) as u64));
    c.extend(store64(dev(CON_UDEC), (-1i64) as u64));
    c.extend(store64(dev(CON_HEX), 0xdead_beef));
    let r = run(&finish(c), 10_000);
    assert_eq!(r.result, Ok(0));
    assert_eq!(r.text(), "hi-42184467440737095516150xdeadbeef");
}

#[test]
fn the_exit_register_gives_the_exit_code() {
    let mut c = store64(dev(SYS_EXIT), 7);
    c.push(jal(ZERO, 0));
    assert_eq!(run(&c, 1000).result, Ok(7));
}

#[test]
fn ram_size_and_the_clock_can_be_read() {
    let mut c = load64(A0, dev(RAM_SIZE));
    c.extend(load64(A1, dev(TIME_MS)));
    c.extend(finish(vec![]));
    let r = run(&c, 1000);
    assert_eq!(r.cpu.regs[A0 as usize], 1 << 20);
    assert!(r.cpu.regs[A1 as usize] < 5000);
}

#[test]
fn a_device_access_of_the_wrong_kind_is_an_access_fault() {
    // a register is reached at its start; one byte in is a fault (and with no handler, the end)
    let mut c = li(30, dev(CON_OUT + 1));
    c.push(ld(A0, 30, 0));
    c.push(jal(ZERO, 0));
    let r = run(&c, 1000);
    assert!(matches!(r.result, Err(Fault::NoHandler { cause: 5, .. })), "{:?}", r.result);
    // unassigned registers read as zero, and stores to read-only ones are ignored
    let mut c = load64(A1, dev(0x1f0));
    c.extend(finish(vec![]));
    assert_eq!(run(&c, 1000).cpu.regs[A1 as usize], 0);
    let mut c = store64(dev(RAM_SIZE), 5);
    c.extend(load64(A0, dev(RAM_SIZE)));
    c.extend(finish(vec![]));
    assert_eq!(run(&c, 1000).cpu.regs[A0 as usize], 1 << 20);
}

// ---------------------------------------------------------------- keyboard

#[test]
fn the_keyboard_delivers_bytes_then_reports_end_of_input() {
    // read two keys by polling; print them back, then wait for EOF and print '!'
    let mut c = li(A2, 3);
    // loop: a0 = status; if !(a0 & 1) goto eof_check
    let top = c.len();
    c.extend(load64(A0, dev(KBD_STATUS)));
    c.push(i_type(0x13, A1, 7, A0, 1)); // andi a1, a0, 1
    let beq_at = c.len();
    c.push(0); // beq a1, zero, -> after the key
    c.extend(load64(A1, dev(KBD_DATA)));
    c.extend(li(31, dev(CON_OUT)));
    c.push(sb(31, A1, 0));
    let jump_at = c.len();
    c.push(0); // jal zero, top
    let after = c.len();
    c.push(i_type(0x13, A1, 7, A0, 2)); // andi a1, a0, 2
    let beq2_at = c.len();
    c.push(0); // beq a1, zero, top (not EOF yet)
    c.extend(store64(dev(CON_OUT), b'!' as u64));
    c.extend(finish(vec![]));
    c[beq_at] = beq(A1, ZERO, ((after - beq_at) * 4) as i32);
    c[jump_at] = jal(ZERO, -(((jump_at - top) * 4) as i32));
    c[beq2_at] = beq(A1, ZERO, -(((beq2_at - top) * 4) as i32));
    let _ = A2;
    let (mut cpu, out) = machine(1 << 20, b"ab", &bytes(&c));
    assert_eq!(cpu.run(100_000), Ok(0));
    assert_eq!(out.text(), "ab!");
}

// ---------------------------------------------------------------- disk

#[derive(Clone)]
struct MemDisk(Rc<RefCell<Vec<u8>>>);

impl Storage for MemDisk {
    fn len(&self) -> u64 {
        self.0.borrow().len() as u64
    }
    fn read_at(&mut self, off: u64, buf: &mut [u8]) -> std::io::Result<()> {
        buf.copy_from_slice(&self.0.borrow()[off as usize..off as usize + buf.len()]);
        Ok(())
    }
    fn write_at(&mut self, off: u64, data: &[u8]) -> std::io::Result<()> {
        self.0.borrow_mut()[off as usize..off as usize + data.len()].copy_from_slice(data);
        Ok(())
    }
}

/// Fill in a disk command block at `at` (RAM physical address) from the host side.
fn disk_block(cpu: &mut Cpu, at: u64, op: u64, sector: u64, addr: u64, count: u64) {
    for (i, v) in [op, sector, addr, count, 0xffff, 0xffff].iter().enumerate() {
        assert!(cpu.poke(at + 8 * i as u64, 8, *v));
    }
}

#[test]
fn the_disk_reads_writes_and_reports_errors() {
    let store = MemDisk(Rc::new(RefCell::new((0..4 * 512).map(|i| (i % 251) as u8).collect())));
    let (mut cpu, _out) = machine(1 << 20, b"", &bytes(&finish(vec![])));
    // the program: run the blocks at +0x1000.. in order, then exit
    let blocks: Vec<u64> = (0..6).map(|i| RAM_BASE + 0x1000 + 0x40 * i).collect();
    let mut c = Vec::new();
    for b in &blocks {
        c.extend(store64(dev(DISK_CMD), *b));
    }
    cpu.load_image(&bytes(&finish(c))).unwrap();
    cpu.attach_disk(Box::new(store.clone()));
    let (rd, wr, buf) = (RAM_BASE + 0x4000, RAM_BASE + 0x5000, RAM_BASE + 0x6000);
    disk_block(&mut cpu, blocks[0], DISK_INFO, 0, 0, 0);
    disk_block(&mut cpu, blocks[1], DISK_READ, 1, rd, 2); // sectors 1-2 into RAM
    for i in 0..512u64 {
        cpu.poke(wr + i, 1, 0xA5);
    }
    disk_block(&mut cpu, blocks[2], DISK_WRITE, 3, wr, 1);
    disk_block(&mut cpu, blocks[3], DISK_READ, 4, buf, 1); // past the end
    disk_block(&mut cpu, blocks[4], 99, 0, buf, 1); // bad operation
    disk_block(&mut cpu, blocks[5], DISK_READ, 0, RAM_BASE + (1 << 20) - 100, 1); // buffer off the end of RAM
    assert_eq!(cpu.run(100_000), Ok(0));
    assert_eq!(q(&cpu, blocks[0] + DISK_D_CAPACITY), 4);
    assert_eq!(q(&cpu, blocks[0] + DISK_D_STATUS), DISK_OK);
    assert_eq!(q(&cpu, blocks[1] + DISK_D_STATUS), DISK_OK);
    for i in 0..1024u64 {
        assert_eq!(cpu.peek(rd + i, 1).unwrap(), (512 + i) % 251, "byte {i}");
    }
    assert_eq!(q(&cpu, blocks[2] + DISK_D_STATUS), DISK_OK);
    assert!(store.0.borrow()[3 * 512..].iter().all(|&b| b == 0xA5));
    assert_eq!(store.0.borrow()[2 * 512 + 5], ((2 * 512 + 5) % 251) as u8, "other sectors untouched");
    assert_eq!(q(&cpu, blocks[3] + DISK_D_STATUS), DISK_E_RANGE);
    assert_eq!(q(&cpu, blocks[4] + DISK_D_STATUS), DISK_E_OP);
    assert_eq!(q(&cpu, blocks[5] + DISK_D_STATUS), DISK_E_RAM);
}

#[test]
fn with_no_disk_the_capacity_is_zero_and_commands_fail() {
    let blk = RAM_BASE + 0x1000;
    let (mut cpu, _) = machine(1 << 20, b"", &bytes(&finish(store64(dev(DISK_CMD), blk))));
    disk_block(&mut cpu, blk, DISK_READ, 0, RAM_BASE + 0x2000, 1);
    assert_eq!(cpu.run(10_000), Ok(0));
    assert_eq!(q(&cpu, blk + DISK_D_STATUS), DISK_E_NODISK);
    assert_eq!(q(&cpu, blk + DISK_D_CAPACITY), 0);
}

#[test]
fn a_command_block_outside_ram_is_an_access_fault() {
    let c = store64(dev(DISK_CMD), RAM_BASE + (1 << 20) - 8);
    let r = run(&c, 1000);
    assert!(matches!(r.result, Err(Fault::NoHandler { cause: 7, .. })), "{:?}", r.result);
}

// ---------------------------------------------------------------- sound

#[test]
fn the_guest_queues_notes_and_the_machine_plays_them() {
    let blk = RAM_BASE + 0x1000;
    let buf = RAM_BASE + 0x2000; // section 0; sections are 8 KiB each
    let (mut cpu, _) = machine(1 << 20, b"", &bytes(&finish(store64(dev(AUDIO_CMD), blk))));
    let heard = Rc::new(RefCell::new(Vec::new()));
    cpu.attach_audio(Box::new(VecSink(heard.clone())));
    cpu.set_audio_clock(Clock::Steps(8));
    let n = note(tone(441, AUDIO_SQUARE), 1000);
    cpu.poke(buf, 4, n as u64);
    cpu.poke(blk + AUDIO_D_OP, 8, AUDIO_PLAY);
    cpu.poke(blk + AUDIO_D_ADDR, 8, buf);
    cpu.poke(blk + AUDIO_D_COUNT, 8, 1);
    assert_eq!(cpu.run(100_000), Ok(0));
    assert_eq!(q(&cpu, blk + AUDIO_D_STATUS), AUDIO_OK);
    assert_eq!(q(&cpu, blk + AUDIO_D_FREE), 2047);
    assert_eq!(q(&cpu, blk + AUDIO_D_BUSY), 1);
    assert!(cpu.audio_finish().is_empty());
    let heard = heard.borrow();
    assert_eq!(heard.len(), 1000);
    assert!(heard.iter().any(|&s| s > 0) && heard.iter().any(|&s| s < 0));
}

#[test]
fn a_bad_audio_block_is_reported_and_queues_nothing() {
    let blk = RAM_BASE + 0x1000;
    let (mut cpu, _) = machine(1 << 20, b"", &bytes(&finish(store64(dev(AUDIO_CMD), blk))));
    cpu.poke(blk + AUDIO_D_OP, 8, AUDIO_PLAY);
    cpu.poke(blk + AUDIO_D_ADDR, 8, RAM_BASE + 0x2000);
    cpu.poke(blk + AUDIO_D_COUNT, 8, 5000); // more than a ring holds
    assert_eq!(cpu.run(100_000), Ok(0));
    assert_eq!(q(&cpu, blk + AUDIO_D_STATUS), AUDIO_E_COUNT);
    assert_eq!(cpu.audio().queued(0), 0);
}

// ---------------------------------------------------------------- timers and interrupts

/// A machine whose clock is the instruction count: one `mtime` tick per `n` steps.
fn stepped(code: &[u32], n: u64) -> Cpu {
    let (mut cpu, _) = machine(1 << 20, b"", &bytes(code));
    cpu.set_timebase(pebble::bus::Timebase::Steps(n));
    cpu
}

/// Handler that records the cause in a0, counts in a1 and moves mtimecmp out of reach.
fn timer_program() -> Vec<u32> {
    let mut c = Vec::new();
    // jal over the handler to the main code
    c.push(0); // placeholder: jal zero, main
    let handler = c.len();
    c.push(csrrs(A0, 0x342, ZERO)); // mcause
    c.push(addi(A1, A1, 1));
    c.extend(li(T0, CLINT_BASE + CLINT_MTIMECMP));
    c.extend(li(T1, u64::MAX));
    c.push(sd(T0, T1, 0));
    c.push(MRET);
    let main = c.len();
    c[0] = jal(ZERO, ((main) * 4) as i32);
    c.extend(li(T0, RAM_BASE + (handler as u64) * 4));
    c.push(csrrw(ZERO, 0x305, T0)); // mtvec
    c.extend(li(T0, CLINT_BASE + CLINT_MTIMECMP));
    c.extend(li(T1, 100));
    c.push(sd(T0, T1, 0)); // mtimecmp = 100 ticks
    c.extend(li(T0, 1 << 7));
    c.push(csrrs(ZERO, 0x304, T0)); // mie.MTIE
    c.push(csrrsi(ZERO, 0x300, 8)); // mstatus.MIE
    c.push(WFI);
    c.extend(finish(vec![]));
    c
}

#[test]
fn the_machine_timer_interrupts_and_wfi_waits_for_it() {
    let mut cpu = stepped(&timer_program(), 10);
    assert_eq!(cpu.run(1_000_000), Ok(0));
    assert_eq!(cpu.regs[A0 as usize], (1 << 63) | 7, "machine timer interrupt");
    assert_eq!(cpu.regs[A1 as usize], 1, "taken once");
    assert!(cpu.csr_peek(0xC01).unwrap() >= 100, "the clock got to the deadline (wfi skips ahead)");
}

#[test]
fn with_a_step_clock_runs_are_repeatable() {
    let run_once = || {
        let mut cpu = stepped(&timer_program(), 10);
        cpu.run(1_000_000).unwrap();
        (cpu.regs, cpu.pc, cpu.save_state())
    };
    let (a, b) = (run_once(), run_once());
    assert_eq!(a.0, b.0);
    assert_eq!(a.1, b.1);
    assert_eq!(a.2, b.2, "even the snapshots are identical");
}

#[test]
fn wfi_with_nothing_to_wake_it_is_a_deadlock() {
    let r = run(&[WFI, jal(ZERO, 0)], 1000);
    assert_eq!(r.result, Err(Fault::WfiDeadlock));
}

#[test]
fn the_pit_raises_a_plic_interrupt_that_can_be_claimed_and_completed() {
    let mut c = Vec::new();
    c.push(0);
    let handler = c.len();
    c.push(csrrs(A0, 0x342, ZERO)); // mcause
    c.extend(li(T0, PLIC_BASE + 0x200004)); // claim/complete, context 0
    c.push(lw(A1, T0, 0)); // claim: the source number
    c.extend(store64(dev(PIT_PERIOD), 0)); // stop the timer
    c.extend(store64(dev(PIT_STATUS), 0)); // clear the line
    c.push(sw(T0, A1, 0)); // complete
    c.push(MRET);
    let main = c.len();
    c[0] = jal(ZERO, (main * 4) as i32);
    c.extend(li(T0, RAM_BASE + (handler as u64) * 4));
    c.push(csrrw(ZERO, 0x305, T0));
    c.extend(li(T0, PLIC_BASE + 4 * IRQ_PIT as u64));
    c.push(addi(T1, ZERO, 1));
    c.push(sw(T0, T1, 0)); // priority 1
    c.extend(li(T0, PLIC_BASE + 0x2000));
    c.extend(li(T1, 1 << IRQ_PIT));
    c.push(sw(T0, T1, 0)); // enable for context 0
    c.extend(li(T0, 1 << 11));
    c.push(csrrs(ZERO, 0x304, T0)); // mie.MEIE
    c.push(csrrsi(ZERO, 0x300, 8));
    c.extend(store64(dev(PIT_PERIOD), 1)); // 1 ms
    c.push(WFI);
    c.extend(finish(vec![]));
    let (mut cpu, _) = machine(1 << 20, b"", &bytes(&c));
    assert_eq!(cpu.run(10_000_000), Ok(0));
    assert_eq!(cpu.regs[A0 as usize], (1 << 63) | 11, "machine external interrupt");
    assert_eq!(cpu.regs[A1 as usize], IRQ_PIT as u64, "the PLIC said the PIT");
}

// ---------------------------------------------------------------- snapshots and images

#[test]
fn a_snapshot_resumes_where_it_left_off() {
    // count to a million in a1, printing at the end
    let mut c = li(A0, 1_000_000);
    let top = c.len();
    c.push(addi(A1, A1, 1));
    c.push(bne(A1, A0, -4));
    let _ = top;
    c.extend(store64(dev(CON_DEC), 0));
    c.extend(load64(T0, dev(RAM_SIZE)));
    c.push(addi(A2, ZERO, 0));
    c.extend(finish(vec![]));
    let code = bytes(&c);
    let (mut a, out_a) = machine(1 << 20, b"", &code);
    assert_eq!(a.run(1000), Err(Fault::StepLimit));
    let snap = a.save_state();
    assert_eq!(pebble::cpu::snapshot_ram_size(&snap), Ok(1 << 20));
    let (mut b, out_b) = machine(1 << 20, b"", &[]);
    b.load_state(&snap).unwrap();
    assert_eq!((b.pc, b.regs), (a.pc, a.regs));
    assert_eq!(a.run(10_000_000), Ok(0));
    assert_eq!(b.run(10_000_000), Ok(0));
    assert_eq!(a.regs, b.regs);
    assert_eq!(out_a.text(), out_b.text());
    assert!(pebble::cpu::snapshot_ram_size(b"nonsense").is_err());
    assert!(b.load_state(b"VCSNAP\0 not really").is_err());
}

#[test]
fn an_elf_is_loaded_where_its_segments_say_and_started_at_its_entry() {
    let code = bytes(&finish(store64(dev(CON_OUT), b'k' as u64)));
    let image = elf(RAM_BASE + 0x1000, &code);
    let out = Buf::default();
    let mut cpu = Cpu::new(1 << 20, Box::new(Cursor::new(Vec::new())), Box::new(out.clone()));
    cpu.load_elf(&image).unwrap();
    assert_eq!(cpu.pc, RAM_BASE + 0x1000);
    assert_eq!(cpu.run(10_000), Ok(0));
    assert_eq!(out.text(), "k");
    // a segment outside RAM is refused
    let mut cpu = Cpu::new(1 << 20, Box::new(Cursor::new(Vec::new())), Box::new(Buf::default()));
    assert!(cpu.load_elf(&elf(0x1000_0000, &code)).is_err());
    assert!(cpu.load_elf(b"\x7fELF but not really").is_err());
}

#[test]
fn single_stepping_reports_each_instruction_and_each_trap() {
    let (mut cpu, _) = machine(1 << 20, b"", &bytes(&[addi(A0, ZERO, 5), ECALL]));
    assert!(matches!(cpu.step(), Ok(Step::Executed { pc, inst }) if pc == RAM_BASE && inst == addi(A0, ZERO, 5)));
    let st = cpu.step();
    assert!(matches!(st, Err(Fault::NoHandler { cause: 11, .. })), "{st:?}");
}
