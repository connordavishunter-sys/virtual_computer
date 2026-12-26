//! The 16550 UART and the power-off device, the device tree, the boot loader, and a real boot:
//! OpenSBI starting a supervisor-mode program (tests/sbi). The OpenSBI tests need the firmware
//! (QEMU installs it; see `pebble::boot::find_firmware`) and skip without it.

mod common;
use common::*;
use pebble::boot::{self, BootImage};
use pebble::cpu::{Cpu, Fault};
use pebble::fdt::{self, DtbConfig, Fdt};
use pebble::platform::*;
use std::path::Path;
use std::time::{Duration, Instant};

fn finish(mut code: Vec<u32>) -> Vec<u32> {
    code.extend(li(T0, TEST_BASE));
    code.extend(li(T1, TEST_PASS));
    code.push(sw(T0, T1, 0));
    code.push(jal(ZERO, 0));
    code
}

/// A machine with `input` on the keyboard and nothing loaded.
fn bare(input: &[u8]) -> (Cpu, Buf) {
    let out = Buf::default();
    (Cpu::new(1 << 20, Box::new(std::io::Cursor::new(input.to_vec())), Box::new(out.clone())), out)
}

fn rd(cpu: &mut Cpu, reg: u64) -> u8 {
    cpu.bus.load(UART_BASE + reg, 1).unwrap() as u8
}

fn wr(cpu: &mut Cpu, reg: u64, v: u8) {
    cpu.bus.store(UART_BASE + reg, 1, v as u64).unwrap();
}

/// Wait (up to a few seconds) for the input thread to deliver a key.
fn wait_for_key(cpu: &mut Cpu) {
    let t = Instant::now();
    while rd(cpu, 5) & 1 == 0 {
        assert!(t.elapsed() < Duration::from_secs(5), "no key arrived");
        std::thread::sleep(Duration::from_millis(1));
    }
}

// ---------------------------------------------------------------- the UART

#[test]
fn the_uart_starts_idle_with_the_transmitter_ready() {
    let (mut cpu, _) = bare(b"");
    assert_eq!(rd(&mut cpu, 5), 0x60, "LSR: transmitter empty, no data");
    assert_eq!(rd(&mut cpu, 2), 0x01, "IIR: nothing pending");
    assert_eq!(rd(&mut cpu, 6), 0xB0, "MSR");
    assert_eq!(rd(&mut cpu, 1), 0, "IER");
}

#[test]
fn bytes_written_to_the_transmit_register_are_printed() {
    let (mut cpu, out) = bare(b"");
    for b in b"Hi\n" {
        wr(&mut cpu, 0, *b);
    }
    assert_eq!(out.text(), "Hi\n");
}

#[test]
fn received_bytes_set_data_ready_and_are_read_in_order() {
    let (mut cpu, _) = bare(b"ab");
    wait_for_key(&mut cpu);
    assert_eq!(rd(&mut cpu, 5), 0x61, "data ready");
    assert_eq!(rd(&mut cpu, 0), b'a');
    wait_for_key(&mut cpu);
    assert_eq!(rd(&mut cpu, 0), b'b');
    assert_eq!(rd(&mut cpu, 5) & 1, 0, "all read");
    assert_eq!(rd(&mut cpu, 0), 0, "reading an empty receive register gives zero");
}

