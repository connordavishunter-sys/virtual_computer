//! VCFS v2: the file system for pebble disks. `docs/vcfs2.md` is the design and the reason for
//! every rule here; this module is the reference implementation that the guest library
//! (`examples/lib/fs.asm`) must match byte for byte.
//!
//! Everything is little-endian and 512-byte sectors; a "cluster" is one sector.
//!
//! ```text
//! sector 0           superblock
//!     +0  u64        magic: bytes "VCFS", 0, 0, 0, 2 (the last byte is the format version)
//!     +8  u64        total sectors the file system uses (at most the disk's size, at most 0xFFFF_FFFD)
//!     +16 u64        F, the FAT's sectors: ceil(total / 128)
//!     +24 u64        first sector of the root directory (F + 1)
//! sectors 1..=F      the FAT: one u32 per sector of the disk
//!                    0 free, 0xFFFFFFFE reserved, 0xFFFFFFFF end of chain, else the next sector
//! sector F+1         the root directory
//! sectors F+2 ..     data
//! ```
//!
//! A directory is a chain of sectors holding 64-byte entries, 8 to a sector. Slot 0 of its first
//! sector is `..`, an entry naming the parent (the root's names itself); it is not a file and every
//! listing and search skips it.
//!
//! ```text
//! entry   +0  [u8; 32]  name, NUL-padded and NUL-terminated (1 to 31 characters); first byte 0 = free
//!         +32 u32       first sector (0 = empty file)
//!         +36 u8        flags: 1 directory, 2 executable, 4 read-only
//!         +37 [u8; 3]   zeros
//!         +40 u64       size in bytes (0 for a directory)
//!         +48 u64       modified, Unix seconds
//!         +56 u64       created, Unix seconds
//! ```
//!
//! **Crash safety.** Every operation prepares its new sectors where nothing can see them, makes one
//! committing sector write, then cleans up. A stop at any point leaves each file entirely old or
//! entirely new; what can be left over is leaked sectors, a chain longer than its size needs
//! ("slack"), two names for one moved file, or a stale `..`, all of which `fsck` repairs.

use crate::disk::Storage;
use crate::fs1;
use std::collections::BTreeSet;
use std::fmt;

pub const SECTOR: u64 = 512;
/// The superblock's magic number: "VCFS", three zero bytes, and the version (2).
pub const MAGIC: u64 = 0x0200_0000_5346_4356;
/// The same for version 1, the old format (`crate::fs1`).
pub const MAGIC_V1: u64 = 0x0100_0000_5346_4356;
pub const ENTRY_SIZE: usize = 64;
pub const ENTRIES_PER_SECTOR: usize = 8;
pub const NAME_MAX: usize = 31;
pub const FAT_PER_SECTOR: u64 = 128;
pub const FAT_FREE: u32 = 0;
pub const FAT_RESERVED: u32 = 0xFFFF_FFFE;
pub const FAT_END: u32 = 0xFFFF_FFFF;
pub const MAX_SECTORS: u64 = 0xFFFF_FFFD;
pub const PATH_MAX: usize = 256;
/// Longest walk up or down the tree before it is called damaged (a loop, in practice).
pub const WALK_MAX: usize = 64;
pub const F_DIR: u8 = 1;
pub const F_EXEC: u8 = 2;
pub const F_RO: u8 = 4;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FsError {
    /// The disk has no superblock (it was never formatted).
    NoFs,
    /// The disk holds a version 1 file system.
    OldFormat,
    /// The superblock, FAT or a directory is inconsistent.
    Damaged(String),
    NotFound(String),
    Exists(String),
    NotDir(String),
    IsDir(String),
    NotEmpty(String),
    ReadOnly(String),
    /// Not enough free sectors.
    Full,
    BadName(String),
    BadPath(String),
    /// The disk is too small.
    BadSize(String),
    /// Moving a directory into itself.
    MoveIntoSelf(String),
    Io(String),
}

impl fmt::Display for FsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FsError::NoFs => write!(f, "no file system on this disk (format it with mkfs)"),
            FsError::OldFormat => write!(
                f,
                "this disk has a version 1 file system (convert it with `pebble fs upgrade OLD NEW`)"
            ),
            FsError::Damaged(why) => write!(f, "the file system is damaged: {why}"),
            FsError::NotFound(n) => write!(f, "no such file or directory '{n}'"),
            FsError::Exists(n) => write!(f, "'{n}' already exists"),
            FsError::NotDir(n) => write!(f, "'{n}' is not a directory"),
            FsError::IsDir(n) => write!(f, "'{n}' is a directory"),
            FsError::NotEmpty(n) => write!(f, "directory '{n}' is not empty"),
            FsError::ReadOnly(n) => write!(f, "'{n}' is read-only"),
            FsError::Full => write!(f, "the disk is full"),
            FsError::BadName(n) => write!(
                f,
                "bad file name '{n}' (1 to {NAME_MAX} of letters, digits and . _ -, starting with a letter or _)"
            ),
            FsError::BadPath(why) => write!(f, "bad path: {why}"),
            FsError::BadSize(why) => write!(f, "{why}"),
            FsError::MoveIntoSelf(n) => write!(f, "cannot move '{n}' into itself"),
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

fn check_name(name: &str) -> Result<(), FsError> {
    if valid_name(name) { Ok(()) } else { Err(FsError::BadName(name.to_string())) }
}

