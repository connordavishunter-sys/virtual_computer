//! The virtio-mmio block device, driven from the host side the way a kernel's driver would: the
//! test sets up descriptors in RAM, pokes the registers and checks the used ring, the interrupt
//! line and the disk.

mod common;

use pebble::cpu::Cpu;
use pebble::disk::Storage;
use pebble::platform::*;
use std::cell::RefCell;
use std::io::Cursor;
use std::rc::Rc;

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

// registers
const MAGIC: u64 = 0x000;
const VERSION: u64 = 0x004;
const DEVICE_ID: u64 = 0x008;
const DEVICE_FEATURES: u64 = 0x010;
const DEVICE_FEATURES_SEL: u64 = 0x014;
const DRIVER_FEATURES: u64 = 0x020;
const DRIVER_FEATURES_SEL: u64 = 0x024;
const QUEUE_SEL: u64 = 0x030;
const QUEUE_NUM_MAX: u64 = 0x034;
const QUEUE_NUM: u64 = 0x038;
const QUEUE_READY: u64 = 0x044;
const QUEUE_NOTIFY: u64 = 0x050;
const INTERRUPT_STATUS: u64 = 0x060;
const INTERRUPT_ACK: u64 = 0x064;
const STATUS: u64 = 0x070;
const QUEUE_DESC_LOW: u64 = 0x080;
const QUEUE_DESC_HIGH: u64 = 0x084;
const QUEUE_DRIVER_LOW: u64 = 0x090;
const QUEUE_DRIVER_HIGH: u64 = 0x094;
const QUEUE_DEVICE_LOW: u64 = 0x0a0;
const QUEUE_DEVICE_HIGH: u64 = 0x0a4;
const CONFIG: u64 = 0x100;

const ACKNOWLEDGE: u64 = 1;
const DRIVER: u64 = 2;
const DRIVER_OK: u64 = 4;
const FEATURES_OK: u64 = 8;
const NEEDS_RESET: u64 = 0x40;

const F_VERSION_1: u64 = 1 << 32;
const F_FLUSH: u64 = 1 << 9;

const T_IN: u32 = 0;
const T_OUT: u32 = 1;
const T_FLUSH: u32 = 4;
const T_GET_ID: u32 = 8;
const S_OK: u8 = 0;
const S_IOERR: u8 = 1;
const S_UNSUPP: u8 = 2;

const D_NEXT: u16 = 1;
const D_WRITE: u16 = 2;
const D_INDIRECT: u16 = 4;

const NUM: u64 = 32;
const DESC: u64 = RAM_BASE + 0x1000;
const AVAIL: u64 = RAM_BASE + 0x2000;
const USED: u64 = RAM_BASE + 0x3000;
/// Request `k` keeps its header at `HDR + 0x40 * k`, its status byte at `STATUS_AT + k`, and its
/// data (up to 4 KiB) at `DATA + 0x1000 * k`.
const HDR: u64 = RAM_BASE + 0x4000;
const STATUS_AT: u64 = RAM_BASE + 0x5000;
const DATA: u64 = RAM_BASE + 0x8000;
const RAM: usize = 1 << 20;

fn pattern(i: usize) -> u8 {
    (i % 251) as u8
}

struct Rig {
    cpu: Cpu,
    disk: MemDisk,
    avail_idx: u16,
}

impl Rig {
    /// A machine with a disk of `sectors` sectors holding a known pattern, no driver yet.
    fn bare(sectors: usize) -> Rig {
        let disk = MemDisk(Rc::new(RefCell::new((0..sectors * 512).map(pattern).collect())));
        let mut cpu = Cpu::new(RAM, Box::new(Cursor::new(Vec::new())), Box::new(std::io::sink()));
        cpu.attach_disk(Box::new(disk.clone()));
        Rig { cpu, disk, avail_idx: 0 }
    }