#[test]
fn the_uart_and_the_keyboard_registers_share_one_stream_of_keys() {
    let (mut cpu, _) = bare(b"xy");
    wait_for_key(&mut cpu);
    assert_eq!(rd(&mut cpu, 0), b'x');
    // the old keyboard registers still work, and see the next key
    let t = Instant::now();
    while cpu.bus.load(DEV_BASE + KBD_STATUS, 8).unwrap() & 1 == 0 {
        assert!(t.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(cpu.bus.load(DEV_BASE + KBD_DATA, 8).unwrap(), b'y' as u64);
}

#[test]
fn the_divisor_latch_hides_the_data_and_enable_registers() {
    let (mut cpu, out) = bare(b"");
    wr(&mut cpu, 1, 0x0F);
    wr(&mut cpu, 3, 0x83); // DLAB on, 8 bits
    wr(&mut cpu, 0, 0x12);
    wr(&mut cpu, 1, 0x34);
    assert_eq!((rd(&mut cpu, 0), rd(&mut cpu, 1)), (0x12, 0x34), "DLL and DLM");
    assert_eq!(out.text(), "", "writing the divisor prints nothing");
    wr(&mut cpu, 3, 0x03);
    assert_eq!(rd(&mut cpu, 1), 0x0F, "IER is back");
    assert_eq!(rd(&mut cpu, 3), 0x03);
}

#[test]
fn the_scratch_modem_control_and_enable_registers_hold_what_they_can() {
    let (mut cpu, _) = bare(b"");
    wr(&mut cpu, 7, 0xA5);
    assert_eq!(rd(&mut cpu, 7), 0xA5);
    wr(&mut cpu, 4, 0xFF);
    assert_eq!(rd(&mut cpu, 4), 0x1F, "only five modem control bits exist");
    wr(&mut cpu, 1, 0xFF);
    assert_eq!(rd(&mut cpu, 1), 0x0F, "only four enable bits exist");
}

#[test]
fn the_fifo_control_register_turns_the_fifo_flag_on_and_can_clear_the_receiver() {
    let (mut cpu, _) = bare(b"q");
    wait_for_key(&mut cpu);
    wr(&mut cpu, 2, 0x07); // enable FIFOs, clear both
    assert_eq!(rd(&mut cpu, 5) & 1, 0, "the waiting byte was thrown away");
    assert_eq!(rd(&mut cpu, 2), 0xC1, "IIR says FIFOs are on, nothing pending");
}

#[test]
fn the_receive_interrupt_shows_in_iir_only_when_enabled() {
    let (mut cpu, _) = bare(b"k");
    wait_for_key(&mut cpu);
    assert_eq!(rd(&mut cpu, 2), 0x01, "disabled: not reported");
    wr(&mut cpu, 1, 0x01);
    assert_eq!(rd(&mut cpu, 2), 0x04, "received data available");
    assert_eq!(rd(&mut cpu, 2), 0x04, "it stays until the byte is read");
    rd(&mut cpu, 0);
    assert_eq!(rd(&mut cpu, 2), 0x01);
}

#[test]
fn the_transmit_interrupt_is_raised_when_enabled_and_cleared_by_reading_iir() {
    let (mut cpu, _) = bare(b"");
    wr(&mut cpu, 1, 0x02);
    assert_eq!(rd(&mut cpu, 2), 0x02, "transmitter holding register empty");
    assert_eq!(rd(&mut cpu, 2), 0x01, "reading IIR acknowledged it");
    wr(&mut cpu, 0, b'x');
    assert_eq!(rd(&mut cpu, 2), 0x02, "sending a byte raises it again");
    wr(&mut cpu, 1, 0x00);
    wr(&mut cpu, 0, b'y');
    assert_eq!(rd(&mut cpu, 2), 0x01, "nothing while it is disabled");
}

#[test]
fn only_byte_wide_accesses_reach_the_uart() {
    let (mut cpu, _) = bare(b"");
    assert!(cpu.bus.load(UART_BASE + 5, 4).is_err());
    assert!(cpu.bus.load(UART_BASE + 5, 2).is_err());
    assert!(cpu.bus.store(UART_BASE, 4, b'x' as u64).is_err());
    assert!(cpu.bus.load(UART_BASE + 5, 1).is_ok());
    // past the eight registers is nothing: zero, and writes are ignored
    assert_eq!(rd(&mut cpu, 0x20), 0);
    wr(&mut cpu, 0x20, 1);
}

#[test]
fn a_guest_asleep_in_wfi_is_woken_by_a_received_byte_through_the_plic() {
    let mut c = Vec::new();
    c.push(0);
    let handler = c.len();
    c.push(csrrs(A0, 0x342, ZERO)); // mcause
    c.extend(li(T0, PLIC_BASE + 0x200004));
    c.push(lw(A1, T0, 0)); // claim: the source
    c.extend(li(T2, UART_BASE));
    c.push(lb(A2, T2, 0)); // the byte (reading it drops the line)
    c.push(sw(T0, A1, 0)); // complete
    c.push(MRET);
    let main = c.len();
    c[0] = jal(ZERO, (main * 4) as i32);
    c.extend(li(T0, RAM_BASE + (handler as u64) * 4));
    c.push(csrrw(ZERO, 0x305, T0));
    c.extend(li(T0, PLIC_BASE + 4 * IRQ_UART as u64));
    c.push(addi(T1, ZERO, 1));
    c.push(sw(T0, T1, 0)); // priority 1
    c.extend(li(T0, PLIC_BASE + 0x2000));
    c.extend(li(T1, 1 << IRQ_UART));
    c.push(sw(T0, T1, 0)); // enable for context 0
    c.extend(li(T0, 1 << 11));
    c.push(csrrs(ZERO, 0x304, T0)); // mie.MEIE
    c.push(csrrsi(ZERO, 0x300, 8));
    c.extend(li(T2, UART_BASE));
    c.push(addi(T1, ZERO, 1));
    c.push(sb(T2, T1, 1)); // IER: data available
    c.push(WFI);
    c.extend(finish(vec![]));
    let (mut cpu, _) = machine(1 << 20, b"z", &bytes(&c));
    assert_eq!(cpu.run(10_000_000), Ok(0));
    assert_eq!(cpu.regs[A0 as usize], (1 << 63) | 11, "machine external interrupt");
    assert_eq!(cpu.regs[A1 as usize], IRQ_UART as u64, "the PLIC said the UART");
    assert_eq!(cpu.regs[A2 as usize], b'z' as u64);
}

#[test]
fn the_uart_registers_survive_a_snapshot() {
    let (mut a, _) = bare(b"");
    wr(&mut a, 7, 0x5A);
    wr(&mut a, 3, 0x83);
    wr(&mut a, 0, 0x0C);
    wr(&mut a, 1, 0x00);
    wr(&mut a, 3, 0x1B);
    wr(&mut a, 4, 0x03);
    wr(&mut a, 2, 0x01);
    wr(&mut a, 1, 0x02);
    let snap = a.save_state();
    let (mut b, _) = bare(b"");
    b.load_state(&snap).unwrap();
    assert_eq!(b.bus.uart, a.bus.uart);
    assert_eq!(rd(&mut b, 7), 0x5A);
    assert_eq!(rd(&mut b, 3), 0x1B);
    assert_eq!(rd(&mut b, 2), 0xC2, "the pending transmit interrupt came along");
    // a snapshot from before the UART existed is refused
    let mut old = snap.clone();
    old[7] = 3;
    assert!(b.load_state(&old).is_err());
}

#[test]
fn setting_a_bit_in_mip_does_not_latch_the_external_interrupt_line() {
    // mip.SEIP reads as software bit OR interrupt line, but `csrs mip` must only modify the software
    // bit. (OpenSBI does `csrs mip, STIP` to give a kernel its timer; a line that happened to be
    // high at that moment used to stay set in mip for good, and Linux then took endless interrupts.)
    let mut c = Vec::new();
    c.extend(li(T0, PLIC_BASE + 4 * IRQ_UART as u64));
    c.push(addi(T1, ZERO, 1));
    c.push(sw(T0, T1, 0)); // priority 1
    c.extend(li(T0, PLIC_BASE + 0x2080));
    c.extend(li(T1, 1 << IRQ_UART));
    c.push(sw(T0, T1, 0)); // enable for context 1 (S mode)
    c.extend(li(T2, UART_BASE));
    c.push(addi(T1, ZERO, 2));
    c.push(sb(T2, T1, 1)); // IER: transmitter empty, so the line goes high
    c.extend(vec![addi(ZERO, ZERO, 0); 1100]); // let the machine look at its lines
    c.push(csrrs(A3, 0x344, ZERO)); // mip with the line high
    c.extend(li(T0, 1 << 5));
    c.push(csrrs(ZERO, 0x344, T0)); // csrs mip, STIP
    c.push(sb(T2, ZERO, 1)); // IER off: the line drops
    c.extend(vec![addi(ZERO, ZERO, 0); 1100]);
    c.push(csrrs(A0, 0x344, ZERO));
    c.extend(li(T0, 1 << 9));
    c.push(csrrs(ZERO, 0x344, T0)); // csrs mip, SEIP: this one is meant to stay
    c.push(csrrs(A1, 0x344, ZERO));
    c.push(csrrc(ZERO, 0x344, T0)); // and csrc clears it
    c.push(csrrs(A2, 0x344, ZERO));
    let r = run(&finish(c), 100_000);
    assert_eq!(r.result, Ok(0));
    let reg = |i: u32| r.cpu.regs[i as usize];
    assert_ne!(reg(A3) & (1 << 9), 0, "the line shows in mip while it is high");
    assert_eq!(reg(A0) & (1 << 9), 0, "but did not get copied into the software bit");
    assert_ne!(reg(A0) & (1 << 5), 0, "STIP was set");
    assert_ne!(reg(A1) & (1 << 9), 0, "a software SEIP stays");
    assert_eq!(reg(A2) & (1 << 9), 0, "and csrc clears it");
}

#[test]
fn wfi_with_a_step_clock_still_reaches_the_timer_when_the_uart_wants_input() {
    // Linux idles in wfi with the UART's receive interrupt on and a timer armed; with the
    // instruction-counting clock the timer has to be reached by jumping the clock, not by waiting
    let mut c = vec![0];
    let handler = c.len();
    c.extend(finish(vec![]));
    let main = c.len();
    c[0] = jal(ZERO, (main * 4) as i32);
    c.extend(li(T0, RAM_BASE + (handler as u64) * 4));
    c.push(csrrw(ZERO, 0x305, T0));
    c.extend(li(T0, CLINT_BASE + 0x4000));
    c.extend(li(T1, 1000));
    c.push(sd(T0, T1, 0)); // mtimecmp
    c.extend(li(T0, 1 << 7));
    c.push(csrrs(ZERO, 0x304, T0)); // mie.MTIE
    c.push(csrrsi(ZERO, 0x300, 8)); // mstatus.MIE
    c.extend(li(T2, UART_BASE));
    c.push(addi(T1, ZERO, 1));
    c.push(sb(T2, T1, 1)); // IER: data available
    c.push(WFI);
    c.push(jal(ZERO, 0));
    let (mut cpu, _) = machine(1 << 20, b"", &bytes(&c));
    cpu.set_timebase(pebble::bus::Timebase::Steps(1));
    assert_eq!(cpu.run(1_000_000), Ok(0));
}

// ---------------------------------------------------------------- the power-off device

fn poweroff(value: u32, width_reg: fn(u32, u32, i32) -> u32) -> Run {
    let mut c = li(T0, TEST_BASE);
    c.extend(li(T1, value as u64));
    c.push(width_reg(T0, T1, 0));
    c.push(jal(ZERO, 0));
    run(&c, 1000)
}

#[test]
fn the_test_device_powers_off_with_the_code_it_is_given() {
    assert_eq!(poweroff(TEST_PASS as u32, sw).result, Ok(0));
    assert_eq!(poweroff(((7 << 16) | TEST_FAIL) as u32, sw).result, Ok(7));
    assert_eq!(poweroff(TEST_FAIL as u32, sw).result, Ok(1), "failure never exits with 0");
    // a reset cannot be done: it is ignored and the program carries on (here: spins to the limit)
    assert_eq!(poweroff(TEST_RESET as u32, sw).result, Err(Fault::StepLimit));
}

#[test]
fn the_test_device_takes_words_only() {
    let r = poweroff(TEST_PASS as u32, sb);
    assert!(matches!(r.result, Err(Fault::NoHandler { cause: 7, .. })), "{:?}", r.result);
}

// ---------------------------------------------------------------- the device tree

#[test]
fn the_writer_makes_a_well_formed_tree_and_shares_property_names() {
    let mut f = Fdt::new();
    f.begin("");
    f.u32("a", 1);
    f.begin("child");
    f.u32("a", 2);
    f.str("b", "x");
    f.end();
    f.end();
    let blob = f.finish(0);
    fdt::check(&blob).unwrap();
    assert_eq!(blob.len() % 4, 0);
    // the name "a" is in the strings block once
    let s = String::from_utf8_lossy(&blob);
    assert_eq!(s.matches("a\0b\0").count(), 1, "strings are shared");
    assert!(fdt::check(&blob[..blob.len() - 1]).is_err());
}

fn dts(blob: &[u8], tag: &str) -> Option<String> {
    let dir = std::env::temp_dir().join(format!("pebble-dtb-{}-{tag}", std::process::id()));
    std::fs::write(&dir, blob).unwrap();
    let out = std::process::Command::new("dtc").args(["-I", "dtb", "-O", "dts"]).arg(&dir).output().ok()?;
    let _ = std::fs::remove_file(&dir);
    assert!(out.status.success(), "dtc: {}", String::from_utf8_lossy(&out.stderr));
    assert!(out.stderr.is_empty(), "dtc warned: {}", String::from_utf8_lossy(&out.stderr));
    Some(String::from_utf8(out.stdout).unwrap())
}

#[test]
fn the_machine_tree_describes_the_devices_where_they_are() {
    let blob = machine_dtb_for_test();
    fdt::check(&blob).unwrap();
    let Some(text) = dts(&blob, "machine") else {
        eprintln!("dtc is not installed: skipping the decompile");
        return;
    };
    for want in [
        "model = \"pebble,virt\"",
        "bootargs = \"console=ttyS0 root=/dev/vda\"",
        "stdout-path = \"/soc/serial@10000000\"",
        "linux,initrd-start = <0x00 0x82000000>",
        "memory@80000000",
        "reg = <0x00 0x80000000 0x00 0x8000000>",
        "timebase-frequency = <0x989680>",
        "riscv,isa = \"rv64imac_zicsr_zifencei\"",
        "mmu-type = \"riscv,sv39\"",
        "compatible = \"riscv,cpu-intc\"",
        "clint@2000000",
        "interrupts-extended = <0x01 0x03 0x01 0x07>",
        "plic@c000000",
        "riscv,ndev = <0x1f>",
        "interrupts-extended = <0x01 0x0b 0x01 0x09>",
        "compatible = \"ns16550a\"",
        "reg = <0x00 0x10000000 0x00 0x100>",
        "interrupts = <0x0a>",
        "virtio_mmio@10001000",
        "compatible = \"virtio,mmio\"",
        "reg = <0x00 0x10001000 0x00 0x1000>",
        "interrupts = <0x08>",
        "compatible = \"sifive,test1\", \"sifive,test0\", \"syscon\"",
        "compatible = \"syscon-poweroff\"",
        "value = <0x5555>",
    ] {
        assert!(text.contains(want), "missing {want:?} in\n{text}");
    }
}

fn machine_dtb_for_test() -> Vec<u8> {
    fdt::machine_dtb(&DtbConfig { ram: 128 << 20, bootargs: "console=ttyS0 root=/dev/vda".into(), initrd: Some((0x8200_0000, 0x8210_0000)) })
}

#[test]
fn the_tree_agrees_with_the_platform_constants() {
    // if a device moves in platform.rs the tree must follow: the numbers come from there
    let text = dts(&machine_dtb_for_test(), "consts");
    if let Some(text) = text {
        assert!(text.contains(&format!("serial@{UART_BASE:x}")));
        assert!(text.contains(&format!("clint@{CLINT_BASE:x}")));
        assert!(text.contains(&format!("plic@{PLIC_BASE:x}")));
        assert!(text.contains(&format!("test@{TEST_BASE:x}")));
        assert!(text.contains(&format!("virtio_mmio@{VIRTIO_BASE:x}")));
        assert!(text.contains(&format!("interrupts = <{IRQ_VIRTIO:#04x}>")));
    }
}

// ---------------------------------------------------------------- the boot loader

fn fw(len: usize) -> Vec<u8> {
    (0..len).map(|i| i as u8 | 1).collect()
}

fn big() -> Cpu {
    Cpu::new(64 << 20, Box::new(std::io::empty()), Box::new(std::io::sink()))
}

fn word(cpu: &Cpu, addr: u64) -> u64 {
    cpu.peek(addr, 8).unwrap()
}

#[test]
fn the_loader_puts_the_pieces_where_opensbi_expects_them() {
    let mut cpu = big();
    let kernel = fw(5000);
    let initrd = fw(9000);
    let firmware = fw(70_000);
    let l = boot::load(&mut cpu, &BootImage { firmware: &firmware, kernel: &kernel, initrd: Some(&initrd), bootargs: "console=ttyS0" }).unwrap();
    assert_eq!(l.kernel_addr, RAM_BASE + 0x20_0000);
    assert_eq!(cpu.peek(RAM_BASE, 1), Some(1));
    assert_eq!(cpu.peek(RAM_BASE + 0x20_0000 + 4999, 1), Some(kernel[4999] as u64));
    let (s, e) = l.initrd.unwrap();
    assert_eq!(e - s, 9000);
    assert!(s >= l.kernel_addr + 5000 && s % 4096 == 0);
    assert_eq!(cpu.peek(s, 1), Some(initrd[0] as u64));
    // registers: hart 0, the tree, the dynamic info
    assert_eq!(cpu.pc, RAM_BASE);
    assert_eq!((cpu.regs[10], cpu.regs[11], cpu.regs[12]), (0, l.dtb, l.info));
    assert_eq!(cpu.prv, 3, "machine mode");
    // the tree: right place, valid, 2 MiB aligned, room after it for OpenSBI to grow it
    assert_eq!(l.dtb % (2 << 20), 0);
    assert_eq!(cpu.peek(l.dtb, 4).map(|w| (w as u32).swap_bytes()), Some(0xd00d_feed));
    assert!(l.dtb + l.dtb_len + 1024 < RAM_BASE + (64 << 20));
    assert!(l.dtb > e, "the tree is above the initrd");
    // fw_dynamic_info: magic, version 2, next address, next mode S, options, boot hart
    assert_eq!(word(&cpu, l.info), 0x4942_534f);
    assert_eq!(word(&cpu, l.info + 8), 2);
    assert_eq!(word(&cpu, l.info + 16), l.kernel_entry);
    assert_eq!(word(&cpu, l.info + 24), 1);
    assert_eq!(word(&cpu, l.info + 32), 0);
    assert_eq!(word(&cpu, l.info + 40), 0);
    assert!(l.info >= l.dtb + l.dtb_len);
}

#[test]
fn a_linux_image_header_sets_the_load_offset() {
    let mut image = vec![0u8; 0x1000];
    image[8..16].copy_from_slice(&0x40_0000u64.to_le_bytes()); // text_offset
    image[16..24].copy_from_slice(&0x8000u64.to_le_bytes()); // image_size
    image[0x38..0x3c].copy_from_slice(b"RSC\x05");
    let mut cpu = big();
    let l = boot::load(&mut cpu, &BootImage { firmware: &fw(1000), kernel: &image, initrd: None, bootargs: "" }).unwrap();
    assert_eq!((l.kernel_addr, l.kernel_entry), (RAM_BASE + 0x40_0000, RAM_BASE + 0x40_0000));
    assert_eq!(cpu.peek(l.kernel_addr + 0x38, 4), Some(u32::from_le_bytes(*b"RSC\x05") as u64));
}

#[test]
fn an_elf_kernel_goes_where_its_segments_say_and_is_entered_at_its_entry() {
    let kernel = elf(RAM_BASE + 0x30_0000, &bytes(&[addi(A0, ZERO, 1), jal(ZERO, 0)]));
    let mut cpu = big();
    let l = boot::load(&mut cpu, &BootImage { firmware: &fw(1000), kernel: &kernel, initrd: None, bootargs: "" }).unwrap();
    assert_eq!(l.kernel_addr, RAM_BASE + 0x30_0000);
    assert_eq!(l.kernel_entry, RAM_BASE + 0x30_0000);
    assert_eq!(word(&cpu, l.info + 16), RAM_BASE + 0x30_0000);
    assert_eq!(cpu.pc, RAM_BASE, "the CPU still starts in the firmware");
}

#[test]
fn the_loader_refuses_what_does_not_fit() {
    let mut cpu = big();
    // a kernel that is not past the firmware
    let e = boot::load(&mut cpu, &BootImage { firmware: &fw(3 << 20), kernel: &fw(100), initrd: None, bootargs: "" }).unwrap_err();
    assert!(e.contains("overlaps the firmware"), "{e}");
    // an initrd too big for the RAM
    let e = boot::load(&mut cpu, &BootImage { firmware: &fw(1000), kernel: &fw(100), initrd: Some(&vec![0; 70 << 20]), bootargs: "" }).unwrap_err();
    assert!(e.contains("initrd"), "{e}");
    // a tiny machine
    let mut tiny = Cpu::new(1 << 20, Box::new(std::io::empty()), Box::new(std::io::sink()));
    let e = boot::load(&mut tiny, &BootImage { firmware: &fw(100), kernel: &fw(100), initrd: None, bootargs: "" }).unwrap_err();
    assert!(e.contains("at least 8M"), "{e}");
}

#[test]
fn a_fake_firmware_sees_the_registers_the_loader_sets() {
    // "firmware" that prints the first byte of the tree it was given and of the info block, then stops
    let mut c = Vec::new();
    c.extend(li(T2, UART_BASE));
    c.push(lb(T0, A1, 3)); // the tree's magic is big-endian: its last byte is 0xed
    c.push(sb(T2, T0, 0));
    c.push(lb(T0, A2, 0)); // 'O' of "OSBI" (0x4942534f little-endian)
    c.push(sb(T2, T0, 0));
    c.push(addi(T0, A0, b'0' as i32)); // the hart id as a digit
    c.push(sb(T2, T0, 0));
    c.extend(finish(vec![]));
    let out = Buf::default();
    let mut cpu = Cpu::new(64 << 20, Box::new(std::io::empty()), Box::new(out.clone()));
    boot::load(&mut cpu, &BootImage { firmware: &bytes(&c), kernel: &fw(100), initrd: None, bootargs: "" }).unwrap();
    assert_eq!(cpu.run(10_000), Ok(0));
    assert_eq!(out.bytes(), vec![0xed, b'O', b'0']);
}

// ---------------------------------------------------------------- OpenSBI, for real

fn firmware() -> Option<Vec<u8>> {
    let Some(path) = boot::find_firmware() else {
        eprintln!("OpenSBI is not installed: skipping");
        return None;
    };
    Some(std::fs::read(path).expect("the firmware file cannot be read"))
}

fn payload() -> Vec<u8> {
    std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/sbi/bin/payload.elf")).unwrap()
}

/// Boot OpenSBI and the payload on a machine with a step-counted clock (so the run is the same
/// every time) and return what appeared on the console and how the machine stopped.
fn boot_payload(input: &[u8], bootargs: &str, initrd: Option<&[u8]>) -> Option<(String, Result<i32, Fault>, Cpu)> {
    let firmware = firmware()?;
    let out = Buf::default();
    let mut cpu = Cpu::new(64 << 20, Box::new(std::io::Cursor::new(input.to_vec())), Box::new(out.clone()));
    cpu.set_timebase(pebble::bus::Timebase::Steps(1));
    boot::load(&mut cpu, &BootImage { firmware: &firmware, kernel: &payload(), initrd, bootargs }).unwrap();
    let r = cpu.run(300_000_000);
    cpu.flush();
    Some((out.text(), r, cpu))
}

#[test]
fn opensbi_boots_and_starts_a_supervisor_mode_program() {
    let Some((text, result, _)) = boot_payload(b"", "console=ttyS0", None) else { return };
    assert_eq!(result, Ok(0), "{text}");
    // the firmware's banner and what it found in the device tree
    for want in [
        "OpenSBI v",
        "Platform Name               : pebble,virt",
        "Platform Console Device     : uart8250",
        "Platform Shutdown Device    : syscon-poweroff",
        "Platform Timer Device       : aclint-mtimer @ 10000000Hz",
        "Domain0 Next Address        : 0x0000000080200000",
        "Domain0 Next Mode           : S-mode",
        "Boot HART Base ISA          : rv64imac",
    ] {
        assert!(text.contains(want), "missing {want:?} in\n{text}");
    }
    // and the program, which says what it saw (the same lines come out of QEMU)
    let got: Vec<&str> = text.lines().filter(|l| l.starts_with("payload:")).collect();
    let want = [
        "payload: hello from supervisor mode",
        "payload: hart id: 0",
        "payload: device tree magic: ok",
        "payload: sbi spec major: 3",
        "payload: sbi spec minor: 0",
        "payload: sbi implementation id: 1",
        "payload: probe TIME: 1",
        "payload: probe SRST: 1",
        "payload: probe DBCN: 1",
        "payload: probe HSM: 1",
        "payload: probe unknown extension: 0",
        "payload: call to unknown extension: -2",
        "payload: written with the debug console extension",
        "payload: DBCN bytes written: 50",
        "payload: supervisor timer interrupts: 1",
        "payload: written straight to the UART",
        "payload: UART line status: 96",
        "payload: paging on, satp mode: 8",
        "payload: load page faults: 1",
        "payload: fault cause (13 = load page fault): 13",
        "payload: fault address: 0xc0000000",
        "payload: store page faults: 2",
        "payload: fault cause (15 = store page fault): 15",
        "payload: shutting down",
    ];
    assert_eq!(got, want, "{text}");
    assert!(!text.contains("SHUTDOWN RETURNED"));
}

#[test]
fn the_kernel_command_line_and_initrd_reach_the_kernel_through_opensbi() {
    // OpenSBI copies the tree it was given and fixes it up; the payload checks the magic only, so
    // look for the command line in the copy OpenSBI handed on (a1 at entry is the tree's address)
    let Some((_, result, cpu)) = boot_payload(b"", "console=ttyS0 root=/dev/vda", Some(&fw(10_000))) else { return };
    assert_eq!(result, Ok(0));
    let ram = cpu.mem();
    let has = |needle: &[u8]| ram.windows(needle.len()).any(|w| w == needle);
    assert!(has(b"console=ttyS0 root=/dev/vda\0"));
    assert!(has(b"linux,initrd-start"));
}

#[test]
fn the_run_is_repeatable_with_a_step_clock() {
    let (Some(a), Some(b)) = (boot_payload(b"", "", None), boot_payload(b"", "", None)) else { return };
    assert_eq!(a.0, b.0);
    assert_eq!(a.2.steps, b.2.steps);
}

#[test]
fn the_boot_command_runs_the_same_thing() {
    let Some(fwpath) = boot::find_firmware() else { return };
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_pebble"))
        .args(["boot"])
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/sbi/bin/payload.elf"))
        .arg("--firmware")
        .arg(fwpath)
        .args(["--ram", "64M", "--steps-timer", "1"])
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("OpenSBI v"), "{text}");
    assert!(text.contains("payload: shutting down"), "{text}");
}

#[test]
fn boot_says_so_when_it_has_no_firmware_or_no_kernel() {
    let bin = env!("CARGO_BIN_EXE_pebble");
    let o = std::process::Command::new(bin).args(["boot"]).output().unwrap();
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("boot needs a kernel file"));
    let o = std::process::Command::new(bin)
        .args(["boot", "/nonexistent-kernel", "--firmware", "/nonexistent-firmware"])
        .output()
        .unwrap();
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("/nonexistent"), "{}", String::from_utf8_lossy(&o.stderr));
}