/// `t` (Unix seconds) as `YYYY-MM-DD HH:MM`, in UTC.
pub fn format_time(t: u64) -> String {
    let (days, secs) = (t / 86400, t % 86400);
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + u64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02} {:02}:{:02}", secs / 3600, secs % 3600 / 60)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub first: u32,
    pub flags: u8,
    pub size: u64,
    pub mtime: u64,
    pub ctime: u64,
}

fn u32_at(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(b[off..off + 4].try_into().unwrap())
}

fn u64_at(b: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(b[off..off + 8].try_into().unwrap())
}

impl Entry {
    pub fn is_dir(&self) -> bool {
        self.flags & F_DIR != 0
    }
    pub fn is_exec(&self) -> bool {
        self.flags & F_EXEC != 0
    }
    pub fn is_readonly(&self) -> bool {
        self.flags & F_RO != 0
    }
    /// Sectors the data occupies (a directory's size is 0, so this is 0 for one).
    pub fn sectors(&self) -> u64 {
        self.size.div_ceil(SECTOR)
    }

    fn encode(&self) -> [u8; ENTRY_SIZE] {
        let mut b = [0u8; ENTRY_SIZE];
        b[..self.name.len()].copy_from_slice(self.name.as_bytes());
        b[32..36].copy_from_slice(&self.first.to_le_bytes());
        b[36] = self.flags;
        b[40..48].copy_from_slice(&self.size.to_le_bytes());
        b[48..56].copy_from_slice(&self.mtime.to_le_bytes());
        b[56..64].copy_from_slice(&self.ctime.to_le_bytes());
        b
    }

    /// `None` for a free slot (first byte 0).
    fn decode(b: &[u8]) -> Option<Entry> {
        if b[0] == 0 {
            return None;
        }
        let n = b[..32].iter().position(|c| *c == 0).unwrap_or(32);
        Some(Entry {
            name: String::from_utf8_lossy(&b[..n]).to_string(),
            first: u32_at(b, 32),
            flags: b[36],
            size: u64_at(b, 40),
            mtime: u64_at(b, 48),
            ctime: u64_at(b, 56),
        })
    }
}

/// One slot of a directory, free or not.
#[derive(Debug, Clone)]
struct Slot {
    sector: u32,
    idx: usize,
    entry: Option<Entry>,
}

/// What a path names.
struct Found {
    entry: Entry,
    /// Where its directory entry is (`None` for the root, which has none).
    slot: Option<(u32, usize)>,
    /// The directory it is in.
    parent: u32,
}

/// One thing `fsck` found. `crash` is true for what a stop in the middle of an operation can
/// leave behind by itself (a leak, slack, a half-done move, a stale `..`); false means the disk
/// was damaged some other way.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub msg: String,
    pub crash: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Report {
    pub findings: Vec<Finding>,
    pub files: u64,
    /// Directories, the root included.
    pub dirs: u64,
}

/// A mounted file system. The FAT is held in memory and every change to it is written through,
/// one FAT sector at a time.
pub struct Fs<'a> {
    disk: &'a mut dyn Storage,
    total: u64,
    fat_sectors: u64,
    root: u32,
    fat: Vec<u32>,
    time: Option<u64>,
}

enum Chain {
    /// The sectors the file uses, and how many more the chain has than its size needs.
    Good { used: Vec<u32>, slack: usize },
    /// Some of the sectors already belong to another file.
    Shared,
    Bad(String),
}

impl<'a> Fs<'a> {
    /// Format the disk, using all of it (up to 0xFFFF_FFFD sectors). Whatever was there is lost,
    /// though only the superblock, FAT and root directory are written.
    pub fn mkfs(disk: &mut dyn Storage) -> Result<(), FsError> {
        let total = (disk.len() / SECTOR).min(MAX_SECTORS);
        let f = total.div_ceil(FAT_PER_SECTOR);
        if total < f + 3 {
            return Err(FsError::BadSize(format!(
                "a disk of {total} sectors is too small (need {} for the file system and one file)",
                f + 3
            )));
        }
        let root = f + 1;
        let mut sb = vec![0u8; SECTOR as usize];
        sb[0..8].copy_from_slice(&MAGIC.to_le_bytes());
        sb[8..16].copy_from_slice(&total.to_le_bytes());
        sb[16..24].copy_from_slice(&f.to_le_bytes());
        sb[24..32].copy_from_slice(&root.to_le_bytes());
        let mut fat = vec![FAT_FREE; (f * FAT_PER_SECTOR) as usize];
        for (i, e) in fat.iter_mut().enumerate() {
            if i as u64 <= f || i as u64 >= total {
                *e = FAT_RESERVED;
            }
        }
        fat[root as usize] = FAT_END;
        let fat_bytes: Vec<u8> = fat.iter().flat_map(|e| e.to_le_bytes()).collect();
        let mut rootdir = vec![0u8; SECTOR as usize];
        let dotdot = Entry { name: "..".into(), first: root as u32, flags: F_DIR, size: 0, mtime: 0, ctime: 0 };
        rootdir[..ENTRY_SIZE].copy_from_slice(&dotdot.encode());
        disk.write_at(0, &sb).map_err(io)?;
        disk.write_at(SECTOR, &fat_bytes).map_err(io)?;
        disk.write_at(root * SECTOR, &rootdir).map_err(io)
    }

