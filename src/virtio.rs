//! A virtio-mmio block device: the `--disk` image as a standard disk a kernel already has a driver
//! for (Linux's `virtio_blk`, found through the device tree).
//!
//! It is the modern (version 2) MMIO transport with one split virtqueue, at [`VIRTIO_BASE`] on
//! PLIC source [`IRQ_VIRTIO`]. Offered features are `VIRTIO_F_VERSION_1`, `SEG_MAX`, `BLK_SIZE` and
//! `FLUSH`; there are no indirect descriptors and no event index. A request is carried out as the
//! guest writes the queue's notify register, so there is no busy state: the used ring is filled
//! in, the interrupt line goes high and the store finishes. The device sits on the same storage as
//! the pebble disk command register (`DISK_CMD`), so both see the same bytes. With no disk
//! attached the device reports device id 0 ("no device") and a kernel skips it.
//!
//! A chain that cannot be followed (a loop, a buffer outside RAM, an indirect descriptor) sets
//! `DEVICE_NEEDS_RESET` and raises a configuration-change interrupt, as the specification says;
//! every other problem is the request's status (`IOERR`, `UNSUPP`) and leaves the disk alone.

use crate::disk::Storage;
use crate::platform::*;
use std::ops::Range;

const MAGIC: u32 = 0x7472_6976; // "virt"
const VERSION: u32 = 2;
const DEVICE_ID_BLOCK: u32 = 2;
const VENDOR: u32 = 0x5042_424c; // "PBBL"

// transport registers (offsets from VIRTIO_BASE)
const R_MAGIC: u64 = 0x000;
const R_VERSION: u64 = 0x004;
const R_DEVICE_ID: u64 = 0x008;
const R_VENDOR: u64 = 0x00c;
const R_DEVICE_FEATURES: u64 = 0x010;
const R_DEVICE_FEATURES_SEL: u64 = 0x014;
const R_DRIVER_FEATURES: u64 = 0x020;
const R_DRIVER_FEATURES_SEL: u64 = 0x024;
const R_QUEUE_SEL: u64 = 0x030;
const R_QUEUE_NUM_MAX: u64 = 0x034;
const R_QUEUE_NUM: u64 = 0x038;
const R_QUEUE_READY: u64 = 0x044;
const R_QUEUE_NOTIFY: u64 = 0x050;
const R_INTERRUPT_STATUS: u64 = 0x060;
const R_INTERRUPT_ACK: u64 = 0x064;
const R_STATUS: u64 = 0x070;
const R_QUEUE_DESC_LOW: u64 = 0x080;
const R_QUEUE_DESC_HIGH: u64 = 0x084;
const R_QUEUE_DRIVER_LOW: u64 = 0x090;
const R_QUEUE_DRIVER_HIGH: u64 = 0x094;
const R_QUEUE_DEVICE_LOW: u64 = 0x0a0;
const R_QUEUE_DEVICE_HIGH: u64 = 0x0a4;
const R_CONFIG_GENERATION: u64 = 0x0fc;
/// The device-specific configuration starts here.
const R_CONFIG: u64 = 0x100;

// device status bits
const ST_FEATURES_OK: u8 = 8;
const ST_DRIVER_OK: u8 = 4;
const ST_NEEDS_RESET: u8 = 0x40;

// interrupt status bits
const INT_USED: u32 = 1;
const INT_CONFIG: u32 = 2;

// features
const F_SEG_MAX: u64 = 1 << 2;
const F_BLK_SIZE: u64 = 1 << 6;
const F_FLUSH: u64 = 1 << 9;
const F_VERSION_1: u64 = 1 << 32;
const DEVICE_FEATURES: u64 = F_SEG_MAX | F_BLK_SIZE | F_FLUSH | F_VERSION_1;

/// The longest queue the device accepts (it must be a power of two).
pub const QUEUE_MAX: u32 = 256;
/// Data descriptors in one request, as announced in the configuration (`seg_max`).
const SEG_MAX: u32 = 128;