    /// The driver's start-up, as the specification lays it out, ending with DRIVER_OK.
    fn ready(sectors: usize) -> Rig {
        let mut r = Rig::bare(sectors);
        r.handshake();
        r.setup_queue();
        r.set(STATUS, ACKNOWLEDGE | DRIVER | FEATURES_OK | DRIVER_OK);
        r
    }

    fn handshake(&mut self) {
        self.set(STATUS, 0);
        self.set(STATUS, ACKNOWLEDGE);
        self.set(STATUS, ACKNOWLEDGE | DRIVER);
        let features = self.device_features();
        assert!(features & F_VERSION_1 != 0);
        self.set(DRIVER_FEATURES_SEL, 0);
        self.set(DRIVER_FEATURES, features & 0xFFFF_FFFF);
        self.set(DRIVER_FEATURES_SEL, 1);
        self.set(DRIVER_FEATURES, features >> 32);
        self.set(STATUS, ACKNOWLEDGE | DRIVER | FEATURES_OK);
        assert_eq!(self.reg(STATUS), ACKNOWLEDGE | DRIVER | FEATURES_OK, "the device accepted the features");
    }

    fn setup_queue(&mut self) {
        self.set(QUEUE_SEL, 0);
        assert!(self.reg(QUEUE_NUM_MAX) >= NUM);
        assert_eq!(self.reg(QUEUE_READY), 0);
        self.set(QUEUE_NUM, NUM);
        for (lo, hi, addr) in [(QUEUE_DESC_LOW, QUEUE_DESC_HIGH, DESC), (QUEUE_DRIVER_LOW, QUEUE_DRIVER_HIGH, AVAIL), (QUEUE_DEVICE_LOW, QUEUE_DEVICE_HIGH, USED)] {
            self.set(lo, addr & 0xFFFF_FFFF);
            self.set(hi, addr >> 32);
        }
        self.set(QUEUE_READY, 1);
    }

    fn device_features(&mut self) -> u64 {
        self.set(DEVICE_FEATURES_SEL, 0);
        let low = self.reg(DEVICE_FEATURES);
        self.set(DEVICE_FEATURES_SEL, 1);
        low | self.reg(DEVICE_FEATURES) << 32
    }

    fn reg(&mut self, off: u64) -> u64 {
        self.cpu.bus.load(VIRTIO_BASE + off, 4).unwrap()
    }

    fn set(&mut self, off: u64, v: u64) {
        self.cpu.bus.store(VIRTIO_BASE + off, 4, v).unwrap();
    }

    fn irq(&mut self) -> bool {
        self.cpu.bus.irq_lines() & (1 << IRQ_VIRTIO) != 0
    }

    fn desc(&mut self, i: u64, addr: u64, len: u32, flags: u16, next: u16) {
        let at = DESC + 16 * i;
        assert!(self.cpu.poke(at, 8, addr));
        assert!(self.cpu.poke(at + 8, 4, len as u64));
        assert!(self.cpu.poke(at + 12, 2, flags as u64));
        assert!(self.cpu.poke(at + 14, 2, next as u64));
    }

    /// Link `parts` (address, length, device-writes) into a chain starting at descriptor `first`.
    fn chain(&mut self, first: u64, parts: &[(u64, u32, bool)]) -> u16 {
        for (n, &(addr, len, write)) in parts.iter().enumerate() {
            let last = n + 1 == parts.len();
            let flags = if write { D_WRITE } else { 0 } | if last { 0 } else { D_NEXT };
            self.desc(first + n as u64, addr, len, flags, (first + n as u64 + 1) as u16);
        }
        first as u16
    }

    /// Put the chain starting at descriptor `head` on the available ring (without notifying).
    fn offer(&mut self, head: u16) {
        let slot = self.avail_idx as u64 % NUM;
        assert!(self.cpu.poke(AVAIL + 4 + 2 * slot, 2, head as u64));
        self.avail_idx = self.avail_idx.wrapping_add(1);
        assert!(self.cpu.poke(AVAIL + 2, 2, self.avail_idx as u64));
    }