    /// Open the file system on `disk`, checking the superblock and reading the FAT.
    pub fn mount(disk: &'a mut dyn Storage) -> Result<Fs<'a>, FsError> {
        let capacity = disk.len() / SECTOR;
        if capacity == 0 {
            return Err(FsError::NoFs);
        }
        let mut sb = vec![0u8; SECTOR as usize];
        disk.read_at(0, &mut sb).map_err(io)?;
        match u64_at(&sb, 0) {
            MAGIC => {}
            MAGIC_V1 => return Err(FsError::OldFormat),
            _ => return Err(FsError::NoFs),
        }
        let (total, f, root) = (u64_at(&sb, 8), u64_at(&sb, 16), u64_at(&sb, 24));
        let bad = |why: &str| Err(FsError::Damaged(why.to_string()));
        if total > capacity || total > MAX_SECTORS {
            return bad("the superblock's size does not fit the disk");
        }
        if f != total.div_ceil(FAT_PER_SECTOR) || root != f + 1 || total < f + 3 {
            return bad("the superblock's layout is inconsistent");
        }
        let mut raw = vec![0u8; (f * SECTOR) as usize];
        disk.read_at(SECTOR, &mut raw).map_err(io)?;
        let mut fat: Vec<u32> = raw.chunks(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect();
        fat.truncate(total as usize);
        if fat[root as usize] == FAT_FREE {
            return bad("the root directory is not allocated");
        }
        Ok(Fs { disk, total, fat_sectors: f, root: root as u32, fat, time: None })
    }

    pub fn total_sectors(&self) -> u64 {
        self.total
    }

    pub fn fat_sectors(&self) -> u64 {
        self.fat_sectors
    }

    /// The root directory's first sector. Paths are resolved relative to a directory given this way.
    pub fn root(&self) -> u32 {
        self.root
    }

    pub fn free_sectors(&self) -> u64 {
        self.fat.iter().filter(|e| **e == FAT_FREE).count() as u64
    }

    /// Use `t` (Unix seconds) as the time of every change instead of the clock.
    pub fn set_time(&mut self, t: u64) {
        self.time = Some(t);
    }

    fn now(&self) -> u64 {
        self.time.unwrap_or_else(|| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0)
        })
    }

    // ------------------------------------------------------------ sectors and the FAT

    fn rd(&mut self, sector: u64) -> Result<Vec<u8>, FsError> {
        let mut buf = vec![0u8; SECTOR as usize];
        self.disk.read_at(sector * SECTOR, &mut buf).map_err(io)?;
        Ok(buf)
    }

    fn wr(&mut self, sector: u64, data: &[u8]) -> Result<(), FsError> {
        debug_assert_eq!(data.len(), SECTOR as usize);
        self.disk.write_at(sector * SECTOR, data).map_err(io)
    }

    /// Change FAT entries, then write each FAT sector they touch once, lowest first.
    fn fat_put(&mut self, changes: &[(u32, u32)]) -> Result<(), FsError> {
        let mut touched = BTreeSet::new();
        for &(i, v) in changes {
            self.fat[i as usize] = v;
            touched.insert(i as u64 / FAT_PER_SECTOR);
        }
        for k in touched {
            let mut buf = vec![0u8; SECTOR as usize];
            for j in 0..FAT_PER_SECTOR {
                let idx = k * FAT_PER_SECTOR + j;
                let v = if idx < self.total { self.fat[idx as usize] } else { FAT_RESERVED };
                buf[(j * 4) as usize..(j * 4 + 4) as usize].copy_from_slice(&v.to_le_bytes());
            }
            self.wr(1 + k, &buf)?;
        }
        Ok(())
    }

    /// The sectors of the chain that starts at `first` (none for 0). Errors if it leaves the data
    /// area, runs into a free or reserved sector, or loops.
    fn chain(&self, first: u32) -> Result<Vec<u32>, FsError> {
        let mut v = Vec::new();
        if first == 0 {
            return Ok(v);
        }
        let mut s = first;
        loop {
            if u64::from(s) <= self.fat_sectors || u64::from(s) >= self.total {
                return Err(FsError::Damaged(format!("a chain reaches sector {s}, outside the data area")));
            }
            v.push(s);
            if v.len() as u64 > self.total {
                return Err(FsError::Damaged(format!("the chain from sector {first} loops")));
            }
            match self.fat[s as usize] {
                FAT_END => return Ok(v),
                FAT_FREE | FAT_RESERVED => {
                    return Err(FsError::Damaged(format!("the chain from sector {first} runs into free sector {s}")));
                }
                n => s = n,
            }
        }
    }

    /// The `n` lowest free sectors.
    fn alloc(&self, n: usize) -> Result<Vec<u32>, FsError> {
        let mut v = Vec::with_capacity(n);
        if n == 0 {
            return Ok(v);
        }
        for s in (self.fat_sectors + 1)..self.total {
            if self.fat[s as usize] == FAT_FREE {
                v.push(s as u32);
                if v.len() == n {
                    return Ok(v);
                }
            }
        }
        Err(FsError::Full)
    }

    fn free_chain(&mut self, first: u32) -> Result<(), FsError> {
        let ch = self.chain(first)?;
        let changes: Vec<(u32, u32)> = ch.into_iter().map(|s| (s, FAT_FREE)).collect();
        self.fat_put(&changes)
    }

    // ------------------------------------------------------------ directories