// ---------------------------------------------------------------- Linux

/// Feeds `text` to the keyboard after a delay (a console typed into after the system is up).
struct Typed {
    text: Vec<u8>,
    at: usize,
    after: Duration,
    waited: bool,
}

impl std::io::Read for Typed {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if !self.waited {
            std::thread::sleep(self.after);
            self.waited = true;
        }
        let n = buf.len().min(self.text.len() - self.at).min(1);
        buf[..n].copy_from_slice(&self.text[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

#[test]
fn linux_boots_under_opensbi_runs_init_and_powers_off() {
    // needs a kernel and an initramfs, which are not in the repository: build them with
    // linux/build.sh and point PEBBLE_LINUX at its output directory
    let Some(dir) = std::env::var_os("PEBBLE_LINUX") else {
        eprintln!("PEBBLE_LINUX is not set: skipping the Linux boot");
        return;
    };
    let Some(firmware) = firmware() else { return };
    let dir = Path::new(&dir);
    let (image, initrd) = (std::fs::read(dir.join("Image")).unwrap(), std::fs::read(dir.join("initramfs.cpio")).unwrap());
    let out = Buf::default();
    let keys = Typed { text: b"ping\nexit\n".to_vec(), at: 0, after: Duration::from_secs(3), waited: false };
    let mut cpu = Cpu::new(128 << 20, Box::new(keys), Box::new(out.clone()));
    boot::load(&mut cpu, &BootImage { firmware: &firmware, kernel: &image, initrd: Some(&initrd), bootargs: "console=ttyS0 earlycon" }).unwrap();
    let r = cpu.run(4_000_000_000);
    cpu.flush();
    let text = out.text();
    assert_eq!(r, Ok(0), "{text}");
    for want in [
        "OpenSBI v",
        "Linux version 7.3.5",
        "riscv-plic: plic@c000000",
        "10000000.serial: ttyS0 MMIO:0x0000000010000000 (irq = 1, base_baud = 230400) is a 16550A",
        "Run /init as init process",
        "init: hello from user space",
        "init: kernel Linux 7.3.5 on riscv64",
        "isa\t\t: rv64imac",
        "mmu\t\t: sv39",
        "MemTotal:",
        "SiFive PLIC   10 Edge      ttyS0",
        "RISC-V INTC    5 Edge      riscv-timer",
        "you said: ping",
        "init: powering off",
        "reboot: Power down",
    ] {
        assert!(text.contains(want), "missing {want:?} in\n{text}");
    }
    // the 20 ms sleep took 20 to a few hundred ms (the host clock drives the timer)
    let slept: u64 = text.split("init: slept ").nth(1).and_then(|s| s.split(' ').next()).and_then(|n| n.parse().ok()).expect("no sleep line");
    assert!((20..500).contains(&slept), "slept {slept} ms");
}

#[test]
fn linux_boots_busybox_and_runs_mhz_and_coremark() {
    // needs rootfs.cpio from linux/build.sh (or linux/userland.sh) next to the kernel Image
    let Some(dir) = std::env::var_os("PEBBLE_LINUX") else {
        eprintln!("PEBBLE_LINUX is not set: skipping the BusyBox boot");
        return;
    };
    let dir = Path::new(&dir);
    let Ok(rootfs) = std::fs::read(dir.join("rootfs.cpio")) else {
        eprintln!("no rootfs.cpio in PEBBLE_LINUX: skipping the BusyBox boot");
        return;
    };
    let Some(firmware) = firmware() else { return };
    let image = std::fs::read(dir.join("Image")).unwrap();
    let out = Buf::default();
    // BusyBox's ash (arithmetic, a pipe, a loop), an applet that needs floating point, mhz,
    // and CoreMark, whose checksums prove the arithmetic came out right; then power off
    let script = "echo $((6*7)) | tr 4 x\n\
                  for i in 1 2 3; do echo n$i; done\n\
                  awk 'BEGIN{printf \"%.3f\\n\", sqrt(2)}'\n\
                  mhz -t 50 -n 1\n\
                  coremark.exe 0x0 0x0 0x66 50\n\
                  poweroff -f\n";
    let keys = Typed { text: script.as_bytes().to_vec(), at: 0, after: Duration::from_secs(4), waited: false };
    let mut cpu = Cpu::new(128 << 20, Box::new(keys), Box::new(out.clone()));
    boot::load(&mut cpu, &BootImage { firmware: &firmware, kernel: &image, initrd: Some(&rootfs), bootargs: "console=ttyS0 earlycon" }).unwrap();
    let r = cpu.run(8_000_000_000);
    cpu.flush();
    let text = out.text();
    assert_eq!(r, Ok(0), "{text}");
    for want in [
        "Run /init as init process",
        "BusyBox on Pebble",
        "x2",
        "n3",
        "1.414",
        "approx. clock speed:",
        "MIPS",
        "[0]crclist       : 0xe714",
        "[0]crcmatrix     : 0x1fd7",
        "[0]crcstate      : 0x8e3a",
        "reboot: Power down",
    ] {
        assert!(text.contains(want), "missing {want:?} in\n{text}");
    }
}

#[test]
fn linux_finds_the_virtio_disk_reads_what_the_host_wrote_and_writes_back() {
    // needs a kernel built with CONFIG_VIRTIO_BLK (linux/config.fragment has it) and rootfs.cpio
    let Some(dir) = std::env::var_os("PEBBLE_LINUX") else {
        eprintln!("PEBBLE_LINUX is not set: skipping the Linux disk boot");
        return;
    };
    let dir = Path::new(&dir);
    let Ok(rootfs) = std::fs::read(dir.join("rootfs.cpio")) else {
        eprintln!("no rootfs.cpio in PEBBLE_LINUX: skipping the Linux disk boot");
        return;
    };
    let image = std::fs::read(dir.join("Image")).unwrap();
    if !image.windows(10).any(|w| w == b"virtio_blk") {
        eprintln!("this kernel has no virtio_blk driver (rebuild it with the current linux/config.fragment): skipping the Linux disk boot");
        return;
    }
    let Some(firmware) = firmware() else { return };

    // a 1 MiB disk: a known pattern, with a message from the host in sector 2
    let path = std::env::temp_dir().join(format!("pebble-virtio-linux-{}.img", std::process::id()));
    let mut bytes: Vec<u8> = (0..1 << 20).map(|i| (i % 251) as u8).collect();
    bytes[2 * 512..2 * 512 + 15].copy_from_slice(b"HOST-WROTE-THIS");
    std::fs::write(&path, &bytes).unwrap();

    let out = Buf::default();
    // sector 2 is read through the driver; a message is written into sector 7 (a partial block, so
    // the kernel reads the rest of it first); then the interrupt count shows the driver used them
    let script = "\n\ncat /sys/block/vda/size\n\
                  dd if=/dev/vda bs=512 skip=2 count=1 2>/dev/null | head -c 15; echo\n\
                  printf GUEST-WROTE-THIS | dd of=/dev/vda bs=512 seek=7 conv=notrunc 2>/dev/null\n\
                  sync\n\
                  grep virtio0 /proc/interrupts\n\
                  poweroff -f\n";
    let keys = Typed { text: script.as_bytes().to_vec(), at: 0, after: Duration::from_secs(4), waited: false };
    let mut cpu = Cpu::new(128 << 20, Box::new(keys), Box::new(out.clone()));
    cpu.attach_disk(Box::new(pebble::disk::FileDisk::open(path.to_str().unwrap()).unwrap()));
    boot::load(&mut cpu, &BootImage { firmware: &firmware, kernel: &image, initrd: Some(&rootfs), bootargs: "console=ttyS0 earlycon" }).unwrap();
    let r = cpu.run(8_000_000_000);
    cpu.flush();
    let text = out.text();
    let after = std::fs::read(&path).unwrap();
    let _ = std::fs::remove_file(&path);
    assert_eq!(r, Ok(0), "{text}");
    for want in [
        "virtio_blk virtio0: [vda] 2048 512-byte logical blocks",
        "HOST-WROTE-THIS",
        "SiFive PLIC    8 Edge      virtio0",
        "reboot: Power down",
    ] {
        assert!(text.contains(want), "missing {want:?} in\n{text}");
    }
    assert_eq!(&after[7 * 512..7 * 512 + 16], b"GUEST-WROTE-THIS", "the guest's write reached the disk");
    assert_eq!(after[7 * 512 + 16..8 * 512], bytes[7 * 512 + 16..8 * 512], "the rest of that sector is as it was");
    assert_eq!(after[..7 * 512], bytes[..7 * 512], "sectors before it are untouched");
    assert_eq!(after[8 * 512..], bytes[8 * 512..], "sectors after it are untouched");
}