    fn notify(&mut self) {
        self.set(QUEUE_NOTIFY, 0);
    }

    /// Request `k`: a header, `len` bytes of data (read into RAM for `T_IN`, from RAM for `T_OUT`)
    /// and a status byte, as three descriptors `3k..3k+2`. Offered, not yet notified.
    fn request(&mut self, k: u64, kind: u32, sector: u64, len: u32) -> u16 {
        let hdr = HDR + 0x40 * k;
        assert!(self.cpu.poke(hdr, 4, kind as u64));
        assert!(self.cpu.poke(hdr + 4, 4, 0));
        assert!(self.cpu.poke(hdr + 8, 8, sector));
        assert!(self.cpu.poke(STATUS_AT + k, 1, 0xFF));
        let data = DATA + 0x1000 * k;
        let mut parts = vec![(hdr, 16, false)];
        if len > 0 {
            parts.push((data, len, kind != T_OUT));
        }
        parts.push((STATUS_AT + k, 1, true));
        let head = self.chain(3 * k, &parts);
        self.offer(head);
        head
    }

    fn status_of(&self, k: u64) -> u8 {
        self.cpu.peek(STATUS_AT + k, 1).unwrap() as u8
    }

    fn data(&self, k: u64, len: usize) -> Vec<u8> {
        (0..len as u64).map(|i| self.cpu.peek(DATA + 0x1000 * k + i, 1).unwrap() as u8).collect()
    }

    fn used_idx(&self) -> u64 {
        self.cpu.peek(USED + 2, 2).unwrap()
    }

    /// The used ring's entry `n`: (descriptor id, length).
    fn used(&self, n: u64) -> (u64, u64) {
        let at = USED + 4 + 8 * (n % NUM);
        (self.cpu.peek(at, 4).unwrap(), self.cpu.peek(at + 4, 4).unwrap())
    }
}

#[test]
fn it_identifies_itself_and_describes_the_disk() {
    let mut r = Rig::bare(8);
    assert_eq!(r.reg(MAGIC), 0x7472_6976);
    assert_eq!(r.reg(VERSION), 2);
    assert_eq!(r.reg(DEVICE_ID), 2, "a block device");
    let f = r.device_features();
    assert!(f & F_VERSION_1 != 0 && f & F_FLUSH != 0);
    assert_eq!(f & (1 << 28 | 1 << 29), 0, "no indirect descriptors and no event index");
    // the configuration: capacity in sectors, then the block size at offset 20
    assert_eq!(r.cpu.bus.load(VIRTIO_BASE + CONFIG, 8), Ok(8));
    assert_eq!(r.cpu.bus.load(VIRTIO_BASE + CONFIG, 4), Ok(8));
    assert_eq!(r.cpu.bus.load(VIRTIO_BASE + CONFIG + 4, 4), Ok(0));
    assert_eq!(r.cpu.bus.load(VIRTIO_BASE + CONFIG + 20, 4), Ok(512));
    assert_eq!(r.cpu.bus.load(VIRTIO_BASE + CONFIG + 20, 1), Ok(0));
    assert_eq!(r.cpu.bus.load(VIRTIO_BASE + CONFIG + 21, 1), Ok(2));
}

#[test]
fn with_no_disk_the_device_id_is_zero_so_a_kernel_skips_it() {
    let mut cpu = Cpu::new(RAM, Box::new(Cursor::new(Vec::new())), Box::new(std::io::sink()));
    assert_eq!(cpu.bus.load(VIRTIO_BASE + MAGIC, 4), Ok(0x7472_6976));
    assert_eq!(cpu.bus.load(VIRTIO_BASE + DEVICE_ID, 4), Ok(0));
    cpu.attach_disk(Box::new(MemDisk(Rc::new(RefCell::new(vec![0; 1024])))));
    assert_eq!(cpu.bus.load(VIRTIO_BASE + DEVICE_ID, 4), Ok(2));
    cpu.detach_disk();
    assert_eq!(cpu.bus.load(VIRTIO_BASE + DEVICE_ID, 4), Ok(0));
}