    /// Every slot of a directory except `..`, in order.
    fn slots(&mut self, dir: u32) -> Result<Vec<Slot>, FsError> {
        let chain = self.chain(dir)?;
        let mut out = Vec::new();
        for (i, &s) in chain.iter().enumerate() {
            let sec = self.rd(u64::from(s))?;
            for idx in 0..ENTRIES_PER_SECTOR {
                if i == 0 && idx == 0 {
                    continue;
                }
                let at = idx * ENTRY_SIZE;
                out.push(Slot { sector: s, idx, entry: Entry::decode(&sec[at..at + ENTRY_SIZE]) });
            }
        }
        Ok(out)
    }

    fn lookup(&mut self, dir: u32, name: &str) -> Result<Option<Slot>, FsError> {
        Ok(self.slots(dir)?.into_iter().find(|s| s.entry.as_ref().is_some_and(|e| e.name == name)))
    }

    fn free_slot(&mut self, dir: u32) -> Result<Option<(u32, usize)>, FsError> {
        Ok(self.slots(dir)?.into_iter().find(|s| s.entry.is_none()).map(|s| (s.sector, s.idx)))
    }

    /// Add a zeroed sector to the end of a directory and return its first slot. The new sector is
    /// marked before it is linked, so a stop in between leaks it and nothing worse.
    fn grow_dir(&mut self, dir: u32) -> Result<(u32, usize), FsError> {
        let chain = self.chain(dir)?;
        let last = *chain.last().ok_or_else(|| FsError::Damaged("an empty directory chain".into()))?;
        let s = self.alloc(1)?[0];
        self.wr(u64::from(s), &vec![0u8; SECTOR as usize])?;
        self.fat_put(&[(s, FAT_END)])?;
        self.fat_put(&[(last, s)])?;
        Ok((s, 0))
    }

    fn put_entry(&mut self, sector: u32, idx: usize, e: Option<&Entry>) -> Result<(), FsError> {
        let mut sec = self.rd(u64::from(sector))?;
        let at = idx * ENTRY_SIZE;
        match e {
            Some(e) => sec[at..at + ENTRY_SIZE].copy_from_slice(&e.encode()),
            None => sec[at..at + ENTRY_SIZE].fill(0),
        }
        self.wr(u64::from(sector), &sec)
    }

    /// Where a new entry goes in `dir`: its first free slot, or a new sector (needing one more free sector).
    fn slot_for_new(&mut self, dir: u32, data_sectors: usize) -> Result<(u32, usize), FsError> {
        match self.free_slot(dir)? {
            Some(x) => {
                if self.free_sectors() < data_sectors as u64 {
                    return Err(FsError::Full);
                }
                Ok(x)
            }
            None => {
                if self.free_sectors() < data_sectors as u64 + 1 {
                    return Err(FsError::Full);
                }
                self.grow_dir(dir)
            }
        }
    }

    /// The directory a directory's `..` names.
    fn dotdot(&mut self, dir: u32) -> Result<u32, FsError> {
        if u64::from(dir) <= self.fat_sectors || u64::from(dir) >= self.total {
            return Err(FsError::Damaged(format!("sector {dir} is not a directory")));
        }
        let sec = self.rd(u64::from(dir))?;
        match Entry::decode(&sec[..ENTRY_SIZE]) {
            Some(e) if e.name == ".." && e.is_dir() && u64::from(e.first) > self.fat_sectors && u64::from(e.first) < self.total => {
                Ok(e.first)
            }
            _ => Err(FsError::Damaged(format!("the directory at sector {dir} has no '..'"))),
        }
    }

    fn write_dotdot(&mut self, dir: u32, parent: u32) -> Result<(), FsError> {
        let e = Entry { name: "..".into(), first: parent, flags: F_DIR, size: 0, mtime: 0, ctime: 0 };
        self.put_entry(dir, 0, Some(&e))
    }

    // ------------------------------------------------------------ paths

    fn split(path: &str) -> Result<(bool, Vec<&str>), FsError> {
        if path.len() > PATH_MAX {
            return Err(FsError::BadPath(format!("longer than {PATH_MAX} characters")));
        }
        Ok((path.starts_with('/'), path.split('/').filter(|c| !c.is_empty()).collect()))
    }

    /// Follow `comps` down from `dir`; every one must be a directory.
    fn walk(&mut self, mut dir: u32, comps: &[&str]) -> Result<u32, FsError> {
        for c in comps {
            match *c {
                "." => {}
                ".." => dir = self.dotdot(dir)?,
                name => {
                    let slot = self.lookup(dir, name)?.ok_or_else(|| FsError::NotFound(name.to_string()))?;
                    let e = slot.entry.expect("lookup returns used slots");
                    if !e.is_dir() {
                        return Err(FsError::NotDir(name.to_string()));
                    }
                    dir = e.first;
                }
            }
        }
        Ok(dir)
    }

    /// The directory a new or removed name lives in, and the name.
    fn locate_parent(&mut self, path: &str, cwd: u32) -> Result<(u32, String), FsError> {
        let (abs, comps) = Self::split(path)?;
        let start = if abs { self.root } else { cwd };
        let (last, init) = comps.split_last().ok_or_else(|| FsError::BadPath("a name is needed".into()))?;
        if *last == "." || *last == ".." {
            return Err(FsError::BadPath(format!("'{last}' is not a name")));
        }
        Ok((self.walk(start, init)?, last.to_string()))
    }

