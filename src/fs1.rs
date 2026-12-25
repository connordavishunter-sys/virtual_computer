//! VCFS **v1**, the original format: one flat directory, every file one run of sectors.
//! Kept because the guest library (`examples/lib/fs.asm`) and the monitor still speak it, and
//! because `pebble fs upgrade` reads it. The current format is `crate::fs` (VCFS v2, see docs/vcfs2.md).
//!
//! A very small file system for pebble disks, usable from the host and from the guest
//! (`examples/lib/fs.asm`, used by the monitor). Both must agree on every byte.
//!
//! Everything is little-endian and 512-byte sectors. A file is a run of consecutive sectors;
//! there are no subdirectories, no timestamps and no permissions.
//!
//! ```text
//! sector 0            superblock
//!     +0  u64         magic: bytes "VCFS", 0, 0, 0, 1 (the last byte is the format version)
//!     +8  u64         total sectors the file system may use (at most the disk's size)
//!     +16 u64         directory sectors D (1..=4)
//!     +24 u64         first data sector, always 1 + D
//!     +32 ..          zeros
//! sectors 1..=D       directory: 16 entries of 32 bytes per sector
//!     +0  [u8; 16]    name, NUL-padded; a first byte of 0 means the entry is free
//!     +16 u64         first sector of the file
//!     +24 u64         size in bytes
//! sectors 1+D ..      file data
//! ```
//!
//! A file with `size` bytes occupies `ceil(size / 512)` sectors from `start` (none if it is
//! empty, and then `start` is only a placeholder). Files may not overlap or leave the data area.
//! A name is 1 to 15 characters from `A-Z a-z 0-9 . _ -` and starts with a letter or `_`, so it
//! never looks like a number with a `0x` or `#` prefix, or one that starts with a digit. (A name
//! like `abc` is also a hex number; the monitor's `run` prefers the file.) A free entry is all
//! zeros. Names are case-sensitive.
//!
//! New files go in the **lowest** place they fit (first fit, from the first data sector), in
//! the **first free** directory entry. Replacing a file frees its old sectors first. The host
//! and the guest follow these rules exactly, so the same operations give the same image.

use crate::disk::Storage;
use std::fmt;

pub const SECTOR: u64 = 512;
/// The superblock's magic number: "VCFS", three zero bytes, and the version.
pub const MAGIC: u64 = 0x0100_0000_5346_4356;
pub const ENTRY_SIZE: usize = 32;
pub const ENTRIES_PER_SECTOR: usize = 16;
pub const NAME_MAX: usize = 15;
pub const MAX_DIR_SECTORS: u64 = 4;
pub const DEFAULT_DIR_SECTORS: u64 = 2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FsError {
    /// The disk has no superblock (it was never formatted).
    NoFs,
    /// The superblock or directory is inconsistent.
    Damaged(String),
    NotFound(String),
    /// No run of sectors big enough.
    Full,
    DirFull,
    BadName(String),
    /// The disk is too small, or `dir_sectors` is out of range.
    BadSize(String),
    Io(String),
}

impl fmt::Display for FsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FsError::NoFs => write!(f, "no file system on this disk (format it with mkfs)"),
            FsError::Damaged(why) => write!(f, "the file system is damaged: {why}"),
            FsError::NotFound(n) => write!(f, "no such file '{n}'"),
            FsError::Full => write!(f, "the disk is full"),
            FsError::DirFull => write!(f, "the directory is full"),
            FsError::BadName(n) => write!(
                f,
                "bad file name '{n}' (1 to {NAME_MAX} of letters, digits and . _ -, starting with a letter or _)"
            ),
            FsError::BadSize(why) => write!(f, "{why}"),
            FsError::Io(e) => write!(f, "disk error: {e}"),
        }
    }
}

impl std::error::Error for FsError {}

fn io(e: std::io::Error) -> FsError {
    FsError::Io(e.to_string())
}

/// Whether `name` can be a file name.
pub fn valid_name(name: &str) -> bool {
    let b = name.as_bytes();
    let first_ok = b.first().is_some_and(|c| c.is_ascii_alphabetic() || *c == b'_');
    first_ok
        && b.len() <= NAME_MAX
        && b.iter().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub start: u64,
    pub size: u64,
}