#[test]
fn registers_are_32_bit_and_aligned() {
    let mut r = Rig::bare(1);
    assert!(r.cpu.bus.load(VIRTIO_BASE + MAGIC, 8).is_err());
    assert!(r.cpu.bus.load(VIRTIO_BASE + MAGIC, 1).is_err());
    assert!(r.cpu.bus.load(VIRTIO_BASE + MAGIC + 2, 4).is_err());
    assert!(r.cpu.bus.store(VIRTIO_BASE + STATUS, 1, 1).is_err());
    // the page past the registers is configuration (or nothing), and stores there change nothing
    assert!(r.cpu.bus.store(VIRTIO_BASE + CONFIG, 4, 99).is_ok());
    assert_eq!(r.cpu.bus.load(VIRTIO_BASE + CONFIG, 4), Ok(1));
    assert_eq!(r.cpu.bus.load(VIRTIO_BASE + 0xFFC, 4), Ok(0));
}

#[test]
fn a_driver_that_does_not_take_version_1_is_refused() {
    let mut r = Rig::bare(1);
    r.set(STATUS, ACKNOWLEDGE | DRIVER);
    r.set(DRIVER_FEATURES_SEL, 0);
    r.set(DRIVER_FEATURES, F_FLUSH);
    r.set(STATUS, ACKNOWLEDGE | DRIVER | FEATURES_OK);
    assert_eq!(r.reg(STATUS) & FEATURES_OK, 0, "FEATURES_OK did not stick");
    // the same driver now takes VERSION_1 (feature bit 32, bit 0 of the upper word)
    r.set(DRIVER_FEATURES_SEL, 1);
    r.set(DRIVER_FEATURES, 1);
    r.set(STATUS, ACKNOWLEDGE | DRIVER | FEATURES_OK);
    assert_eq!(r.reg(STATUS) & FEATURES_OK, FEATURES_OK);
}

#[test]
fn the_queue_registers_belong_to_queue_zero_only() {
    let mut r = Rig::bare(1);
    r.set(QUEUE_SEL, 1);
    assert_eq!(r.reg(QUEUE_NUM_MAX), 0, "there is no queue 1");
    r.set(QUEUE_SEL, 0);
    assert_eq!(r.reg(QUEUE_NUM_MAX), 256);
}

#[test]
fn a_read_fills_the_buffer_and_the_used_ring_and_raises_the_interrupt() {
    let mut r = Rig::ready(8);
    assert!(!r.irq());
    r.request(0, T_IN, 2, 1024);
    assert_eq!(r.used_idx(), 0, "nothing happens until the queue is notified");
    r.notify();
    assert_eq!(r.status_of(0), S_OK);
    let want: Vec<u8> = (2 * 512..4 * 512).map(pattern).collect();
    assert_eq!(r.data(0, 1024), want);
    assert_eq!(r.used_idx(), 1);
    assert_eq!(r.used(0), (0, 1025), "the data and the status byte were written");
    assert_eq!(r.reg(INTERRUPT_STATUS), 1);
    assert!(r.irq());
    r.set(INTERRUPT_ACK, 1);
    assert_eq!(r.reg(INTERRUPT_STATUS), 0);
    assert!(!r.irq());
}

#[test]
fn a_write_reaches_the_disk_and_only_those_sectors() {
    let mut r = Rig::ready(8);
    for i in 0..1024u64 {
        assert!(r.cpu.poke(DATA + i, 1, 0xA5 ^ (i & 0xFF)));
    }
    r.request(0, T_OUT, 3, 1024);
    r.notify();
    assert_eq!(r.status_of(0), S_OK);
    assert_eq!(r.used(0), (0, 1), "only the status byte was written to the guest");
    let d = r.disk.0.borrow();
    for i in 0..1024usize {
        assert_eq!(d[3 * 512 + i], 0xA5 ^ (i & 0xFF) as u8, "byte {i}");
    }
    assert_eq!(d[2 * 512 + 511], pattern(2 * 512 + 511));
    assert_eq!(d[5 * 512], pattern(5 * 512));
}