    fn dir_found(&mut self, d: u32) -> Result<Found, FsError> {
        if d == self.root {
            let entry = Entry { name: "/".into(), first: self.root, flags: F_DIR, size: 0, mtime: 0, ctime: 0 };
            return Ok(Found { entry, slot: None, parent: self.root });
        }
        let p = self.dotdot(d)?;
        for s in self.slots(p)? {
            if let Some(e) = s.entry {
                if e.is_dir() && e.first == d {
                    return Ok(Found { entry: e, slot: Some((s.sector, s.idx)), parent: p });
                }
            }
        }
        Err(FsError::Damaged(format!("the directory at sector {d} is not in the directory its '..' names")))
    }

    fn find(&mut self, path: &str, cwd: u32) -> Result<Found, FsError> {
        let (abs, comps) = Self::split(path)?;
        let start = if abs { self.root } else { cwd };
        match comps.split_last() {
            Some((last, init)) if *last != "." && *last != ".." => {
                let parent = self.walk(start, init)?;
                let slot = self.lookup(parent, last)?.ok_or_else(|| FsError::NotFound(path.to_string()))?;
                Ok(Found { entry: slot.entry.expect("used"), slot: Some((slot.sector, slot.idx)), parent })
            }
            _ => {
                let d = self.walk(start, &comps)?;
                self.dir_found(d)
            }
        }
    }

    // ------------------------------------------------------------ reading

    pub fn stat(&mut self, path: &str, cwd: u32) -> Result<Entry, FsError> {
        Ok(self.find(path, cwd)?.entry)
    }

    /// The first sector of the directory `path` names, to use as a working directory.
    pub fn chdir(&mut self, path: &str, cwd: u32) -> Result<u32, FsError> {
        let f = self.find(path, cwd)?;
        if !f.entry.is_dir() {
            return Err(FsError::NotDir(path.to_string()));
        }
        Ok(f.entry.first)
    }

    /// The entries of a directory, in directory order (free slots and `..` left out).
    pub fn list(&mut self, path: &str, cwd: u32) -> Result<Vec<Entry>, FsError> {
        let f = self.find(path, cwd)?;
        if !f.entry.is_dir() {
            return Err(FsError::NotDir(path.to_string()));
        }
        Ok(self.slots(f.entry.first)?.into_iter().filter_map(|s| s.entry).collect())
    }

    /// The contents of a file.
    pub fn read(&mut self, path: &str, cwd: u32) -> Result<Vec<u8>, FsError> {
        let f = self.find(path, cwd)?;
        if f.entry.is_dir() {
            return Err(FsError::IsDir(path.to_string()));
        }
        let need = f.entry.sectors() as usize;
        let ch = self.chain(f.entry.first)?;
        if ch.len() < need {
            return Err(FsError::Damaged(format!("'{path}' is shorter on disk than its size says")));
        }
        let mut out = Vec::with_capacity(need * SECTOR as usize);
        for &s in &ch[..need] {
            out.extend(self.rd(u64::from(s))?);
        }
        out.truncate(f.entry.size as usize);
        Ok(out)
    }

    /// The path of the directory whose first sector is `dir`, found by walking up its `..`s.
    /// Fails if the directory is not where its `..` chain says (it was deleted, say), which is how
    /// a stale working directory is noticed.
    pub fn pwd(&mut self, dir: u32) -> Result<String, FsError> {
        let mut parts: Vec<String> = Vec::new();
        let mut d = dir;
        for _ in 0..=WALK_MAX {
            if d == self.root {
                parts.reverse();
                return Ok(format!("/{}", parts.join("/")));
            }
            let f = self.dir_found(d)?;
            parts.push(f.entry.name);
            d = f.parent;
        }
        Err(FsError::Damaged("the directory is nested too deeply, or its '..' chain loops".into()))
    }

    // ------------------------------------------------------------ writing

    /// Create a file, or replace one of the same name (keeping its created time and flags).
    pub fn write(&mut self, path: &str, cwd: u32, data: &[u8]) -> Result<(), FsError> {
        self.write_as(path, cwd, data, 0)
    }

    /// Like [`write`](Self::write), also setting the flags in `add` (`F_EXEC`).
    ///
    /// The new data goes in new sectors, the directory entry is rewritten in one sector write, and
    /// only then are the old sectors freed, so a replacement needs room for both copies.
    pub fn write_as(&mut self, path: &str, cwd: u32, data: &[u8], add: u8) -> Result<(), FsError> {
        let (parent, leaf) = self.locate_parent(path, cwd)?;
        check_name(&leaf)?;
        let existing = self.lookup(parent, &leaf)?;
        if let Some(e) = existing.as_ref().and_then(|s| s.entry.as_ref()) {
            if e.is_dir() {
                return Err(FsError::IsDir(path.to_string()));
            }
            if e.is_readonly() {
                return Err(FsError::ReadOnly(path.to_string()));
            }
        }
        let n = (data.len() as u64).div_ceil(SECTOR) as usize;
        let (sector, idx) = match &existing {
            Some(s) => {
                if self.free_sectors() < n as u64 {
                    return Err(FsError::Full);
                }
                (s.sector, s.idx)
            }
            None => self.slot_for_new(parent, n)?,
        };
        let sectors = self.alloc(n)?;
        for (i, &s) in sectors.iter().enumerate() {
            let mut chunk = data[i * SECTOR as usize..((i + 1) * SECTOR as usize).min(data.len())].to_vec();
            chunk.resize(SECTOR as usize, 0);
            self.wr(u64::from(s), &chunk)?;
        }
        let links: Vec<(u32, u32)> =
            sectors.iter().enumerate().map(|(i, &s)| (s, sectors.get(i + 1).copied().unwrap_or(FAT_END))).collect();
        self.fat_put(&links)?;
        let now = self.now();
        let old = existing.and_then(|s| s.entry);
        let entry = Entry {
            name: leaf,
            first: sectors.first().copied().unwrap_or(0),
            flags: old.as_ref().map_or(0, |o| o.flags) | (add & F_EXEC),
            size: data.len() as u64,
            mtime: now,
            ctime: old.as_ref().map_or(now, |o| o.ctime),
        };
        self.put_entry(sector, idx, Some(&entry))?;
        if let Some(o) = old {
            self.free_chain(o.first)?;
        }
        Ok(())
    }

