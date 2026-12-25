//! Backing storage for the disk device (see `DISK_CMD` in `isa.rs`).
//!
//! The CPU talks to a [`Storage`]: a flat array of bytes that is read and written at byte
//! offsets. The device only ever asks for whole 512-byte sectors, so a storage's usable size is
//! its length rounded down to a whole number of sectors. [`FileDisk`] is the one `pebble` uses
//! for `--disk`; tests and embedders can supply their own.

use crate::platform::DISK_SECTOR_SIZE;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};

/// Something a disk device can sit on top of.
pub trait Storage {
    /// Size in bytes.
    fn len(&self) -> u64;
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// Fill `buf` from byte offset `off`. The device checks the range first.
    fn read_at(&mut self, off: u64, buf: &mut [u8]) -> io::Result<()>;
    /// Write `data` at byte offset `off`. The device checks the range first.
    fn write_at(&mut self, off: u64, data: &[u8]) -> io::Result<()>;
}

/// A disk image in a host file, opened for reading and writing. The size is fixed when the
/// file is opened; the device never grows it.
pub struct FileDisk {
    file: File,
    len: u64,
}

impl FileDisk {
    /// Open an existing image. It must hold at least one whole sector.
    pub fn open(path: &str) -> Result<FileDisk, String> {
        let file = OpenOptions::new().read(true).write(true).open(path).map_err(|e| format!("{path}: {e}"))?;
        let len = file.metadata().map_err(|e| format!("{path}: {e}"))?.len();
        if len < DISK_SECTOR_SIZE {
            return Err(format!("{path}: a disk image must be at least {DISK_SECTOR_SIZE} bytes (one sector)"));
        }
        Ok(FileDisk { file, len })
    }

    /// Create a new zero-filled image of `bytes` bytes (rounded up to whole sectors). Fails if
    /// the file already exists, so a disk is never overwritten by accident.
    pub fn create(path: &str, bytes: u64) -> Result<FileDisk, String> {
        let len = bytes.max(1).div_ceil(DISK_SECTOR_SIZE) * DISK_SECTOR_SIZE;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(path)
            .map_err(|e| format!("{path}: {e}"))?;
        file.set_len(len).map_err(|e| format!("{path}: {e}"))?;
        Ok(FileDisk { file, len })
    }

    /// Open `path` for the command line: use the file if it exists, or create it when `size`
    /// is given. A `size` given for an image that already exists must match it, so a typo
    /// can't silently attach the wrong disk.
    pub fn open_or_create(path: &str, size: Option<u64>) -> Result<FileDisk, String> {
        if std::path::Path::new(path).exists() {
            let d = FileDisk::open(path)?;
            if let Some(want) = size {
                let want = want.max(1).div_ceil(DISK_SECTOR_SIZE) * DISK_SECTOR_SIZE;
                if want != d.len {
                    return Err(format!("{path} already exists and is {} bytes, not {want}", d.len));
                }
            }
            Ok(d)
        } else if let Some(size) = size {
            FileDisk::create(path, size)
        } else {
            Err(format!("{path}: no such disk image (add --disk-size SIZE to create it)"))
        }
    }
}

impl Storage for FileDisk {
    fn len(&self) -> u64 {
        self.len
    }

    fn read_at(&mut self, off: u64, buf: &mut [u8]) -> io::Result<()> {
        self.file.seek(SeekFrom::Start(off))?;
        self.file.read_exact(buf)
    }

    fn write_at(&mut self, off: u64, data: &[u8]) -> io::Result<()> {
        self.file.seek(SeekFrom::Start(off))?;
        // `File` is unbuffered: the data has reached the OS when this returns
        self.file.write_all(data)
    }
}