#[test]
fn several_requests_in_one_notify_are_all_served_and_the_ring_wraps() {
    let mut r = Rig::ready(16);
    // more requests in total (36) than the ring has slots (32): each round reuses descriptors 0..8
    for round in 0..12u64 {
        for k in 0..3u64 {
            r.request(k, T_IN, (round * 3 + k) % 16, 512);
        }
        r.notify();
        for k in 0..3u64 {
            assert_eq!(r.status_of(k), S_OK);
            let sector = ((round * 3 + k) % 16) as usize;
            let want: Vec<u8> = (sector * 512..(sector + 1) * 512).map(pattern).collect();
            assert_eq!(r.data(k, 512), want, "round {round} request {k}");
            assert_eq!(r.used(round * 3 + k), (3 * k, 513));
        }
        assert_eq!(r.used_idx(), (round + 1) * 3);
        r.set(INTERRUPT_ACK, 1);
    }
}

#[test]
fn a_request_may_use_many_data_buffers_and_any_layout() {
    let mut r = Rig::ready(8);
    // the header and the first 100 data bytes in one buffer, the rest scattered; status after
    let hdr = HDR;
    assert!(r.cpu.poke(hdr, 4, T_OUT as u64));
    assert!(r.cpu.poke(hdr + 4, 4, 0));
    assert!(r.cpu.poke(hdr + 8, 8, 1));
    for i in 0..(16 + 512) {
        assert!(r.cpu.poke(hdr + 16 + i, 1, if i < 100 { 0x11 } else { 0x22 }));
    }
    // a buffer of 16 + 100 bytes (header and part of the data), then the other 412 in two pieces
    let head = r.chain(0, &[(hdr, 116, false), (hdr + 116, 300, false), (hdr + 416, 112, false), (STATUS_AT, 1, true)]);
    r.offer(head);
    r.notify();
    assert_eq!(r.status_of(0), S_OK);
    let d = r.disk.0.borrow();
    assert!(d[512..512 + 100].iter().all(|&b| b == 0x11));
    assert!(d[512 + 100..1024].iter().all(|&b| b == 0x22));
    drop(d);
}

#[test]
fn a_read_into_scattered_buffers_fills_them_in_order() {
    let mut r = Rig::ready(8);
    let hdr = HDR;
    assert!(r.cpu.poke(hdr, 4, T_IN as u64));
    assert!(r.cpu.poke(hdr + 4, 4, 0));
    assert!(r.cpu.poke(hdr + 8, 8, 4));
    assert!(r.cpu.poke(STATUS_AT, 1, 0xFF));
    let head = r.chain(0, &[(hdr, 16, false), (DATA, 200, true), (DATA + 0x100, 312, true), (STATUS_AT, 1, true)]);
    r.offer(head);
    r.notify();
    assert_eq!(r.status_of(0), S_OK);
    let base = 4 * 512;
    for i in 0..200 {
        assert_eq!(r.cpu.peek(DATA + i, 1).unwrap() as u8, pattern(base + i as usize), "first buffer byte {i}");
    }
    for i in 0..312 {
        assert_eq!(r.cpu.peek(DATA + 0x100 + i, 1).unwrap() as u8, pattern(base + 200 + i as usize), "second buffer byte {i}");
    }
    assert_eq!(r.used(0), (0, 513));
}