    /// Add `data` to the end of a file. A chain that is longer than the size needs (what an
    /// interrupted append leaves) is used before it is extended.
    pub fn append(&mut self, path: &str, cwd: u32, data: &[u8]) -> Result<(), FsError> {
        let f = self.find(path, cwd)?;
        let (sector, idx) = f.slot.ok_or_else(|| FsError::IsDir(path.to_string()))?;
        let e = f.entry;
        if e.is_dir() {
            return Err(FsError::IsDir(path.to_string()));
        }
        if e.is_readonly() {
            return Err(FsError::ReadOnly(path.to_string()));
        }
        if data.is_empty() {
            return Ok(());
        }
        let ch = self.chain(e.first)?;
        if (ch.len() as u64) < e.sectors() {
            return Err(FsError::Damaged(format!("'{path}' is shorter on disk than its size says")));
        }
        let new_size = e.size + data.len() as u64;
        let new_n = new_size.div_ceil(SECTOR) as usize;
        let extra_n = new_n.saturating_sub(ch.len());
        if self.free_sectors() < extra_n as u64 {
            return Err(FsError::Full);
        }
        let extra = self.alloc(extra_n)?;
        let mut all = ch.clone();
        all.extend(&extra);
        let k0 = (e.size / SECTOR) as usize;
        let off = (e.size % SECTOR) as usize;
        let mut buf = Vec::new();
        if off > 0 {
            buf.extend_from_slice(&self.rd(u64::from(all[k0]))?[..off]);
        }
        buf.extend_from_slice(data);
        buf.resize(buf.len().div_ceil(SECTOR as usize) * SECTOR as usize, 0);
        for (j, chunk) in buf.chunks(SECTOR as usize).enumerate() {
            self.wr(u64::from(all[k0 + j]), chunk)?;
        }
        if extra_n > 0 {
            let links: Vec<(u32, u32)> =
                extra.iter().enumerate().map(|(i, &s)| (s, extra.get(i + 1).copied().unwrap_or(FAT_END))).collect();
            self.fat_put(&links)?;
            if let Some(&tail) = ch.last() {
                self.fat_put(&[(tail, extra[0])])?;
            }
        }
        let now = self.now();
        let entry = Entry { first: all[0], size: new_size, mtime: now, ..e };
        self.put_entry(sector, idx, Some(&entry))
    }

    /// Delete a file.
    pub fn remove(&mut self, path: &str, cwd: u32) -> Result<(), FsError> {
        let f = self.find(path, cwd)?;
        let (sector, idx) = f.slot.ok_or_else(|| FsError::IsDir(path.to_string()))?;
        if f.entry.is_dir() {
            return Err(FsError::IsDir(path.to_string()));
        }
        if f.entry.is_readonly() {
            return Err(FsError::ReadOnly(path.to_string()));
        }
        self.put_entry(sector, idx, None)?;
        self.free_chain(f.entry.first)
    }

    /// Delete an empty directory.
    pub fn rmdir(&mut self, path: &str, cwd: u32) -> Result<(), FsError> {
        let f = self.find(path, cwd)?;
        let (sector, idx) = f.slot.ok_or_else(|| FsError::BadPath("the root cannot be removed".into()))?;
        if !f.entry.is_dir() {
            return Err(FsError::NotDir(path.to_string()));
        }
        if self.slots(f.entry.first)?.iter().any(|s| s.entry.is_some()) {
            return Err(FsError::NotEmpty(path.to_string()));
        }
        self.put_entry(sector, idx, None)?;
        self.free_chain(f.entry.first)
    }

    pub fn mkdir(&mut self, path: &str, cwd: u32) -> Result<(), FsError> {
        let (parent, leaf) = self.locate_parent(path, cwd)?;
        check_name(&leaf)?;
        if self.lookup(parent, &leaf)?.is_some() {
            return Err(FsError::Exists(path.to_string()));
        }
        let (sector, idx) = self.slot_for_new(parent, 1)?;
        let s = self.alloc(1)?[0];
        let mut sec = vec![0u8; SECTOR as usize];
        let dotdot = Entry { name: "..".into(), first: parent, flags: F_DIR, size: 0, mtime: 0, ctime: 0 };
        sec[..ENTRY_SIZE].copy_from_slice(&dotdot.encode());
        self.wr(u64::from(s), &sec)?;
        self.fat_put(&[(s, FAT_END)])?;
        let now = self.now();
        let entry = Entry { name: leaf, first: s, flags: F_DIR, size: 0, mtime: now, ctime: now };
        self.put_entry(sector, idx, Some(&entry))
    }