// descriptor flags
const D_NEXT: u16 = 1;
const D_WRITE: u16 = 2;
const D_INDIRECT: u16 = 4;

// request types and statuses
const T_IN: u32 = 0;
const T_OUT: u32 = 1;
const T_FLUSH: u32 = 4;
const T_GET_ID: u32 = 8;
const S_OK: u8 = 0;
const S_IOERR: u8 = 1;
const S_UNSUPP: u8 = 2;
/// What `VIRTIO_BLK_T_GET_ID` answers (20 bytes, zero-padded).
const DISK_ID: &[u8] = b"pebble-virtio-blk";

/// The registers of the device and the state of its one queue.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VirtioBlk {
    status: u8,
    device_features_sel: u32,
    driver_features_sel: u32,
    driver_features: u64,
    queue_sel: u32,
    queue_num: u32,
    queue_ready: bool,
    desc: u64,
    avail: u64,
    used: u64,
    /// Next entry of the available ring to take.
    last_avail: u16,
    /// Entries put on the used ring so far (its `idx`).
    used_idx: u16,
    interrupt_status: u32,
}

/// Number of 64-bit words [`VirtioBlk::to_words`] gives.
pub const WORDS: usize = 13;

fn span(ram: &[u8], addr: u64, len: u64) -> Option<Range<usize>> {
    let off = addr.wrapping_sub(RAM_BASE);
    let end = off.checked_add(len)?;
    (off <= end && end <= ram.len() as u64).then_some(off as usize..end as usize)
}

fn rd16(ram: &[u8], addr: u64) -> Option<u16> {
    span(ram, addr, 2).map(|r| u16::from_le_bytes(ram[r].try_into().unwrap()))
}

fn wr16(ram: &mut [u8], addr: u64, v: u16) -> Option<()> {
    span(ram, addr, 2).map(|r| ram[r].copy_from_slice(&v.to_le_bytes()))
}

fn wr32(ram: &mut [u8], addr: u64, v: u32) -> Option<()> {
    span(ram, addr, 4).map(|r| ram[r].copy_from_slice(&v.to_le_bytes()))
}

/// The parts of `segs` left after the first `n` bytes.
fn skip(segs: &[Range<usize>], mut n: usize) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    for s in segs {
        if n >= s.len() {
            n -= s.len();
        } else {
            out.push(s.start + n..s.end);
            n = 0;
        }
    }
    out
}

fn total(segs: &[Range<usize>]) -> usize {
    segs.iter().map(|s| s.len()).sum()
}

impl VirtioBlk {
    pub fn new() -> VirtioBlk {
        VirtioBlk::default()
    }

    /// Back to the state after power-on (the driver wrote 0 to the status register).
    fn reset(&mut self) {
        *self = VirtioBlk::default();
    }

    /// The interrupt line: a buffer was used, or the configuration changed, and it was not
    /// acknowledged.
    pub fn irq_line(&self) -> bool {
        self.interrupt_status != 0
    }

    /// The state as snapshot words, in a fixed order for [`from_words`](Self::from_words).
    pub fn to_words(&self) -> [u64; WORDS] {
        [
            self.status as u64,
            self.device_features_sel as u64,
            self.driver_features_sel as u64,
            self.driver_features,
            self.queue_sel as u64,
            self.queue_num as u64,
            self.queue_ready as u64,
            self.desc,
            self.avail,
            self.used,
            self.last_avail as u64,
            self.used_idx as u64,
            self.interrupt_status as u64,
        ]
    }

