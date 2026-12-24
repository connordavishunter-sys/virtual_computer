//! The file system, from both sides: the host library (src/fs.rs) and the guest driver
//! (examples/lib/fs.asm, reached through the monitor). They must agree on every byte.

use std::cell::RefCell;
use std::io::{Cursor, Write};
use std::rc::Rc;
use vcomp::asm::{assemble, assemble_file};
use vcomp::cpu::Cpu;
use vcomp::disk::Storage;
use vcomp::fs::{valid_name, Fs, FsError, MAGIC};
use vcomp::isa::LOAD_ADDR;

// ---------------------------------------------------------------- helpers

/// A disk in a Vec, for the host side.
struct Mem(Vec<u8>);

impl Storage for Mem {
    fn len(&self) -> u64 {
        self.0.len() as u64
    }
    fn read_at(&mut self, off: u64, buf: &mut [u8]) -> std::io::Result<()> {
        buf.copy_from_slice(&self.0[off as usize..off as usize + buf.len()]);
        Ok(())
    }
    fn write_at(&mut self, off: u64, data: &[u8]) -> std::io::Result<()> {
        self.0[off as usize..off as usize + data.len()].copy_from_slice(data);
        Ok(())
    }
}

#[derive(Clone, Default)]
struct Buf(Rc<RefCell<Vec<u8>>>);