#[test]
fn requests_that_cannot_be_done_say_so_and_change_nothing() {
    let mut r = Rig::ready(4);
    let before = r.disk.0.borrow().clone();
    r.request(0, T_IN, 4, 512); // starts past the end
    r.request(1, T_OUT, 3, 1024); // runs off the end
    r.request(2, T_IN, u64::MAX, 512); // sector arithmetic overflows
    r.request(3, T_IN, 0, 100); // not a whole number of sectors
    r.request(4, 77, 0, 0); // not a request type
    r.notify();
    for (k, want) in [(0, S_IOERR), (1, S_IOERR), (2, S_IOERR), (3, S_IOERR), (4, S_UNSUPP)] {
        assert_eq!(r.status_of(k), want, "request {k}");
    }
    assert_eq!(*r.disk.0.borrow(), before, "a refused request writes nothing");
    assert_eq!(r.used_idx(), 5, "each was still completed");
    assert_eq!(r.reg(STATUS) & NEEDS_RESET, 0, "these are not device failures");
}

#[test]
fn flush_and_get_id_are_answered() {
    let mut r = Rig::ready(1);
    r.request(0, T_FLUSH, 0, 0);
    r.request(1, T_GET_ID, 0, 20);
    r.notify();
    assert_eq!(r.status_of(0), S_OK);
    assert_eq!(r.status_of(1), S_OK);
    let id = r.data(1, 20);
    assert_eq!(&id[..17], b"pebble-virtio-blk");
    assert_eq!(&id[17..], &[0, 0, 0]);
    assert_eq!(r.used(1), (3, 21));
}

#[test]
fn nothing_is_served_before_the_driver_is_ready() {
    let mut r = Rig::bare(2);
    r.handshake();
    r.setup_queue();
    r.request(0, T_IN, 0, 512);
    r.notify(); // no DRIVER_OK yet
    assert_eq!(r.used_idx(), 0);
    assert_eq!(r.status_of(0), 0xFF);
    r.set(STATUS, ACKNOWLEDGE | DRIVER | FEATURES_OK | DRIVER_OK);
    r.notify();
    assert_eq!(r.used_idx(), 1);
    assert_eq!(r.status_of(0), S_OK);
}

#[test]
fn a_notify_for_another_queue_does_nothing() {
    let mut r = Rig::ready(2);
    r.request(0, T_IN, 0, 512);
    r.set(QUEUE_NOTIFY, 1);
    assert_eq!(r.used_idx(), 0);
    r.set(QUEUE_NOTIFY, 0);
    assert_eq!(r.used_idx(), 1);
}

#[test]
fn the_driver_can_ask_not_to_be_interrupted() {
    let mut r = Rig::ready(2);
    assert!(r.cpu.poke(AVAIL, 2, 1)); // VIRTQ_AVAIL_F_NO_INTERRUPT
    r.request(0, T_IN, 0, 512);
    r.notify();
    assert_eq!(r.used_idx(), 1, "the request was still served");
    assert!(!r.irq());
    assert!(r.cpu.poke(AVAIL, 2, 0));
    r.request(1, T_IN, 1, 512);
    r.notify();
    assert!(r.irq());
}

#[test]
fn with_the_disk_gone_requests_fail_with_an_io_error() {
    let mut r = Rig::ready(2);
    r.cpu.detach_disk();
    r.request(0, T_IN, 0, 512);
    r.request(1, T_FLUSH, 0, 0);
    r.notify();
    assert_eq!(r.status_of(0), S_IOERR);
    assert_eq!(r.used(0), (0, 1));
    assert_eq!(r.status_of(1), S_OK, "there is nothing to flush");
}