    pub fn from_words(w: [u64; WORDS]) -> VirtioBlk {
        VirtioBlk {
            status: w[0] as u8,
            device_features_sel: w[1] as u32,
            driver_features_sel: w[2] as u32,
            driver_features: w[3] & DEVICE_FEATURES,
            queue_sel: w[4] as u32,
            queue_num: (w[5] as u32).min(QUEUE_MAX),
            queue_ready: w[6] != 0,
            desc: w[7],
            avail: w[8],
            used: w[9],
            last_avail: w[10] as u16,
            used_idx: w[11] as u16,
            interrupt_status: w[12] as u32 & (INT_USED | INT_CONFIG),
        }
    }

    /// The configuration space for a disk of `sectors` 512-byte sectors.
    fn config(sectors: u64) -> [u8; 0x18] {
        let mut c = [0u8; 0x18];
        c[0..8].copy_from_slice(&sectors.to_le_bytes());
        // size_max (8..12) is not offered; geometry (16..20) is not offered
        c[12..16].copy_from_slice(&SEG_MAX.to_le_bytes());
        c[20..24].copy_from_slice(&(DISK_SECTOR_SIZE as u32).to_le_bytes());
        c
    }

    /// A load from the device's window. `sectors` is the attached disk's size (`None`: no disk).
    /// `Err` is an access fault: registers are read as 32 bits, the configuration at any width.
    #[allow(clippy::result_unit_err)]
    pub fn read(&self, off: u64, len: u64, sectors: Option<u64>) -> Result<u64, ()> {
        if off >= R_CONFIG {
            let cfg = Self::config(sectors.unwrap_or(0));
            let at = (off - R_CONFIG) as usize;
            let mut v = 0u64;
            for i in 0..len as usize {
                v |= (cfg.get(at + i).copied().unwrap_or(0) as u64) << (8 * i);
            }
            return Ok(v);
        }
        if len != 4 || off & 3 != 0 {
            return Err(());
        }
        let q0 = self.queue_sel == 0;
        let v = match off {
            R_MAGIC => MAGIC,
            R_VERSION => VERSION,
            R_DEVICE_ID if sectors.is_some() => DEVICE_ID_BLOCK,
            R_VENDOR => VENDOR,
            R_DEVICE_FEATURES => match self.device_features_sel {
                0 => DEVICE_FEATURES as u32,
                1 => (DEVICE_FEATURES >> 32) as u32,
                _ => 0,
            },
            R_QUEUE_NUM_MAX if q0 => QUEUE_MAX,
            R_QUEUE_READY if q0 => self.queue_ready as u32,
            R_INTERRUPT_STATUS => self.interrupt_status,
            R_STATUS => self.status as u32,
            R_CONFIG_GENERATION => 0,
            _ => 0,
        };
        Ok(v as u64)
    }

    /// A store to the device's window; `Ok(true)` means the queue was notified, and the caller
    /// should run [`process`](Self::process). Stores to the configuration are ignored.
    #[allow(clippy::result_unit_err)]
    pub fn write(&mut self, off: u64, len: u64, val: u64) -> Result<bool, ()> {
        if off >= R_CONFIG {
            return Ok(false);
        }
        if len != 4 || off & 3 != 0 {
            return Err(());
        }
        let v = val as u32;
        let q0 = self.queue_sel == 0;
        let set_low = |x: &mut u64| *x = (*x & !0xFFFF_FFFF) | v as u64;
        let set_high = |x: &mut u64| *x = (*x & 0xFFFF_FFFF) | (v as u64) << 32;
        match off {
            R_DEVICE_FEATURES_SEL => self.device_features_sel = v,
            R_DRIVER_FEATURES => match self.driver_features_sel {
                0 => self.driver_features = (self.driver_features & !0xFFFF_FFFF) | (v as u64 & DEVICE_FEATURES & 0xFFFF_FFFF),
                1 => self.driver_features = (self.driver_features & 0xFFFF_FFFF) | ((v as u64) << 32 & DEVICE_FEATURES),
                _ => {}
            },
            R_DRIVER_FEATURES_SEL => self.driver_features_sel = v,
            R_QUEUE_SEL => self.queue_sel = v,
            R_QUEUE_NUM if q0 => self.queue_num = v.min(QUEUE_MAX),
            R_QUEUE_READY if q0 => self.queue_ready = v & 1 != 0,
            R_QUEUE_NOTIFY => return Ok(v == 0),
            R_INTERRUPT_ACK => self.interrupt_status &= !v,
            R_STATUS => {
                if v as u8 == 0 {
                    self.reset();
                } else {
                    let mut s = (v as u8 & !ST_NEEDS_RESET) | (self.status & ST_NEEDS_RESET);
                    // a driver that does not accept VIRTIO_F_VERSION_1 is refused
                    if s & ST_FEATURES_OK != 0 && self.driver_features & F_VERSION_1 == 0 {
                        s &= !ST_FEATURES_OK;
                    }
                    self.status = s;
                }
            }
            R_QUEUE_DESC_LOW if q0 => set_low(&mut self.desc),
            R_QUEUE_DESC_HIGH if q0 => set_high(&mut self.desc),
            R_QUEUE_DRIVER_LOW if q0 => set_low(&mut self.avail),
            R_QUEUE_DRIVER_HIGH if q0 => set_high(&mut self.avail),
            R_QUEUE_DEVICE_LOW if q0 => set_low(&mut self.used),
            R_QUEUE_DEVICE_HIGH if q0 => set_high(&mut self.used),
            _ => {}
        }
        Ok(false)
    }