    /// Rename or move a file or directory. If `to` names an existing directory the thing goes
    /// inside it under its own name; otherwise `to` is the new path, which must not exist.
    pub fn rename(&mut self, from: &str, to: &str, cwd: u32) -> Result<(), FsError> {
        let src = self.find(from, cwd)?;
        let (s_sector, s_idx) = src.slot.ok_or_else(|| FsError::BadPath("the root cannot be moved".into()))?;
        let (dparent, leaf) = match self.find(to, cwd) {
            Ok(f) if f.slot == src.slot => return Ok(()),
            Ok(f) if f.entry.is_dir() => (f.entry.first, src.entry.name.clone()),
            Ok(_) => return Err(FsError::Exists(to.to_string())),
            Err(FsError::NotFound(_)) => self.locate_parent(to, cwd)?,
            Err(e) => return Err(e),
        };
        check_name(&leaf)?;
        if dparent == src.parent {
            if leaf == src.entry.name {
                return Ok(());
            }
            if self.lookup(dparent, &leaf)?.is_some() {
                return Err(FsError::Exists(to.to_string()));
            }
            let e = Entry { name: leaf, ..src.entry };
            return self.put_entry(s_sector, s_idx, Some(&e));
        }
        if src.entry.is_dir() {
            let mut d = dparent;
            for _ in 0..=WALK_MAX {
                if d == src.entry.first {
                    return Err(FsError::MoveIntoSelf(from.to_string()));
                }
                if d == self.root {
                    break;
                }
                d = self.dotdot(d)?;
            }
        }
        if self.lookup(dparent, &leaf)?.is_some() {
            return Err(FsError::Exists(to.to_string()));
        }
        let (n_sector, n_idx) = self.slot_for_new(dparent, 0)?;
        let moved = Entry { name: leaf, ..src.entry };
        self.put_entry(n_sector, n_idx, Some(&moved))?;
        self.put_entry(s_sector, s_idx, None)?;
        if moved.is_dir() {
            self.write_dotdot(moved.first, dparent)?;
        }
        Ok(())
    }

    /// Set the flags in `set` and clear those in `clear` (`F_EXEC` and `F_RO` only), on a file.
    pub fn chmod(&mut self, path: &str, cwd: u32, set: u8, clear: u8) -> Result<(), FsError> {
        let f = self.find(path, cwd)?;
        if f.entry.is_dir() {
            return Err(FsError::IsDir(path.to_string()));
        }
        let (sector, idx) = f.slot.expect("a file has a slot");
        let m = F_EXEC | F_RO;
        let e = Entry { flags: (f.entry.flags | (set & m)) & !(clear & m), ..f.entry };
        self.put_entry(sector, idx, Some(&e))
    }

    /// Set a file's or directory's modified time to now, creating an empty file if there is none.
    pub fn touch(&mut self, path: &str, cwd: u32) -> Result<(), FsError> {
        match self.find(path, cwd) {
            Ok(f) => {
                let (sector, idx) = f.slot.ok_or_else(|| FsError::BadPath("the root has no time".into()))?;
                let e = Entry { mtime: self.now(), ..f.entry };
                self.put_entry(sector, idx, Some(&e))
            }
            Err(FsError::NotFound(_)) => self.write(path, cwd, &[]),
            Err(e) => Err(e),
        }
    }

    // ------------------------------------------------------------ fsck

    /// Check the whole disk and, with `fix`, repair what is found. See `docs/vcfs2.md` for the list.
    /// Fails (rather than reporting) only if the root directory itself cannot be read.
    pub fn fsck(&mut self, fix: bool) -> Result<Report, FsError> {
        let mut rep = Report { dirs: 1, ..Report::default() };
        let mut reached = vec![false; self.total as usize];
        for i in 0..=self.fat_sectors as usize {
            reached[i] = true;
            if self.fat[i] != FAT_RESERVED {
                rep.findings.push(Finding { msg: format!("FAT entry {i} should be reserved"), crash: false });
                if fix {
                    self.fat_put(&[(i as u32, FAT_RESERVED)])?;
                }
            }
        }
        for s in self.chain(self.root)? {
            reached[s as usize] = true;
        }
        let root = self.root;
        self.fsck_dir(root, root, "/", &mut reached, &mut rep, fix, 0)?;
        let leaks: Vec<u32> = ((self.fat_sectors + 1)..self.total)
            .filter(|&s| self.fat[s as usize] != FAT_FREE && !reached[s as usize])
            .map(|s| s as u32)
            .collect();
        if !leaks.is_empty() {
            rep.findings.push(Finding {
                msg: format!("{} sector(s) are in use but nothing reaches them (first: {})", leaks.len(), leaks[0]),
                crash: true,
            });
            if fix {
                let changes: Vec<(u32, u32)> = leaks.iter().map(|&s| (s, FAT_FREE)).collect();
                self.fat_put(&changes)?;
            }
        }
        Ok(rep)
    }