#[test]
fn a_chain_that_cannot_be_followed_needs_a_reset() {
    // a loop: descriptor 0 chains to itself
    let mut r = Rig::ready(2);
    r.desc(0, HDR, 16, D_NEXT, 0);
    r.offer(0);
    r.notify();
    assert_eq!(r.reg(STATUS) & NEEDS_RESET, NEEDS_RESET);
    assert_eq!(r.reg(INTERRUPT_STATUS), 2, "a configuration change");
    assert_eq!(r.used_idx(), 0);
    // and a reset puts it right
    r.set(STATUS, 0);
    assert_eq!(r.reg(STATUS), 0);
    assert_eq!(r.reg(INTERRUPT_STATUS), 0);

    // the other ways to be malformed
    type Break = Box<dyn Fn(&mut Rig)>;
    let bad: Vec<(&str, Break)> = vec![
        ("an indirect descriptor", Box::new(|r| r.desc(0, HDR, 16, D_INDIRECT, 0))),
        ("a buffer outside RAM", Box::new(|r| r.desc(0, 0x10, 16, 0, 0))),
        ("a next descriptor past the queue", Box::new(|r| r.desc(0, HDR, 16, D_NEXT, 99))),
        ("no writable buffer for a status", Box::new(|r| r.desc(0, HDR, 16, 0, 0))),
        ("a short header", Box::new(|r| r.desc(0, HDR, 8, D_WRITE, 0))),
        ("a head past the queue", Box::new(|r| r.offer(200))),
    ];
    for (what, setup) in bad {
        let mut r = Rig::ready(2);
        setup(&mut r);
        if r.avail_idx == 0 {
            r.offer(0);
        }
        r.notify();
        assert_eq!(r.reg(STATUS) & NEEDS_RESET, NEEDS_RESET, "{what}");
        assert_eq!(r.used_idx(), 0, "{what}");
    }
}

#[test]
fn a_readable_buffer_after_a_writable_one_is_malformed() {
    let mut r = Rig::ready(2);
    assert!(r.cpu.poke(HDR, 4, T_IN as u64));
    let head = r.chain(0, &[(HDR, 16, false), (DATA, 512, true), (HDR + 0x20, 16, false), (STATUS_AT, 1, true)]);
    r.offer(head);
    r.notify();
    assert_eq!(r.reg(STATUS) & NEEDS_RESET, NEEDS_RESET);
}

#[test]
fn rings_outside_ram_need_a_reset_not_a_crash() {
    let mut r = Rig::bare(2);
    r.handshake();
    r.set(QUEUE_NUM, NUM);
    r.set(QUEUE_DESC_LOW, 0x1000);
    r.set(QUEUE_DRIVER_LOW, 0x2000);
    r.set(QUEUE_DEVICE_LOW, 0x3000);
    r.set(QUEUE_READY, 1);
    r.set(STATUS, ACKNOWLEDGE | DRIVER | FEATURES_OK | DRIVER_OK);
    r.notify();
    assert_eq!(r.reg(STATUS) & NEEDS_RESET, NEEDS_RESET);
    // a queue length that is not a power of two is the same
    let mut r = Rig::bare(2);
    r.handshake();
    r.setup_queue();
    r.set(QUEUE_NUM, 6);
    r.set(STATUS, ACKNOWLEDGE | DRIVER | FEATURES_OK | DRIVER_OK);
    r.notify();
    assert_eq!(r.reg(STATUS) & NEEDS_RESET, NEEDS_RESET);
}

#[test]
fn a_reset_forgets_the_queue_and_it_can_be_set_up_again() {
    let mut r = Rig::ready(4);
    r.request(0, T_IN, 0, 512);
    r.notify();
    assert_eq!(r.used_idx(), 1);
    r.set(STATUS, 0);
    assert_eq!(r.reg(QUEUE_READY), 0);
    assert_eq!(r.reg(INTERRUPT_STATUS), 0);
    // the driver starts over with fresh (zeroed) rings
    for off in (0..0x3000u64).step_by(8) {
        r.cpu.poke(RAM_BASE + 0x1000 + off, 8, 0);
    }
    r.avail_idx = 0;
    r.handshake();
    r.setup_queue();
    r.set(STATUS, ACKNOWLEDGE | DRIVER | FEATURES_OK | DRIVER_OK);
    r.request(0, T_IN, 1, 512);
    r.notify();
    assert_eq!(r.used_idx(), 1);
    assert_eq!(r.status_of(0), S_OK);
    assert_eq!(r.data(0, 4), (512..516).map(pattern).collect::<Vec<_>>());
}