    /// The device cannot go on: say so, as the specification asks.
    fn fail(&mut self) {
        self.status |= ST_NEEDS_RESET;
        self.interrupt_status |= INT_CONFIG;
    }

    /// Carry out every request the guest has made available. Nothing happens before the driver is
    /// ready (`DRIVER_OK` and the queue enabled).
    pub fn process(&mut self, ram: &mut [u8], disk: &mut Option<Box<dyn Storage>>) {
        if self.status & ST_DRIVER_OK == 0 || self.status & ST_NEEDS_RESET != 0 || !self.queue_ready {
            return;
        }
        let num = self.queue_num as u64;
        if num == 0 || !num.is_power_of_two() {
            return self.fail();
        }
        let mut took = false;
        loop {
            let Some(avail_idx) = rd16(ram, self.avail.wrapping_add(2)) else { return self.fail() };
            if avail_idx == self.last_avail {
                break;
            }
            let slot = self.last_avail as u64 % num;
            let Some(head) = rd16(ram, self.avail.wrapping_add(4 + 2 * slot)) else { return self.fail() };
            let Some(written) = self.request(ram, disk, head) else { return self.fail() };
            let entry = self.used.wrapping_add(4 + 8 * (self.used_idx as u64 % num));
            let done = wr32(ram, entry, head as u32)
                .and_then(|_| wr32(ram, entry + 4, written))
                .and_then(|_| wr16(ram, self.used.wrapping_add(2), self.used_idx.wrapping_add(1)));
            if done.is_none() {
                return self.fail();
            }
            self.used_idx = self.used_idx.wrapping_add(1);
            self.last_avail = self.last_avail.wrapping_add(1);
            took = true;
        }
        // the driver can ask not to be interrupted (bit 0 of the available ring's flags)
        if took && rd16(ram, self.avail).is_some_and(|f| f & 1 == 0) {
            self.interrupt_status |= INT_USED;
        }
    }