impl Entry {
    /// Sectors the file occupies.
    pub fn sectors(&self) -> u64 {
        self.size.div_ceil(SECTOR)
    }
    fn end(&self) -> u64 {
        self.start + self.sectors()
    }
}

/// A mounted file system. `entries` has one slot per directory entry, `None` when free.
pub struct Fs<'a> {
    disk: &'a mut dyn Storage,
    total: u64,
    dir_sectors: u64,
    entries: Vec<Option<Entry>>,
}

fn u64_at(b: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(b[off..off + 8].try_into().unwrap())
}

impl<'a> Fs<'a> {
    /// Format the disk: a superblock covering the whole disk and an empty directory. Whatever
    /// was there is lost (only the first `1 + dir_sectors` sectors are written).
    pub fn mkfs(disk: &mut dyn Storage, dir_sectors: u64) -> Result<(), FsError> {
        if !(1..=MAX_DIR_SECTORS).contains(&dir_sectors) {
            return Err(FsError::BadSize(format!("the directory must be 1 to {MAX_DIR_SECTORS} sectors")));
        }
        let total = disk.len() / SECTOR;
        if total < dir_sectors + 2 {
            return Err(FsError::BadSize(format!(
                "a disk of {total} sectors is too small (need {} for the directory and a file)",
                dir_sectors + 2
            )));
        }
        let mut sb = vec![0u8; SECTOR as usize];
        sb[0..8].copy_from_slice(&MAGIC.to_le_bytes());
        sb[8..16].copy_from_slice(&total.to_le_bytes());
        sb[16..24].copy_from_slice(&dir_sectors.to_le_bytes());
        sb[24..32].copy_from_slice(&(1 + dir_sectors).to_le_bytes());
        disk.write_at(0, &sb).map_err(io)?;
        disk.write_at(SECTOR, &vec![0u8; (dir_sectors * SECTOR) as usize]).map_err(io)
    }