#[test]
fn the_interrupt_reaches_the_supervisor_through_the_plic() {
    let mut r = Rig::ready(2);
    let bit = 1u32 << IRQ_VIRTIO;
    // priority 1, enabled for context 1 (hart 0 supervisor), threshold 0
    r.cpu.bus.store(PLIC_BASE + 4 * IRQ_VIRTIO as u64, 4, 1).unwrap();
    r.cpu.bus.store(PLIC_BASE + 0x2080, 4, bit as u64).unwrap();
    r.cpu.bus.store(PLIC_BASE + 0x20_1000, 4, 0).unwrap();
    assert_eq!(r.cpu.bus.hw_mip() & (1 << 9), 0);
    r.request(0, T_IN, 0, 512);
    r.notify();
    assert_ne!(r.cpu.bus.hw_mip() & (1 << 9), 0, "supervisor external interrupt pending");
    let claim = r.cpu.bus.load(PLIC_BASE + 0x20_1004, 4).unwrap();
    assert_eq!(claim, IRQ_VIRTIO as u64);
    // the line stays high until the driver acknowledges, even once claimed...
    assert!(r.irq());
    r.set(INTERRUPT_ACK, 1);
    r.cpu.bus.store(PLIC_BASE + 0x20_1004, 4, claim).unwrap();
    // ...and then it is quiet
    assert_eq!(r.cpu.bus.hw_mip() & (1 << 9), 0);
    assert_eq!(r.cpu.bus.load(PLIC_BASE + 0x20_1004, 4), Ok(0));
}

#[test]
fn the_disk_register_and_the_virtio_disk_are_one_disk() {
    let mut r = Rig::ready(4);
    // write sector 2 through virtio, then read it back through the pebble disk command block
    for i in 0..512u64 {
        r.cpu.poke(DATA + i, 1, 0x3C);
    }
    r.request(0, T_OUT, 2, 512);
    r.notify();
    let (blk, buf) = (RAM_BASE + 0xA000, RAM_BASE + 0xB000);
    for (i, v) in [DISK_READ, 2, buf, 1, 0xffff, 0xffff].iter().enumerate() {
        r.cpu.poke(blk + 8 * i as u64, 8, *v);
    }
    r.cpu.bus.store(DEV_BASE + DISK_CMD, 8, blk).unwrap();
    assert_eq!(r.cpu.peek(blk + DISK_D_STATUS, 8), Some(DISK_OK));
    assert_eq!(r.cpu.peek(buf, 1), Some(0x3C));
    assert_eq!(r.cpu.peek(buf + 511, 1), Some(0x3C));
}

#[test]
fn a_snapshot_keeps_the_driver_and_its_queue_where_they_were() {
    let mut r = Rig::ready(8);
    r.request(0, T_IN, 0, 512);
    r.notify();
    r.request(1, T_IN, 1, 512); // offered but not yet notified
    assert_eq!(r.used_idx(), 1);
    let snap = r.cpu.save_state();

    // a fresh machine on the same disk, restored from the snapshot, carries on from there
    let mut s = Rig::bare(8);
    s.disk = r.disk.clone();
    s.cpu.attach_disk(Box::new(r.disk.clone()));
    s.cpu.load_state(&snap).unwrap();
    s.avail_idx = r.avail_idx;
    assert_eq!(s.reg(STATUS), ACKNOWLEDGE | DRIVER | FEATURES_OK | DRIVER_OK);
    assert_eq!(s.reg(QUEUE_READY), 1);
    assert_eq!(s.reg(INTERRUPT_STATUS), 1, "the unacknowledged interrupt is still pending");
    s.notify();
    assert_eq!(s.used_idx(), 2, "the second request is served, after the first");
    assert_eq!(s.used(1), (3, 513));
    assert_eq!(s.status_of(1), S_OK);
    assert_eq!(s.data(1, 4), (512..516).map(pattern).collect::<Vec<_>>());
}