    /// Run the request whose descriptor chain starts at `head`. Returns the number of bytes the
    /// device wrote into guest buffers (the used length), or `None` if the chain is malformed.
    fn request(&self, ram: &mut [u8], disk: &mut Option<Box<dyn Storage>>, head: u16) -> Option<u32> {
        let num = self.queue_num as usize;
        if head as usize >= num {
            return None;
        }
        // follow the chain: the buffers the device reads, then the ones it writes
        let (mut readable, mut writable): (Vec<Range<usize>>, Vec<Range<usize>>) = (Vec::new(), Vec::new());
        let mut i = head as usize;
        for hops in 0.. {
            if hops >= num {
                return None; // a loop
            }
            let d = span(ram, self.desc.wrapping_add(16 * i as u64), 16)?;
            let d = &ram[d];
            let addr = u64::from_le_bytes(d[0..8].try_into().unwrap());
            let len = u32::from_le_bytes(d[8..12].try_into().unwrap());
            let flags = u16::from_le_bytes(d[12..14].try_into().unwrap());
            let next = u16::from_le_bytes(d[14..16].try_into().unwrap());
            if flags & D_INDIRECT != 0 {
                return None;
            }
            if len > 0 {
                let buf = span(ram, addr, len as u64)?;
                if flags & D_WRITE != 0 {
                    writable.push(buf);
                } else if writable.is_empty() {
                    readable.push(buf);
                } else {
                    return None; // a readable buffer after a writable one
                }
            }
            if flags & D_NEXT == 0 {
                break;
            }
            i = next as usize;
            if i >= num {
                return None;
            }
        }

        // the header is the first 16 readable bytes, the status the last writable byte
        let mut hdr = [0u8; 16];
        let mut got = 0;
        for s in &readable {
            let n = s.len().min(16 - got);
            hdr[got..got + n].copy_from_slice(&ram[s.start..s.start + n]);
            got += n;
            if got == 16 {
                break;
            }
        }
        if got < 16 {
            return None;
        }
        let kind = u32::from_le_bytes(hdr[0..4].try_into().unwrap());
        let sector = u64::from_le_bytes(hdr[8..16].try_into().unwrap());
        let status_at = writable.last()?.end - 1;
        let mut data_in = writable;
        if let Some(last) = data_in.last_mut() {
            last.end -= 1;
        }
        data_in.retain(|s| !s.is_empty());
        let data_out = skip(&readable, 16);

        let capacity = disk.as_ref().map(|d| d.len() / DISK_SECTOR_SIZE);
        // the sector range a transfer of `bytes` would cover, if it is all on the disk
        let at = |bytes: usize| -> Option<u64> {
            let bytes = bytes as u64;
            if !bytes.is_multiple_of(DISK_SECTOR_SIZE) {
                return None;
            }
            sector.checked_add(bytes / DISK_SECTOR_SIZE).filter(|end| capacity.is_some_and(|c| *end <= c))?;
            Some(sector * DISK_SECTOR_SIZE)
        };
        let (status, written) = match kind {
            T_IN => match (at(total(&data_in)), disk.as_mut()) {
                (Some(mut off), Some(d)) => {
                    let ok = data_in.iter().all(|s| {
                        let r = d.read_at(off, &mut ram[s.clone()]).is_ok();
                        off += s.len() as u64;
                        r
                    });
                    if ok { (S_OK, total(&data_in) as u32 + 1) } else { (S_IOERR, 1) }
                }
                _ => (S_IOERR, 1),
            },
            T_OUT => match (at(total(&data_out)), disk.as_mut()) {
                (Some(mut off), Some(d)) => {
                    let ok = data_out.iter().all(|s| {
                        let r = d.write_at(off, &ram[s.clone()]).is_ok();
                        off += s.len() as u64;
                        r
                    });
                    (if ok { S_OK } else { S_IOERR }, 1)
                }
                _ => (S_IOERR, 1),
            },
            T_FLUSH => (S_OK, 1), // every write has reached the host file when it returns
            T_GET_ID => {
                let mut id = [0u8; 20];
                id[..DISK_ID.len()].copy_from_slice(DISK_ID);
                let mut put = 0;
                for s in &data_in {
                    let n = s.len().min(id.len() - put);
                    ram[s.start..s.start + n].copy_from_slice(&id[put..put + n]);
                    put += n;
                }
                (S_OK, put as u32 + 1)
            }
            _ => (S_UNSUPP, 1),
        };
        ram[status_at] = status;
        Some(written)
    }
}