    /// Open the file system on `disk`, checking the superblock and reading the directory.
    pub fn mount(disk: &'a mut dyn Storage) -> Result<Fs<'a>, FsError> {
        let capacity = disk.len() / SECTOR;
        if capacity == 0 {
            return Err(FsError::NoFs);
        }
        let mut sb = vec![0u8; SECTOR as usize];
        disk.read_at(0, &mut sb).map_err(io)?;
        if u64_at(&sb, 0) != MAGIC {
            return Err(FsError::NoFs);
        }
        let (total, dir, data) = (u64_at(&sb, 8), u64_at(&sb, 16), u64_at(&sb, 24));
        let bad = |why: &str| Err(FsError::Damaged(why.to_string()));
        if !(1..=MAX_DIR_SECTORS).contains(&dir) {
            return bad("the directory size is out of range");
        }
        if data != 1 + dir {
            return bad("the first data sector does not follow the directory");
        }
        if total < data || total > capacity {
            return bad("the superblock's size does not fit the disk");
        }
        let mut raw = vec![0u8; (dir * SECTOR) as usize];
        disk.read_at(SECTOR, &mut raw).map_err(io)?;
        let entries = raw
            .chunks(ENTRY_SIZE)
            .map(|e| {
                if e[0] == 0 {
                    return None;
                }
                let n = e[..16].iter().position(|b| *b == 0).unwrap_or(16);
                Some(Entry {
                    name: String::from_utf8_lossy(&e[..n]).to_string(),
                    start: u64_at(e, 16),
                    size: u64_at(e, 24),
                })
            })
            .collect();
        Ok(Fs { disk, total, dir_sectors: dir, entries })
    }

    pub fn total_sectors(&self) -> u64 {
        self.total
    }

    pub fn data_start(&self) -> u64 {
        1 + self.dir_sectors
    }

    pub fn dir_sectors(&self) -> u64 {
        self.dir_sectors
    }

    /// The files, in directory order.
    pub fn files(&self) -> impl Iterator<Item = &Entry> {
        self.entries.iter().flatten()
    }

    pub fn find(&self, name: &str) -> Option<&Entry> {
        self.files().find(|e| e.name == name)
    }

    pub fn free_sectors(&self) -> u64 {
        let used: u64 = self.files().map(Entry::sectors).sum();
        self.total.saturating_sub(self.data_start()).saturating_sub(used)
    }

    /// The contents of a file.
    pub fn read(&mut self, name: &str) -> Result<Vec<u8>, FsError> {
        let e = self.find(name).ok_or_else(|| FsError::NotFound(name.to_string()))?.clone();
        let mut buf = vec![0u8; (e.sectors() * SECTOR) as usize];
        if !buf.is_empty() {
            self.disk.read_at(e.start * SECTOR, &mut buf).map_err(io)?;
        }
        buf.truncate(e.size as usize);
        Ok(buf)
    }

    /// Create a file, or replace one of the same name. The data is written before the
    /// directory, and a failed call (full disk, full directory) changes nothing.
    pub fn write(&mut self, name: &str, data: &[u8]) -> Result<(), FsError> {
        if !valid_name(name) {
            return Err(FsError::BadName(name.to_string()));
        }
        let mut entries = self.entries.clone();
        if let Some(slot) = entries.iter_mut().find(|e| e.as_ref().is_some_and(|e| e.name == name)) {
            *slot = None; // the old file's sectors are free for the new one
        }
        let slot = entries.iter().position(Option::is_none).ok_or(FsError::DirFull)?;
        let entry = Entry { name: name.to_string(), start: 0, size: data.len() as u64 };
        let start = alloc(&entries, self.data_start(), self.total, entry.sectors())?;
        let entry = Entry { start, ..entry };
        if entry.sectors() > 0 {
            let mut padded = data.to_vec();
            padded.resize((entry.sectors() * SECTOR) as usize, 0);
            self.disk.write_at(start * SECTOR, &padded).map_err(io)?;
        }
        entries[slot] = Some(entry);
        self.entries = entries;
        self.sync()
    }

    pub fn remove(&mut self, name: &str) -> Result<(), FsError> {
        let slot = self
            .entries
            .iter_mut()
            .find(|e| e.as_ref().is_some_and(|e| e.name == name))
            .ok_or_else(|| FsError::NotFound(name.to_string()))?;
        *slot = None;
        self.sync()
    }

    /// Write the directory back.
    fn sync(&mut self) -> Result<(), FsError> {
        let mut raw = vec![0u8; (self.dir_sectors * SECTOR) as usize];
        for (slot, e) in self.entries.iter().enumerate() {
            if let Some(e) = e {
                let at = slot * ENTRY_SIZE;
                raw[at..at + e.name.len()].copy_from_slice(e.name.as_bytes());
                raw[at + 16..at + 24].copy_from_slice(&e.start.to_le_bytes());
                raw[at + 24..at + 32].copy_from_slice(&e.size.to_le_bytes());
            }
        }
        self.disk.write_at(SECTOR, &raw).map_err(io)
    }

    /// Everything wrong with the directory: names, extents out of bounds, overlaps, duplicates.
    /// An empty list means it is consistent.
    pub fn check(&self) -> Vec<String> {
        let mut problems = Vec::new();
        let files: Vec<&Entry> = self.files().collect();
        for (i, e) in files.iter().enumerate() {
            if !valid_name(&e.name) {
                problems.push(format!("'{}' is not a valid name", e.name));
            }
            if files[..i].iter().any(|o| o.name == e.name) {
                problems.push(format!("'{}' appears twice", e.name));
            }
            if e.sectors() > 0 && (e.start < self.data_start() || e.start.saturating_add(e.sectors()) > self.total) {
                problems.push(format!("'{}' (sectors {}..{}) is outside the data area", e.name, e.start, e.end()));
            }
            for o in &files[..i] {
                if e.sectors() > 0 && o.sectors() > 0 && e.start < o.end() && o.start < e.end() {
                    problems.push(format!("'{}' and '{}' overlap", o.name, e.name));
                }
            }
        }
        problems
    }
}

/// The lowest start sector at which `need` sectors fit between the existing files.
fn alloc(entries: &[Option<Entry>], data_start: u64, total: u64, need: u64) -> Result<u64, FsError> {
    let mut cand = data_start;
    if need > 0 {
        loop {
            let mut moved = false;
            for e in entries.iter().flatten().filter(|e| e.sectors() > 0) {
                if cand < e.end() && e.start < cand + need {
                    cand = e.end();
                    moved = true;
                }
            }
            if !moved {
                break;
            }
        }
    }
    if cand + need > total {
        return Err(FsError::Full);
    }
    Ok(cand)
}