    fn examine(&self, e: &Entry, reached: &[bool]) -> Chain {
        if e.is_dir() {
            if e.first == 0 {
                return Chain::Bad("a directory with no sectors".into());
            }
        } else if e.sectors() == 0 {
            return if e.first == 0 { Chain::Good { used: vec![], slack: 0 } } else { Chain::Bad("an empty file with a chain".into()) };
        }
        let ch = match self.chain(e.first) {
            Ok(c) => c,
            Err(FsError::Damaged(m)) => return Chain::Bad(m),
            Err(other) => return Chain::Bad(other.to_string()),
        };
        let need = if e.is_dir() { ch.len() } else { e.sectors() as usize };
        if ch.len() < need {
            return Chain::Bad(format!("its chain has {} sector(s) but its size needs {need}", ch.len()));
        }
        if ch[..need].iter().any(|&s| reached[s as usize]) {
            return Chain::Shared;
        }
        Chain::Good { used: ch[..need].to_vec(), slack: ch.len() - need }
    }

    #[allow(clippy::too_many_arguments)]
    fn fsck_dir(
        &mut self,
        dir: u32,
        parent: u32,
        path: &str,
        reached: &mut [bool],
        rep: &mut Report,
        fix: bool,
        depth: usize,
    ) -> Result<(), FsError> {
        if depth > WALK_MAX {
            rep.findings.push(Finding { msg: format!("{path} is nested more than {WALK_MAX} deep"), crash: false });
            return Ok(());
        }
        let sec = self.rd(u64::from(dir))?;
        match Entry::decode(&sec[..ENTRY_SIZE]) {
            Some(e) if e.name == ".." && e.is_dir() => {
                if e.first != parent {
                    rep.findings.push(Finding {
                        msg: format!("'{path}..' names sector {} but the parent is sector {parent}", e.first),
                        crash: true,
                    });
                    if fix {
                        self.write_dotdot(dir, parent)?;
                    }
                }
            }
            _ => {
                rep.findings.push(Finding { msg: format!("'{path}' has no '..'"), crash: false });
                if fix {
                    self.write_dotdot(dir, parent)?;
                }
            }
        }
        let mut seen: Vec<String> = Vec::new();
        for slot in self.slots(dir)? {
            let Some(e) = slot.entry.clone() else { continue };
            let epath = format!("{path}{}", e.name);
            let verdict: Result<(Vec<u32>, usize), (String, bool)> = if !valid_name(&e.name) {
                Err((format!("'{epath}' is not a valid name"), false))
            } else if seen.contains(&e.name) {
                Err((format!("'{epath}' appears twice in its directory"), false))
            } else if e.flags & !(F_DIR | F_EXEC | F_RO) != 0 {
                Err((format!("'{epath}' has bad flags {:#x}", e.flags), false))
            } else {
                match self.examine(&e, reached) {
                    Chain::Good { used, slack } => Ok((used, slack)),
                    Chain::Shared => Err((format!("'{epath}' uses sectors that another name already owns"), true)),
                    Chain::Bad(why) => Err((format!("'{epath}': {why}"), false)),
                }
            };
            match verdict {
                Err((msg, crash)) => {
                    rep.findings.push(Finding { msg: format!("{msg} (entry dropped)"), crash });
                    if fix {
                        self.put_entry(slot.sector, slot.idx, None)?;
                    }
                }
                Ok((used, slack)) => {
                    for &s in &used {
                        reached[s as usize] = true;
                    }
                    if e.is_dir() {
                        // a directory's whole chain is "used"; the slack is always 0 for it
                        rep.dirs += 1;
                    } else {
                        rep.files += 1;
                    }
                    if slack > 0 {
                        rep.findings.push(Finding {
                            msg: format!("'{epath}' has {slack} sector(s) more than its size needs (trimmed)"),
                            crash: true,
                        });
                        if fix {
                            let last = *used.last().expect("slack implies used sectors");
                            self.fat_put(&[(last, FAT_END)])?;
                        }
                    }
                    seen.push(e.name.clone());
                    if e.is_dir() {
                        self.fsck_dir(e.first, dir, &format!("{epath}/"), reached, rep, fix, depth + 1)?;
                    }
                }
            }
        }
        Ok(())
    }
}

/// Copy every file of a version 1 file system into a freshly formatted version 2 one (`new` is
/// formatted first, so it must be a disk you are happy to erase). Files named in `exec` get the
/// executable flag; version 1 had none, so everything else comes out plain. Returns the file count.
pub fn upgrade(
    old: &mut dyn Storage,
    new: &mut dyn Storage,
    exec: &[String],
    time: Option<u64>,
) -> Result<usize, FsError> {
    let conv = |e: fs1::FsError| match e {
        fs1::FsError::NoFs => FsError::NoFs,
        fs1::FsError::Damaged(s) => FsError::Damaged(s),
        other => FsError::Io(other.to_string()),
    };
    let files: Vec<(String, Vec<u8>)> = {
        let mut o = fs1::Fs::mount(old).map_err(conv)?;
        let names: Vec<String> = o.files().map(|e| e.name.clone()).collect();
        let mut v = Vec::new();
        for n in names {
            let data = o.read(&n).map_err(conv)?;
            v.push((n, data));
        }
        v
    };
    if let Some(x) = exec.iter().find(|x| !files.iter().any(|(n, _)| n == *x)) {
        return Err(FsError::NotFound(x.clone()));
    }
    Fs::mkfs(new)?;
    let mut fs = Fs::mount(new)?;
    if let Some(t) = time {
        fs.set_time(t);
    }
    let root = fs.root();
    for (n, d) in &files {
        fs.write_as(n, root, d, if exec.contains(n) { F_EXEC } else { 0 })?;
    }
    Ok(files.len())
}