impl Write for Buf {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.borrow_mut().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[derive(Clone)]
struct Shared(Rc<RefCell<Vec<u8>>>);

impl Storage for Shared {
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

struct Session {
    out: String,
    disk: Vec<u8>,
}

fn monitor_image() -> Vec<u8> {
    assemble_file(concat!(env!("CARGO_MANIFEST_DIR"), "/examples/monitor.asm")).unwrap().image
}

/// Type `input` at the monitor with `disk` attached; return what it printed and the disk afterwards.
fn monitor(input: &str, disk: Vec<u8>) -> Session {
    let out = Buf::default();
    let mut cpu = Cpu::new(1 << 20, Box::new(Cursor::new(input.as_bytes().to_vec())), Box::new(out.clone()));
    let disk = Rc::new(RefCell::new(disk));
    cpu.attach_disk(Box::new(Shared(disk.clone())));
    cpu.load_image(&monitor_image()).unwrap();
    cpu.run(200_000_000).unwrap_or_else(|f| panic!("the monitor faulted: {f:?}"));
    let out = String::from_utf8_lossy(&out.0.borrow()).to_string();
    let disk = disk.borrow().clone();
    Session { out, disk }
}

fn blank(sectors: usize) -> Vec<u8> {
    vec![0; sectors * 512]
}

/// A disk formatted by the host.
fn formatted(sectors: usize, dir: u64) -> Vec<u8> {
    let mut d = Mem(blank(sectors));
    Fs::mkfs(&mut d, dir).unwrap();
    d.0
}

/// `n` bytes of the monitor's own code, which is in RAM at 0x100 and never changes: handy data
/// that the guest can `save` without typing it in.
fn code(n: usize) -> Vec<u8> {
    monitor_image()[..n].to_vec()
}

// ---------------------------------------------------------------- the host library

#[test]
fn names_follow_the_rules() {
    for ok in ["a", "_", "hello", "a.b-c_d", "A9", "_9", "abcdefghijklmno"] {
        assert!(valid_name(ok), "{ok}");
    }
    for bad in ["", "9a", "-a", ".a", "abcdefghijklmnop", "a b", "a/b", "a:b", "a@b", "a[b", "a`b", "a{b", "é"] {
        assert!(!valid_name(bad), "{bad}");
    }
}

#[test]
fn mkfs_lays_out_the_superblock_and_an_empty_directory() {
    let mut d = Mem(vec![0xAA; 100 * 512]);
    Fs::mkfs(&mut d, 2).unwrap();
    assert_eq!(&d.0[0..8], b"VCFS\0\0\0\x01");
    assert_eq!(u64::from_le_bytes(d.0[0..8].try_into().unwrap()), MAGIC);
    let word = |i: usize| u64::from_le_bytes(d.0[i * 8..i * 8 + 8].try_into().unwrap());
    assert_eq!((word(1), word(2), word(3)), (100, 2, 3), "total, directory sectors, first data sector");
    assert!(d.0[32..512].iter().all(|b| *b == 0), "the rest of the superblock is zeros");
    assert!(d.0[512..3 * 512].iter().all(|b| *b == 0), "the directory is empty");
    assert!(d.0[3 * 512..].iter().all(|b| *b == 0xAA), "file data is left alone");
    let fs = Fs::mount(&mut d).unwrap();
    assert_eq!((fs.total_sectors(), fs.free_sectors(), fs.files().count()), (100, 97, 0));
    assert!(fs.check().is_empty());
}

#[test]
fn files_round_trip_and_replace() {
    let mut d = Mem(blank(64));
    Fs::mkfs(&mut d, 1).unwrap();
    let mut fs = Fs::mount(&mut d).unwrap();
    let big: Vec<u8> = (0..1300u32).map(|i| (i * 7) as u8).collect();
    fs.write("big", &big).unwrap();
    fs.write("small", b"hi").unwrap();
    fs.write("empty", b"").unwrap();
    assert_eq!(fs.read("big").unwrap(), big);
    assert_eq!(fs.read("small").unwrap(), b"hi");
    assert_eq!(fs.read("empty").unwrap(), b"");
    assert_eq!(fs.find("big").unwrap().sectors(), 3);
    assert_eq!(fs.find("small").unwrap().start, 2 + 3, "files follow each other");
    assert_eq!(fs.free_sectors(), 64 - 2 - 3 - 1);

    fs.write("small", b"hello again").unwrap();
    assert_eq!(fs.read("small").unwrap(), b"hello again");
    assert_eq!(fs.files().count(), 3, "replaced, not added");
    assert!(fs.check().is_empty());

    // it is all on the disk: a fresh mount sees the same
    drop(fs);
    let mut fs = Fs::mount(&mut d).unwrap();
    assert_eq!(fs.read("big").unwrap(), big);
    assert_eq!(fs.files().map(|e| e.name.clone()).collect::<Vec<_>>(), ["big", "small", "empty"]);
}

#[test]
fn space_is_reused_first_fit_and_the_tail_is_zeros() {
    let mut d = Mem(vec![0xEE; 40 * 512]);
    Fs::mkfs(&mut d, 1).unwrap();
    let mut fs = Fs::mount(&mut d).unwrap();
    fs.write("a", &[1; 512]).unwrap(); // sector 2
    fs.write("b", &[2; 1024]).unwrap(); // sectors 3-4
    fs.write("c", &[3; 100]).unwrap(); // sector 5
    fs.remove("b").unwrap();
    fs.write("d", &[4; 513]).unwrap(); // two sectors: fits exactly in b's hole
    assert_eq!(fs.find("d").unwrap().start, 3);
    fs.write("e", &[5; 1]).unwrap(); // the hole is full, so it goes after c
    assert_eq!(fs.find("e").unwrap().start, 6);
    fs.remove("a").unwrap();
    fs.write("f", &[6; 512]).unwrap(); // a's old sector
    assert_eq!(fs.find("f").unwrap().start, 2);
    assert!(fs.check().is_empty());
    drop(fs);
    // the padding after "c" in its sector is zeros, not what was on the disk before
    assert!(d.0[5 * 512 + 100..6 * 512].iter().all(|b| *b == 0));
}

#[test]
fn a_replacement_may_reuse_its_own_old_sectors() {
    let mut d = Mem(blank(10));
    Fs::mkfs(&mut d, 1).unwrap(); // data sectors 2..10: eight of them
    let mut fs = Fs::mount(&mut d).unwrap();
    fs.write("x", &vec![1; 8 * 512]).unwrap();
    assert_eq!(fs.free_sectors(), 0);
    fs.write("x", &vec![2; 8 * 512]).unwrap();
    assert_eq!(fs.read("x").unwrap(), vec![2; 8 * 512]);
}

#[test]
fn errors_leave_the_disk_alone() {
    let mut d = Mem(blank(8)); // directory 1, so six data sectors
    Fs::mkfs(&mut d, 1).unwrap();
    let mut fs = Fs::mount(&mut d).unwrap();
    fs.write("keep", &[9; 600]).unwrap();
    let before = {
        drop(fs);
        d.0.clone()
    };
    let mut fs = Fs::mount(&mut d).unwrap();
    assert_eq!(fs.write("big", &vec![0; 5 * 512]), Err(FsError::Full));
    assert_eq!(fs.write("9x", b"x"), Err(FsError::BadName("9x".into())));
    assert_eq!(fs.remove("nope"), Err(FsError::NotFound("nope".into())));
    assert_eq!(fs.read("nope"), Err(FsError::NotFound("nope".into())));
    // a replacement that does not fit keeps the old file
    assert_eq!(fs.write("keep", &vec![0; 7 * 512]), Err(FsError::Full));
    drop(fs);
    assert_eq!(d.0, before);
}

#[test]
fn the_directory_fills_up() {
    let mut d = Mem(blank(64));
    Fs::mkfs(&mut d, 1).unwrap();
    let mut fs = Fs::mount(&mut d).unwrap();
    for i in 0..16 {
        fs.write(&format!("f{i}"), b"").unwrap();
    }
    assert_eq!(fs.write("one_more", b""), Err(FsError::DirFull));
    fs.write("f3", b"replaced").unwrap(); // replacing needs no new entry
    fs.remove("f7").unwrap();
    fs.write("one_more", b"fits now").unwrap();
    assert_eq!(fs.files().count(), 16);
}

#[test]
fn mount_rejects_what_it_should() {
    assert_eq!(Fs::mount(&mut Mem(blank(8))).err(), Some(FsError::NoFs));
    assert_eq!(Fs::mount(&mut Mem(vec![])).err(), Some(FsError::NoFs));
    assert!(matches!(Fs::mkfs(&mut Mem(blank(8)), 0), Err(FsError::BadSize(_))));
    assert!(matches!(Fs::mkfs(&mut Mem(blank(8)), 5), Err(FsError::BadSize(_))));
    assert!(matches!(Fs::mkfs(&mut Mem(blank(3)), 2), Err(FsError::BadSize(_))), "no room for a file");
    assert!(Fs::mkfs(&mut Mem(blank(4)), 2).is_ok());

    let good = formatted(16, 2);
    let damaged = |edit: &dyn Fn(&mut Vec<u8>)| {
        let mut d = good.clone();
        edit(&mut d);
        matches!(Fs::mount(&mut Mem(d)), Err(FsError::Damaged(_)))
    };
    assert!(damaged(&|d| d[16] = 0), "directory of 0 sectors");
    assert!(damaged(&|d| d[16] = 5), "directory of 5 sectors");
    assert!(damaged(&|d| d[24] = 9), "data does not follow the directory");
    assert!(damaged(&|d| d[8] = 99), "claims more sectors than the disk has");
    assert!(damaged(&|d| d[8] = 2), "claims fewer than the metadata needs");
    let mut wrong_version = good.clone();
    wrong_version[7] = 2;
    assert_eq!(Fs::mount(&mut Mem(wrong_version)).err(), Some(FsError::NoFs));
}

#[test]
fn check_finds_a_broken_directory() {
    let mut d = Mem(formatted(32, 1));
    let mut fs = Fs::mount(&mut d).unwrap();
    fs.write("a", &[1; 1024]).unwrap();
    fs.write("b", &[2; 512]).unwrap();
    drop(fs);
    // entries are at 512 (a) and 544 (b): make b start inside a, then past the end of the disk
    d.0[544 + 16] = 3;
    let fs = Fs::mount(&mut d).unwrap();
    assert_eq!(fs.check(), ["'a' and 'b' overlap"]);
    drop(fs);
    d.0[544 + 16] = 40;
    let fs = Fs::mount(&mut d).unwrap();
    assert_eq!(fs.check(), ["'b' (sectors 40..41) is outside the data area"]);
    drop(fs);
    d.0[544 + 16] = 0;
    let fs = Fs::mount(&mut d).unwrap();
    assert!(fs.check()[0].contains("outside the data area"), "metadata sectors are not file space");
    drop(fs);
    d.0[544..544 + 16].copy_from_slice(b"a\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0");
    d.0[544 + 16] = 4;
    let fs = Fs::mount(&mut d).unwrap();
    assert_eq!(fs.check(), ["'a' appears twice"]);
}

// ---------------------------------------------------------------- the guest, through the monitor

#[test]
fn the_monitor_says_when_there_is_no_file_system() {
    for cmd in ["ls", "cat x", "rm x", "save x 1000 4"] {
        let s = monitor(&format!("{cmd}\n"), blank(8));
        assert!(s.out.contains("no file system on this disk (try mkfs)"), "{cmd}: {}", s.out);
        assert_eq!(s.disk, blank(8), "{cmd} wrote to the disk");
    }
    // damaged: the status says so rather than "no file system"
    let mut d = formatted(8, 1);
    d[16] = 9;
    let s = monitor("ls\n", d);
    assert!(s.out.contains("the file system is damaged"), "{}", s.out);
}

#[test]
fn mkfs_in_the_monitor_matches_the_host() {
    for (sectors, dir) in [(8, 1), (64, 2), (200, 4)] {
        let s = monitor(&format!("mkfs {dir}\n"), blank(sectors));
        assert!(s.out.contains("ok\n"), "{}", s.out);
        assert_eq!(s.disk, formatted(sectors, dir as u64), "{sectors} sectors, {dir} directory sectors");
    }
    // the default is two directory sectors, and a leftover file system is wiped
    let mut old = Mem(formatted(32, 4));
    Fs::mount(&mut old).unwrap().write("x", b"data").unwrap();
    let s = monitor("mkfs\nls\n", old.0);
    assert_eq!(&s.disk[..3 * 512], &formatted(32, 2)[..3 * 512]);
    assert!(s.out.contains("> ls\n29 sectors free\n"), "the old file is gone: {}", s.out);
    for bad in ["mkfs 0", "mkfs 5", "mkfs zz"] {
        let s = monitor(&format!("{bad}\n"), blank(8));
        assert_eq!(s.disk, blank(8), "{bad} must not write");
        assert!(s.out.contains("bad size") || s.out.contains("not a number"), "{bad}: {}", s.out);
    }
    let s = monitor("mkfs 4\n", blank(5));
    assert!(s.out.contains("bad size"), "a disk with no room for a file: {}", s.out);
}

#[test]
fn ls_and_cat_read_what_the_host_wrote() {
    let mut d = Mem(blank(64));
    Fs::mkfs(&mut d, 2).unwrap();
    let mut fs = Fs::mount(&mut d).unwrap();
    fs.write("notes.txt", b"line one\nline two\n").unwrap();
    fs.write("no_newline", b"abc").unwrap();
    fs.write("bin", &[b'a', 0, 7, 200, b'z', 10]).unwrap();
    fs.write("empty", b"").unwrap();
    fs.write("long", &vec![b'x'; 1500]).unwrap();
    drop(fs);
    let s = monitor("ls\ncat notes.txt\ncat no_newline\ncat bin\ncat empty\ncat long\n", d.0);
    let o = &s.out;
    // names are padded to 16 columns; an empty file's sector is just the first data sector
    assert!(o.contains("notes.txt       18 bytes  sector 3\n"), "{o}");
    assert!(o.contains("no_newline      3 bytes  sector 4\n"), "{o}");
    assert!(o.contains("bin             6 bytes  sector 5\n"), "{o}");
    assert!(o.contains("empty           0 bytes  sector 3\n"), "{o}");
    assert!(o.contains("long            1500 bytes  sector 6\n"), "{o}");
    assert!(o.contains("> cat notes.txt\nline one\nline two\n> "), "{o}");
    assert!(o.contains("> cat no_newline\nabc\n> "), "a newline is added when the file lacks one: {o}");
    assert!(o.contains("> cat bin\na...z\n> "), "unprintable bytes are dots, a final newline is not doubled: {o}");
    assert!(o.contains("> cat empty\n> "), "an empty file prints nothing: {o}");
    assert!(o.contains(&format!("> cat long\n{}\n> ", "x".repeat(1500))), "a file longer than a sector");
    assert!(o.contains("55 sectors free\n"), "64 - 3 metadata - 1 - 1 - 1 - 0 - 3 file sectors: {o}");
}

#[test]
fn save_in_the_monitor_is_read_by_the_host() {
    let s = monitor("save mon 100 2a0\nsave tiny 100 1\n", formatted(32, 1));
    assert_eq!(s.out.matches("ok\n").count(), 2, "{}", s.out);
    let mut d = Mem(s.disk);
    let mut fs = Fs::mount(&mut d).unwrap();
    assert_eq!(fs.read("mon").unwrap(), code(0x2a0));
    assert_eq!(fs.read("tiny").unwrap(), code(1));
    assert!(fs.check().is_empty());
}

#[test]
fn the_monitor_reports_every_error_and_changes_nothing() {
    let mut d = Mem(blank(8));
    Fs::mkfs(&mut d, 1).unwrap(); // six data sectors
    Fs::mount(&mut d).unwrap().write("keep", &[7; 600]).unwrap();
    let start = d.0.clone();
    let cases = [
        ("cat nope", "no such file"),
        ("rm nope", "no such file"),
        ("cat", "missing argument"),
        ("rm", "missing argument"),
        ("save", "missing argument"),
        ("save x 100", "missing argument"),
        ("save 9x 100 4", "bad file name"),
        ("save -x 100 4", "bad file name"),
        ("save abcdefghijklmnop 100 4", "bad file name"),
        ("save x zz 4", "not a number"),
        ("save big 100 1400", "the disk is full"), // ten sectors; only four are free
        ("save keep 100 f00", "the disk is full"),  // eight; replacing frees keep's two, six in all
    ];
    for (cmd, want) in cases {
        let s = monitor(&format!("{cmd}\n"), start.clone());
        assert!(s.out.contains(want), "{cmd}: {}", s.out);
        assert_eq!(s.disk, start, "{cmd} changed the disk");
    }
    // 0x600 bytes is three sectors, which fits once keep's own two are free
    let s = monitor("save keep 100 600\ncat keep\n", start.clone());
    assert!(s.out.contains("ok\n"), "{}", s.out);
    let mut fs = Fs::mount(&mut Mem(s.disk)).unwrap().read("keep").unwrap();
    fs.truncate(8);
    assert_eq!(fs, code(8));
}

#[test]
fn a_full_directory_is_reported() {
    let mut script = String::new();
    for i in 0..16 {
        script += &format!("save f{i} 100 0\n");
    }
    script += "save f16 100 0\nsave f3 100 4\nrm f7\nsave f16 100 4\nls\n";
    let s = monitor(&script, formatted(32, 1));
    assert_eq!(s.out.matches("the directory is full").count(), 1, "{}", s.out);
    assert!(s.out.contains("f16             4 bytes"), "it fits once f7 is gone: {}", s.out);
    assert!(Fs::mount(&mut Mem(s.disk)).unwrap().check().is_empty());
}

#[test]
fn guest_and_host_agree_on_which_names_are_valid() {
    let names = [
        "a", "_", "Z9", "a.b-c_d", "9a", "-a", ".a", "abcdefghijklmno", "abcdefghijklmnop", "a/b", "a:b", "a@b",
        "a[b", "a`b", "a{b", "a~b", "a!b", "_9", "A", "z", "a0", "a9", "a/", "a:", "a.", "a-", "a_", "a,b",
    ];
    for name in names {
        let s = monitor(&format!("save {name} 100 1\n"), formatted(8, 1));
        let saved = Fs::mount(&mut Mem(s.disk)).unwrap().find(name).is_some();
        assert_eq!(saved, valid_name(name), "{name}: {}", s.out);
        assert_eq!(s.out.contains("bad file name"), !valid_name(name), "{name}: {}", s.out);
    }
}

/// One operation on a file system.
enum Op {
    Put(&'static str, usize),
    Rm(&'static str),
}

#[test]
fn the_guest_and_the_host_build_identical_disks() {
    use Op::*;
    let ops = [
        Put("alpha", 0),
        Put("beta", 1),
        Put("gamma", 511),
        Put("delta", 512),
        Put("epsilon", 513),
        Put("zeta", 1500),
        Rm("gamma"),
        Put("eta", 100),
        Put("theta", 2000),
        Rm("beta"),
        Put("eta", 1100),
        Rm("alpha"),
        Put("iota", 0),
        Put("alpha", 600),
        Put("delta", 1),
        Rm("zeta"),
        Put("kappa", 1800),
    ];
    let sectors = 40;
    let mut host = Mem(blank(sectors));
    Fs::mkfs(&mut host, 2).unwrap();
    let mut script = String::from("mkfs 2\n");
    let mut fs = Fs::mount(&mut host).unwrap();
    for op in &ops {
        match op {
            Put(name, size) => {
                fs.write(name, &code(*size)).unwrap();
                script += &format!("save {name} 100 {size:x}\n");
            }
            Rm(name) => {
                fs.remove(name).unwrap();
                script += &format!("rm {name}\n");
            }
        }
    }
    drop(fs);
    let s = monitor(&script, blank(sectors));
    assert!(!s.out.contains("full") && !s.out.contains("bad") && !s.out.contains("no such"), "{}", s.out);
    assert_eq!(s.disk, host.0, "the disk images differ");
    let fs = Fs::mount(&mut host).unwrap();
    assert!(fs.check().is_empty());
    assert_eq!(fs.files().count(), 7, "{:?}", fs.files().collect::<Vec<_>>());
}

#[test]
fn the_guest_and_the_host_agree_when_the_disk_fills_up() {
    // the same sequence on a small disk: both must fail on the same operations and leave the same bytes
    let sizes = [700usize, 1300, 600, 1500, 200, 900, 2100, 300];
    let sectors = 12; // directory 1 -> ten data sectors
    let mut host = Mem(blank(sectors));
    Fs::mkfs(&mut host, 1).unwrap();
    let mut fs = Fs::mount(&mut host).unwrap();
    let mut script = String::from("mkfs 1\n");
    let mut full = 0;
    for (i, size) in sizes.iter().enumerate() {
        let name = format!("f{}", i % 5); // names repeat, so some are replacements
        if fs.write(&name, &code(*size)) == Err(FsError::Full) {
            full += 1;
        }
        script += &format!("save {name} 100 {size:x}\n");
    }
    drop(fs);
    assert!(full > 0, "the scenario should run out of room");
    let s = monitor(&script, blank(sectors));
    assert_eq!(s.out.matches("the disk is full").count(), full, "{}", s.out);
    assert_eq!(s.disk, host.0);
}

#[test]
fn run_takes_a_file_name_or_a_sector() {
    let hello = assemble_file(concat!(env!("CARGO_MANIFEST_DIR"), "/examples/user_hello.asm")).unwrap();
    let hello = hello.image[(hello.origin - LOAD_ADDR) as usize..].to_vec();
    let mut d = Mem(blank(32));
    Fs::mkfs(&mut d, 1).unwrap();
    let mut fs = Fs::mount(&mut d).unwrap();
    fs.write("hello", &hello).unwrap(); // sector 2
    fs.write("abc", &hello).unwrap(); // a name that is also a hex number: the file wins
    fs.write("_x", &hello).unwrap();
    drop(fs);
    let s = monitor("run hello\nrun _x\nrun abc\nrun 2\nrun 0xabc\nrun nothing\nrun\n", d.0.clone());
    assert_eq!(s.out.matches("hello from the disk!\n").count(), 4, "{}", s.out);
    assert!(s.out.contains("disk: those sectors are not on the disk"), "sector 0xabc is off this disk: {}", s.out);
    assert!(s.out.contains("not a number"), "'nothing' is neither a file nor a number: {}", s.out);
    assert!(s.out.contains("missing argument"), "{}", s.out);

    // with no file system at all, run still takes sectors
    let mut raw = blank(8);
    raw[3 * 512..3 * 512 + hello.len()].copy_from_slice(&hello);
    let s = monitor("run 3\nrun hello\n", raw);
    assert_eq!(s.out.matches("hello from the disk!\n").count(), 1, "{}", s.out);
    assert!(s.out.contains("not a number"), "{}", s.out);
}

#[test]
fn a_saved_program_runs_with_run() {
    // type a small program into RAM with poke, save it as a file, and run it by name
    let prog = {
        let a = assemble(".org 0x8000\nli r1, 'K'\nst8 [r0 + CON_OUT], r1\nli r1, 10\nst8 [r0 + CON_OUT], r1\nret\n").unwrap();
        a.image[(a.origin - LOAD_ADDR) as usize..].to_vec()
    };
    assert!(prog.len() > 8 && prog.len() <= 16, "{}", prog.len());
    let hex = |b: &[u8]| b.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(" ");
    let (a, b) = prog.split_at(8); // poke takes at most 14 bytes
    let s = monitor(
        &format!("mkfs\npoke 9000 {}\npoke 9008 {}\nsave k 9000 {:x}\nrun k\nls\n", hex(a), hex(b), prog.len()),
        blank(16),
    );
    assert!(s.out.contains("> run k\nK\n> "), "{}", s.out);
    assert!(s.out.contains(&format!("k               {} bytes  sector 3\n", prog.len())), "{}", s.out);
}

// ---------------------------------------------------------------- the command line

mod cli {
    use super::*;
    use std::path::PathBuf;
    use std::process::{Command, Output};

    fn vcomp(args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_vcomp")).args(args).current_dir(env!("CARGO_MANIFEST_DIR")).output().unwrap()
    }
    fn out(o: &Output) -> String {
        String::from_utf8_lossy(&o.stdout).to_string()
    }
    fn err(o: &Output) -> String {
        String::from_utf8_lossy(&o.stderr).to_string()
    }
    fn tmp(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("vcomp-fs-{}-{name}", std::process::id()))
    }

    #[test]
    fn the_whole_cycle() {
        let img = tmp("cycle.img");
        let notes = tmp("notes.txt");
        let back = tmp("back.txt");
        for p in [&img, &back] {
            let _ = std::fs::remove_file(p);
        }
        std::fs::write(&notes, "remember the milk\n").unwrap();
        let (i, n, b) = (img.to_str().unwrap(), notes.to_str().unwrap(), back.to_str().unwrap());

        let o = vcomp(&["fs", "mkfs", i, "--size", "64K"]);
        assert!(o.status.success(), "{}", err(&o));
        assert!(out(&o).contains("128 sectors, 2 directory sector(s) (32 files), 125 free"), "{}", out(&o));
        assert_eq!(std::fs::metadata(&img).unwrap().len(), 65536);

        assert!(vcomp(&["fs", "put", i, n, "milk.txt"]).status.success());
        assert!(vcomp(&["fs", "put", i, "examples/user_hello.asm"]).status.success());
        let ls = out(&vcomp(&["fs", "ls", i]));
        assert!(ls.contains("milk.txt") && ls.contains("user_hello") && ls.contains("2 file(s), 123 of 128 sectors free"), "{ls}");

        let o = vcomp(&["fs", "get", i, "milk.txt", b]);
        assert!(o.status.success());
        assert_eq!(std::fs::read(&back).unwrap(), b"remember the milk\n");
        assert_eq!(out(&vcomp(&["fs", "get", i, "milk.txt", "-"])), "remember the milk\n");
        assert!(out(&vcomp(&["fs", "check", i])).starts_with("ok: 2 file(s)"));

        // the monitor, on the same image, sees the files and runs the program
        let o = Command::new(env!("CARGO_BIN_EXE_vcomp"))
            .args(["run", "examples/monitor.asm", "--disk", i])
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .and_then(|mut c| {
                c.stdin.take().unwrap().write_all(b"ls\ncat milk.txt\nrun user_hello\nrm milk.txt\n")?;
                c.wait_with_output()
            })
            .unwrap();
        let s = out(&o);
        assert!(s.contains("milk.txt") && s.contains("remember the milk\n") && s.contains("hello from the disk!\n"), "{s}");

        // ... and a change it made shows up on the host
        let ls = out(&vcomp(&["fs", "ls", i]));
        assert!(!ls.contains("milk.txt") && ls.contains("user_hello"), "{ls}");
        assert!(vcomp(&["fs", "rm", i, "user_hello"]).status.success());
        assert!(out(&vcomp(&["fs", "ls", i])).contains("0 file(s), 125 of 128 sectors free"));
        for p in [&img, &notes, &back] {
            let _ = std::fs::remove_file(p);
        }
    }

    #[test]
    fn mistakes_are_explained() {
        let img = tmp("err.img");
        let _ = std::fs::remove_file(&img);
        let i = img.to_str().unwrap();
        let o = vcomp(&["fs", "ls", i]);
        assert!(!o.status.success() && err(&o).contains("no such disk image"), "{}", err(&o));
        assert!(vcomp(&["fs", "mkfs", i, "--size", "16K"]).status.success());
        let o = vcomp(&["fs", "mkfs", i, "--size", "32K"]);
        assert!(err(&o).contains("already exists"), "{}", err(&o));
        let o = vcomp(&["fs", "get", i, "nope"]);
        assert!(err(&o).contains("no such file 'nope'"), "{}", err(&o));
        let o = vcomp(&["fs", "put", i, "Cargo.toml", "9bad"]);
        assert!(err(&o).contains("bad file name '9bad'"), "{}", err(&o));
        let o = vcomp(&["fs", "mkfs", i, "--dir", "9"]);
        assert!(err(&o).contains("1 to 4"), "{}", err(&o));
        let o = vcomp(&["fs", "frobnicate", i]);
        assert!(err(&o).contains("unknown fs command"), "{}", err(&o));
        assert!(!vcomp(&["fs"]).status.success());
        // a plain assembly program for the wrong address gets a warning but is stored
        let o = vcomp(&["fs", "put", i, "examples/hello.asm"]);
        assert!(o.status.success() && err(&o).contains("0x8000"), "{}", err(&o));
        // check reports a problem with a non-zero exit
        let mut d = std::fs::read(&img).unwrap();
        d[512 + 16] = 0; // hello's start sector: now inside the directory
        std::fs::write(&img, d).unwrap();
        let o = vcomp(&["fs", "check", i]);
        assert_eq!(o.status.code(), Some(1), "{}", out(&o));
        assert!(out(&o).contains("outside the data area"), "{}", out(&o));
        let _ = std::fs::remove_file(&img);
    }
}
