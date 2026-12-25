//! A reader for ELF64 little-endian RISC-V executables: what to load where, the entry point and
//! the symbols.

pub struct Segment {
    /// Physical load address.
    pub paddr: u64,
    /// Where the bytes are in the file.
    pub offset: usize,
    pub filesz: usize,
    pub memsz: usize,
}

pub struct Elf {
    pub entry: u64,
    pub segments: Vec<Segment>,
    pub symbols: Vec<(String, u64)>,
}

/// Is this an ELF file?
pub fn is_elf(b: &[u8]) -> bool {
    b.starts_with(b"\x7fELF")
}

fn u16_at(b: &[u8], o: usize) -> Result<u64, String> {
    b.get(o..o + 2).map(|s| u16::from_le_bytes(s.try_into().unwrap()) as u64).ok_or_else(|| "ELF file is truncated".to_string())
}
fn u32_at(b: &[u8], o: usize) -> Result<u64, String> {
    b.get(o..o + 4).map(|s| u32::from_le_bytes(s.try_into().unwrap()) as u64).ok_or_else(|| "ELF file is truncated".to_string())
}
fn u64_at(b: &[u8], o: usize) -> Result<u64, String> {
    b.get(o..o + 8).map(|s| u64::from_le_bytes(s.try_into().unwrap())).ok_or_else(|| "ELF file is truncated".to_string())
}

pub fn parse(b: &[u8]) -> Result<Elf, String> {
    if !is_elf(b) {
        return Err("not an ELF file".to_string());
    }
    if b.get(4) != Some(&2) || b.get(5) != Some(&1) {
        return Err("only 64-bit little-endian ELF files are supported".to_string());
    }
    if u16_at(b, 18)? != 243 {
        return Err("the ELF file is not for RISC-V".to_string());
    }
    let entry = u64_at(b, 24)?;
    let (phoff, phentsize, phnum) = (u64_at(b, 32)? as usize, u16_at(b, 54)? as usize, u16_at(b, 56)? as usize);
    let mut segments = Vec::new();
    for i in 0..phnum {
        let h = phoff + i * phentsize;
        if u32_at(b, h)? != 1 {
            continue; // not PT_LOAD
        }
        let (offset, paddr) = (u64_at(b, h + 8)? as usize, u64_at(b, h + 24)?);
        let (filesz, memsz) = (u64_at(b, h + 32)? as usize, u64_at(b, h + 40)? as usize);
        if offset.checked_add(filesz).is_none_or(|e| e > b.len()) || memsz < filesz {
            return Err("an ELF segment runs past the end of the file".to_string());
        }
        if memsz > 0 {
            segments.push(Segment { paddr, offset, filesz, memsz });
        }
    }
    // symbols, if there is a symbol table
    let mut symbols = Vec::new();
    let (shoff, shentsize, shnum) = (u64_at(b, 40)? as usize, u16_at(b, 58)? as usize, u16_at(b, 60)? as usize);
    for i in 0..shnum {
        let h = shoff + i * shentsize;
        if u32_at(b, h + 4).ok() != Some(2) {
            continue; // not SHT_SYMTAB
        }
        let (off, size, link, entsize) = (u64_at(b, h + 24)? as usize, u64_at(b, h + 32)? as usize, u32_at(b, h + 40)? as usize, u64_at(b, h + 56)? as usize);
        let sh = shoff + link * shentsize;
        let (stroff, strsize) = (u64_at(b, sh + 24)? as usize, u64_at(b, sh + 32)? as usize);
        let strtab = b.get(stroff..stroff + strsize).ok_or("the ELF string table is truncated")?;
        let entsize = if entsize == 0 { 24 } else { entsize };
        for k in 0..size / entsize {
            let e = off + k * entsize;
            let name = u32_at(b, e)? as usize;
            let kind = b.get(e + 4).copied().unwrap_or(0) & 0xF;
            let value = u64_at(b, e + 8)?;
            if name == 0 || kind == 3 || kind == 4 {
                continue; // unnamed, section or file symbols
            }
            if let Some(end) = strtab.get(name..).and_then(|s| s.iter().position(|c| *c == 0)) {
                symbols.push((String::from_utf8_lossy(&strtab[name..name + end]).into_owned(), value));
            }
        }
    }
    Ok(Elf { entry, segments, symbols })
}
