//! The file system from the guest side: examples/lib/fs.asm, reached through the monitor and
//! compared with the host library (src/fs.rs, tested on its own in tests/vcfs2.rs). Both must
//! build the same disk, byte for byte, and say the same things about mistakes.

use std::cell::RefCell;
use std::io::{Cursor, Write};
use std::rc::Rc;
use vcomp::asm::{assemble, assemble_file};
use vcomp::cpu::Cpu;
use vcomp::disk::Storage;
use vcomp::fs::{format_time, valid_name, Fs, FsError, F_EXEC, F_RO};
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
    monitor_with_ram(input, disk, 1 << 20)
}

fn monitor_with_ram(input: &str, disk: Vec<u8>, ram: usize) -> Session {
    let out = Buf::default();
    let mut cpu = Cpu::new(ram, Box::new(Cursor::new(input.as_bytes().to_vec())), Box::new(out.clone()));
    let disk = Rc::new(RefCell::new(disk));
    cpu.attach_disk(Box::new(Shared(disk.clone())));
    cpu.load_image(&monitor_image()).unwrap();
    cpu.run(600_000_000).unwrap_or_else(|f| panic!("the monitor faulted: {f:?}"));
    let out = String::from_utf8_lossy(&out.0.borrow()).to_string();
    let disk = disk.borrow().clone();
    Session { out, disk }
}

fn blank(sectors: usize) -> Vec<u8> {
    vec![0; sectors * 512]
}

/// A disk formatted by the host.
fn formatted(sectors: usize) -> Vec<u8> {
    let mut d = Mem(blank(sectors));
    Fs::mkfs(&mut d).unwrap();
    d.0
}

/// `n` bytes of the monitor's own code, which is in RAM at 0x100 and never changes: handy data
/// that the guest can `save` without typing it in. `save NAME 100 #n` stores exactly this.
fn code(n: usize) -> Vec<u8> {
    monitor_image()[..n].to_vec()
}

/// The time every file gets in these tests: the guest is told with `clock`, the host with set_time.
const T: u64 = 1_700_000_000;
const START: &str = "clock #1700000000\n";

/// What the monitor printed in answer to `input`: the banner, the prompts and the echo of each
/// typed line are removed.
fn replies(out: &str, input: &str) -> String {
    let banner = out.find("run:  programs load at").map(|i| out[i..].find('\n').unwrap() + i + 1).unwrap();
    let mut rest = &out[banner..];
    let mut got = String::new();
    for line in input.lines() {
        let echo = format!("> {line}\n");
        let i = rest.find(&echo).unwrap_or_else(|| panic!("no prompt for '{line}' in {out}"));
        got += &rest[..i];
        rest = &rest[i + echo.len()..];
    }
    got + rest.strip_suffix("> ").unwrap_or(rest)
}

/// Build a disk of `sectors` sectors two ways: by typing `input` at the monitor (after `mkfs`, with
/// the clock fixed), and by running `ops` on the host library. The two disks must be the same.
/// Returns what the monitor said.
fn agree(sectors: usize, input: &str, ops: impl FnOnce(&mut Fs)) -> String {
    let typed = format!("{START}mkfs\n{input}fsck\n");
    let guest = monitor(&typed, blank(sectors));
    let mut d = Mem(blank(sectors));
    Fs::mkfs(&mut d).unwrap();
    {
        let mut fs = Fs::mount(&mut d).unwrap();
        fs.set_time(T);
        ops(&mut fs);
    }
    if guest.disk != d.0 {
        let first = guest.disk.iter().zip(&d.0).position(|(a, b)| a != b).unwrap();
        panic!(
            "the disks differ, first at byte {first} (sector {}, offset {}): guest {:#04x}, host {:#04x}\n{}",
            first / 512,
            first % 512,
            guest.disk[first],
            d.0[first],
            guest.out
        );
    }
    let said = replies(&guest.out, &typed);
    let said = said.strip_prefix("ok\nok\n").unwrap_or_else(|| panic!("{said}"));
    let (said, check) = said.rsplit_once('\n').map(|(a, _)| a).unwrap_or("").rsplit_once('\n').map_or(("", said), |(a, b)| (a, b));
    assert!(check.ends_with("no problems"), "fsck found something wrong with the disk the guest built: {}", guest.out);
    if said.is_empty() { String::new() } else { format!("{said}\n") }
}

// ---------------------------------------------------------------- mkfs and mount

#[test]
fn the_monitor_says_when_there_is_no_file_system() {
    let s = monitor("ls\ncat x\nmkdir d\nsave x 100 4\npwd\ncd d\n", blank(64));
    assert_eq!(s.out.matches("no file system on this disk (try mkfs)").count(), 6, "{}", s.out);
    assert_eq!(s.disk, blank(64), "nothing was written");
    let s = monitor("ls\n", Vec::new());
    assert!(s.out.contains("no disk, or the host could not read or write the image"), "{}", s.out);
}

#[test]
fn a_version_1_disk_is_recognised_and_left_alone() {
    let mut d = blank(64);
    d[..8].copy_from_slice(b"VCFS\0\0\0\x01");
    let s = monitor("ls\nsave x 100 4\nmkdir d\n", d.clone());
    assert_eq!(s.out.matches("old version 1 file system").count(), 3, "{}", s.out);
    assert_eq!(s.disk, d);
}

#[test]
fn mkfs_in_the_monitor_matches_the_host() {
    // one FAT sector or several, and a size that is not a multiple of 128
    for sectors in [8, 64, 300, 1000, 4097] {
        let s = monitor("mkfs\n", blank(sectors));
        assert!(s.out.contains("> mkfs\nok\n"), "{sectors}: {}", s.out);
        assert_eq!(s.disk, formatted(sectors), "{sectors} sectors");
    }
}

#[test]
fn mkfs_writes_only_the_structure_and_refuses_a_disk_that_is_too_small() {
    let s = monitor("mkfs\n", vec![0xAA; 64 * 512]);
    let mut d = Mem(vec![0xAA; 64 * 512]);
    Fs::mkfs(&mut d).unwrap();
    assert_eq!(s.disk, d.0, "the data area keeps its old bytes, as on the host");
    let s = monitor("mkfs\n", blank(2));
    assert!(s.out.contains("the disk is too small to format"), "{}", s.out);
    assert_eq!(s.disk, blank(2));
}

// ---------------------------------------------------------------- looking

#[test]
fn ls_cat_cd_and_pwd_read_what_the_host_wrote() {
    let mut d = Mem(blank(256));
    Fs::mkfs(&mut d).unwrap();
    {
        let mut fs = Fs::mount(&mut d).unwrap();
        fs.set_time(T);
        let r = fs.root();
        fs.write("hello", r, b"hi there\n").unwrap();
        fs.mkdir("docs", r).unwrap();
        fs.write("docs/notes", r, b"no newline at the end").unwrap();
        fs.write_as("tool", r, b"\x01\x02", F_EXEC).unwrap();
        fs.write("locked", r, b"x").unwrap();
        fs.chmod("locked", r, F_RO, 0).unwrap();
        fs.write("empty", r, b"").unwrap();
    }
    let input = "ls\nls -l\nls docs\nls -l /docs\ncat hello\ncat /docs/notes\ncat empty\ncd docs\npwd\nls\ncat notes\ncd ..\npwd\ncd docs\ncd\npwd\nls -l hello\n";
    let s = monitor(input, d.0.clone());
    let got = replies(&s.out, input);
    let when = format_time(T);
    let want = format!(
        "hello\ndocs/\ntool\nlocked\nempty\n\
         --- {:>10} {when} hello\n\
         d--          - {when} docs/\n\
         -x- {:>10} {when} tool\n\
         --r {:>10} {when} locked\n\
         --- {:>10} {when} empty\n\
         notes\n\
         --- {:>10} {when} notes\n\
         hi there\n\
         no newline at the end\n\
         /docs\n\
         notes\n\
         no newline at the end\n\
         /\n\
         /\n\
         --- {:>10} {when} hello\n",
        9, 2, 1, 0, 21, 9
    );
    assert_eq!(got, want);
    assert_eq!(s.disk, d.0, "looking changes nothing");
}

#[test]
fn ls_dates_agree_with_the_host_over_the_calendar() {
    let times: [u64; 11] = [
        1,
        86_399,
        951_782_400,   // 2000-02-29
        1_078_012_800, // 2004-02-29
        1_709_164_800, // 2024-02-29
        1_709_251_199,
        1_700_000_000,
        4_102_444_800, // 2100-01-01
        4_107_542_400, // 2100-03-01
        32_503_680_000,
        253_402_300_799, // 9999-12-31 23:59:59
    ];
    for t in times {
        let input = format!("clock #{t}\nmkfs\nsave f 100 #3\nls -l\n");
        let s = monitor(&input, blank(64));
        let got = replies(&s.out, &input);
        assert_eq!(got, format!("ok\nok\nok\n--- {:>10} {} f\n", 3, format_time(t)), "{t}");
    }
}

// ---------------------------------------------------------------- changing: the same disk as the host

#[test]
fn files_and_directories_build_the_same_disk() {
    let c = code(2000);
    let said = agree(
        256,
        "save big 100 #1300\nsave small 100 #5\nsave empty 100 0\nmkdir a\nmkdir a/b\nsave a/b/deep 100 #700\n\
         cd a\nsave here 100 #1\nsave b/more 100 #512\nmkdir ../c\nsave ../c/x 100 #513\ncd /\nsave ./a/../a/./b/../up 100 #20\n",
        |fs| {
            let r = fs.root();
            fs.write("big", r, &c[..1300]).unwrap();
            fs.write("small", r, &c[..5]).unwrap();
            fs.write("empty", r, b"").unwrap();
            fs.mkdir("a", r).unwrap();
            fs.mkdir("a/b", r).unwrap();
            fs.write("a/b/deep", r, &c[..700]).unwrap();
            let a = fs.chdir("a", r).unwrap();
            fs.write("here", a, &c[..1]).unwrap();
            fs.write("b/more", a, &c[..512]).unwrap();
            fs.mkdir("../c", a).unwrap();
            fs.write("../c/x", a, &c[..513]).unwrap();
            fs.write("./a/../a/./b/../up", r, &c[..20]).unwrap();
        },
    );
    assert_eq!(said, "ok\n".repeat(11));
}

#[test]
fn replacing_a_file_keeps_its_created_time_and_flags_and_frees_the_old_sectors() {
    let c = code(2000);
    let said = agree(
        64,
        "save f 100 #1500\nchmod f +x\nclock #1700001000\nsave f 100 #10\nsave g 100 #600\nsave f 100 #1100\nclock #1700000000\n",
        |fs| {
            let r = fs.root();
            fs.write("f", r, &c[..1500]).unwrap();
            fs.chmod("f", r, F_EXEC, 0).unwrap();
            fs.set_time(1_700_001_000);
            fs.write("f", r, &c[..10]).unwrap();
            fs.write("g", r, &c[..600]).unwrap();
            fs.write("f", r, &c[..1100]).unwrap();
            fs.set_time(T);
        },
    );
    assert_eq!(said, "ok\n".repeat(7));
}

#[test]
fn the_directory_grows_one_sector_at_a_time() {
    // 8 entries fit in a sector and one of them is "..", so the 8th file needs a second sector
    let c = code(100);
    let mut input = String::new();
    for i in 0..20 {
        input += &format!("save f{i} 100 #{}\n", 10 + i);
    }
    agree(128, &input, |fs| {
        let r = fs.root();
        for i in 0..20 {
            fs.write(&format!("f{i}"), r, &c[..10 + i]).unwrap();
        }
    });
    // growing happens in subdirectories too, and a hole left by rm is reused before the directory grows
    let mut input = String::from("mkdir d\ncd d\n");
    for i in 0..10 {
        input += &format!("save f{i} 100 #{}\n", 1 + i);
    }
    input += "rm f2\nrm f9\nsave n1 100 #5\nsave n2 100 #6\nsave n3 100 #7\ncd /\nmkdir d/sub\n";
    agree(128, &input, |fs| {
        let r = fs.root();
        fs.mkdir("d", r).unwrap();
        let d = fs.chdir("d", r).unwrap();
        for i in 0..10 {
            fs.write(&format!("f{i}"), d, &c[..1 + i]).unwrap();
        }
        fs.remove("f2", d).unwrap();
        fs.remove("f9", d).unwrap();
        fs.write("n1", d, &c[..5]).unwrap();
        fs.write("n2", d, &c[..6]).unwrap();
        fs.write("n3", d, &c[..7]).unwrap();
        fs.mkdir("d/sub", r).unwrap();
    });
}

#[test]
fn append_extends_files_the_same_way_on_both_sides() {
    let c = code(3000);
    let said = agree(
        128,
        "save a 100 #10\nappend a 100 #10\n\
         save b 100 #512\nappend b 200 #1\n\
         save c 100 #0\nappend c 100 #700\nappend c 100 #400\n\
         save d 100 #1000\nappend d 100 #24\nappend d 100 #1500\n\
         mkdir e\nappend e/../a 100 #3\n",
        |fs| {
            let r = fs.root();
            fs.write("a", r, &c[..10]).unwrap();
            fs.append("a", r, &c[..10]).unwrap();
            fs.write("b", r, &c[..512]).unwrap();
            fs.append("b", r, &monitor_image()[0x100..0x101]).unwrap();
            fs.write("c", r, b"").unwrap();
            fs.append("c", r, &c[..700]).unwrap();
            fs.append("c", r, &c[..400]).unwrap();
            fs.write("d", r, &c[..1000]).unwrap();
            fs.append("d", r, &c[..24]).unwrap();
            fs.append("d", r, &c[..1500]).unwrap();
            fs.mkdir("e", r).unwrap();
            fs.append("e/../a", r, &c[..3]).unwrap();
        },
    );
    assert_eq!(said, "ok\n".repeat(12));
}

#[test]
fn rm_rmdir_mv_and_chmod_build_the_same_disk() {
    let c = code(1500);
    let said = agree(
        128,
        "save a 100 #700\nsave b 100 #30\nmkdir d\nmkdir d/e\nsave d/e/f 100 #1200\n\
         mv a a2\nmv b d\nmv d/b d/e/\nmv d/e/b ../d/e/b3\nmv d/e /\nmv /e d/e2\nmv a2 d/e2/f2\n\
         chmod d/e2/f2 +x\nchmod d/e2/f2 +w\nchmod d/e2/f -w\nchmod d/e2/f +x\nchmod d/e2/f -x\n\
         rm d/e2/f2\nrm d/e2/b3\nmkdir g\nrmdir g\nmv d/e2 g\nmv g/f /\n",
        |fs| {
            let r = fs.root();
            fs.write("a", r, &c[..700]).unwrap();
            fs.write("b", r, &c[..30]).unwrap();
            fs.mkdir("d", r).unwrap();
            fs.mkdir("d/e", r).unwrap();
            fs.write("d/e/f", r, &c[..1200]).unwrap();
            fs.rename("a", "a2", r).unwrap();
            fs.rename("b", "d", r).unwrap();
            fs.rename("d/b", "d/e/", r).unwrap();
            fs.rename("d/e/b", "../d/e/b3", r).unwrap();
            fs.rename("d/e", "/", r).unwrap();
            fs.rename("/e", "d/e2", r).unwrap();
            fs.rename("a2", "d/e2/f2", r).unwrap();
            fs.chmod("d/e2/f2", r, F_EXEC, 0).unwrap();
            fs.chmod("d/e2/f2", r, 0, F_RO).unwrap();
            fs.chmod("d/e2/f", r, F_RO, 0).unwrap();
            fs.chmod("d/e2/f", r, F_EXEC, 0).unwrap();
            fs.chmod("d/e2/f", r, 0, F_EXEC).unwrap();
            fs.remove("d/e2/f2", r).unwrap();
            fs.remove("d/e2/b3", r).unwrap();
            fs.mkdir("g", r).unwrap();
            fs.rmdir("g", r).unwrap();
            fs.rename("d/e2", "g", r).unwrap();
            fs.rename("g/f", "/", r).unwrap();
        },
    );
    assert_eq!(said, "ok\n".repeat(23));
}

#[test]
fn moves_into_full_directories_and_between_deep_ones() {
    let c = code(100);
    let mut input = String::from("mkdir src\nmkdir dst\nmkdir src/deep\nmkdir src/deep/er\nsave src/deep/er/f 100 #50\n");
    for i in 0..7 {
        input += &format!("save dst/x{i} 100 #{}\n", i + 1);
    }
    // dst has 7 files + .. : full. The next entry grows it.
    input += "mv src/deep dst\nmv dst/deep/er/f dst/x0f\ncd dst/deep/er\nmv ../.. /top\ncd /top/deep/er\npwd\nmv /top/deep/er /top/er2\ncd /top/er2\npwd\n";
    let said = agree(128, &input, |fs| {
        let r = fs.root();
        fs.mkdir("src", r).unwrap();
        fs.mkdir("dst", r).unwrap();
        fs.mkdir("src/deep", r).unwrap();
        fs.mkdir("src/deep/er", r).unwrap();
        fs.write("src/deep/er/f", r, &c[..50]).unwrap();
        for i in 0..7 {
            fs.write(&format!("dst/x{i}"), r, &c[..i + 1]).unwrap();
        }
        fs.rename("src/deep", "dst", r).unwrap();
        fs.rename("dst/deep/er/f", "dst/x0f", r).unwrap();
        let er = fs.chdir("dst/deep/er", r).unwrap();
        fs.rename("../..", "/top", er).unwrap();
        fs.rename("/top/deep/er", "/top/er2", r).unwrap();
    });
    assert_eq!(said.lines().filter(|l| *l != "ok").collect::<Vec<_>>(), ["/top/deep/er", "/top/er2"]);
}

// ---------------------------------------------------------------- mistakes: same words, same disk

#[test]
fn the_monitor_reports_every_error_and_changes_nothing() {
    let mut d = Mem(blank(64));
    Fs::mkfs(&mut d).unwrap();
    {
        let mut fs = Fs::mount(&mut d).unwrap();
        fs.set_time(T);
        let r = fs.root();
        fs.write("f", r, b"data").unwrap();
        fs.write("locked", r, b"x").unwrap();
        fs.chmod("locked", r, F_RO, 0).unwrap();
        fs.mkdir("d", r).unwrap();
        fs.mkdir("d/sub", r).unwrap();
        fs.write("d/x", r, b"y").unwrap();
    }
    let cases: &[(&str, &str)] = &[
        ("cat nothing", "no such file or directory"),
        ("cat nothing/x", "no such file or directory"),
        ("cat f/x", "not a directory"),
        ("cat d", "that is a directory"),
        ("cat /", "that is a directory"),
        ("ls f/x", "not a directory"),
        ("ls nothing", "no such file or directory"),
        ("cd f", "not a directory"),
        ("cd nothing", "no such file or directory"),
        ("rm nothing", "no such file or directory"),
        ("rm d", "that is a directory"),
        ("rm locked", "read-only"),
        ("rm /", "that is a directory"),
        ("rmdir f", "not a directory"),
        ("rmdir d", "the directory is not empty"),
        ("rmdir nothing", "no such file or directory"),
        ("rmdir /", "bad path"),
        ("mkdir f", "that name is already taken"),
        ("mkdir d", "that name is already taken"),
        ("mkdir nothing/x", "no such file or directory"),
        ("mkdir f/x", "not a directory"),
        ("mkdir 9x", "bad name"),
        ("mkdir .", "bad path"),
        ("mkdir ..", "bad path"),
        ("mkdir /", "bad path"),
        ("save d 100 #3", "that is a directory"),
        ("save locked 100 #3", "read-only"),
        ("save 9x 100 #3", "bad name"),
        ("save d/sub/../.. 100 #3", "bad path"),
        ("save nothing/x 100 #3", "no such file or directory"),
        ("save f/x 100 #3", "not a directory"),
        ("append nothing 100 #3", "no such file or directory"),
        ("append d 100 #3", "that is a directory"),
        ("append locked 100 #3", "read-only"),
        ("mv nothing x", "no such file or directory"),
        ("mv f f", "ok"),
        ("mv f d/x", "that name is already taken"),
        ("mv f locked", "that name is already taken"),
        ("mv d d/sub", "a directory cannot move into itself"),
        ("mv d d/sub/new", "a directory cannot move into itself"),
        ("mv f 9x", "bad name"),
        ("mv f nothing/x", "no such file or directory"),
        ("mv / x", "bad path"),
        ("chmod nothing +x", "no such file or directory"),
        ("chmod d +x", "that is a directory"),
        ("chmod / +x", "that is a directory"),
        ("chmod f +z", "chmod PATH"),
        ("run d", "that is a directory"),
        ("run f", "not executable"),
        ("run locked", "not executable"),
    ];
    for (cmd, want) in cases {
        let s = monitor(&format!("{START}{cmd}\n"), d.0.clone());
        let got = replies(&s.out, &format!("{START}{cmd}\n"));
        if *want == "ok" {
            assert_eq!(got, "ok\nok\n", "{cmd}");
        } else {
            assert!(got.starts_with("ok\n") && got[3..].contains(want), "'{cmd}' should say '{want}': {got}");
        }
        if *want != "ok" {
            assert_eq!(s.disk, d.0, "'{cmd}' changed the disk");
        }
    }
}

#[test]
fn the_guest_and_the_host_say_the_same_about_names_and_paths() {
    let long31 = "a".repeat(31);
    let long32 = "a".repeat(32);
    let names = [
        "a", "_", "hello", "a.b-c_d", "A9", "_9", "9a", "-a", ".a", "a:b", "a@b", "a[b", "a`b", "a{b", &long31, &long32, "Zz",
        "z.", "a..b", "~", "a~", "a\u{e9}",
    ];
    for name in names {
        let s = monitor(&format!("mkfs\nsave {name} 100 #3\n"), blank(64));
        let ok = s.out.matches("ok\n").count() == 2;
        assert_eq!(ok, valid_name(name), "{name}: {}", s.out);
        let bad = s.out.contains("bad name");
        assert_eq!(bad, !valid_name(name), "{name}: {}", s.out);
    }
}

// ---------------------------------------------------------------- the disk fills up

#[test]
fn the_guest_and_the_host_agree_when_the_disk_fills_up() {
    // 64 sectors: 1 superblock, 1 FAT, 1 root, 61 for data. Files of 1000 bytes take 2 sectors.
    let sectors = 64;
    let c = code(2500);
    let mut input = String::new();
    let mut host = Mem(blank(sectors));
    Fs::mkfs(&mut host).unwrap();
    let mut full = 0;
    {
        let mut fs = Fs::mount(&mut host).unwrap();
        fs.set_time(T);
        let r = fs.root();
        fs.mkdir("d", r).unwrap();
        input += "mkdir d\n";
        for i in 0..40 {
            let size = [1000, 512, 2500, 1, 0][i % 5];
            let name = format!("d/f{i}");
            input += &format!("save {name} 100 #{size}\n");
            if fs.write(&name, r, &c[..size]) == Err(FsError::Full) {
                full += 1;
            }
        }
        // replacing needs room for both copies, so a big replacement can fail where a small one fits
        for (i, size) in [2500, 2500, 10, 2500].into_iter().enumerate() {
            input += &format!("save d/f{} 100 #{size}\n", i * 5);
            if fs.write(&format!("d/f{}", i * 5), r, &c[..size]) == Err(FsError::Full) {
                full += 1;
            }
        }
        for i in 0..4 {
            input += &format!("append d/f{i} 100 #2000\n");
            if fs.append(&format!("d/f{i}"), r, &c[..2000]) == Err(FsError::Full) {
                full += 1;
            }
        }
        input += "mkdir e\nmkdir e/x\n";
        for p in ["e", "e/x"] {
            if fs.mkdir(p, r) == Err(FsError::Full) {
                full += 1;
            }
        }
    }
    assert!(full > 5, "the scenario should run out of room ({full})");
    let typed = format!("{START}mkfs\n{input}");
    let s = monitor(&typed, blank(sectors));
    assert_eq!(s.out.matches("the disk is full").count(), full, "{}", s.out);
    assert_eq!(s.disk, host.0);
}

// ---------------------------------------------------------------- the working directory

#[test]
fn a_working_directory_that_has_gone_is_noticed() {
    let input = "mkfs\nmkdir a\nmkdir a/b\ncd a/b\npwd\nrmdir /a/b\npwd\nls\ncd a\npwd\nmv /a /z\npwd\ncd /\nmv z a\ncd a\nmkdir q\nmv q /\npwd\ncd q\npwd\n";
    let s = monitor(input, blank(64));
    let got = replies(&s.out, input);
    assert_eq!(
        got,
        "ok\nok\nok\n/a/b\nok\n\
         the working directory is gone; back at /\n/\n\
         a/\n\
         /a\n\
         ok\n\
         /z\n\
         ok\n\
         ok\n\
         ok\n\
         /a\n\
         no such file or directory\n\
         /a\n",
        "{}",
        s.out
    );
}

#[test]
fn mkfs_resets_the_working_directory() {
    let s = monitor("mkfs\nmkdir a\ncd a\nmkfs\npwd\n", blank(64));
    assert!(s.out.ends_with("> pwd\n/\n> "), "{}", s.out);
}

// ---------------------------------------------------------------- run

#[test]
fn run_takes_an_executable_name_or_a_sector() {
    let hello = assemble_file(concat!(env!("CARGO_MANIFEST_DIR"), "/examples/user_hello.asm")).unwrap();
    let hello = hello.image[(hello.origin - LOAD_ADDR) as usize..].to_vec();
    let mut d = Mem(blank(64));
    Fs::mkfs(&mut d).unwrap();
    {
        let mut fs = Fs::mount(&mut d).unwrap();
        let r = fs.root();
        fs.write_as("hello", r, &hello, F_EXEC).unwrap(); // sector 3
        fs.write_as("abc", r, &hello, F_EXEC).unwrap(); // a name that is also a hex number: the file wins
        fs.write_as("_x", r, &hello, F_EXEC).unwrap();
        fs.mkdir("bin", r).unwrap();
        fs.write_as("bin/h", r, &hello, F_EXEC).unwrap();
    }
    let sec = d.0.chunks(512).position(|s| s.starts_with(&hello[..16])).unwrap();
    let input = format!("run hello\nrun _x\nrun abc\nrun {sec}\nrun 0xabc\nrun nothing\nrun\ncd bin\nrun h\nrun /hello\nrun ../hello\n");
    let s = monitor(&input, d.0.clone());
    assert_eq!(s.out.matches("hello from the disk!\n").count(), 7, "{}", s.out);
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
fn only_executable_files_run() {
    let prog = {
        let a = assemble(".org 0x8000\nli r1, 'K'\nst8 [r0 + CON_OUT], r1\nli r1, 10\nst8 [r0 + CON_OUT], r1\nret\n").unwrap();
        a.image[(a.origin - LOAD_ADDR) as usize..].to_vec()
    };
    assert!(prog.len() > 8 && prog.len() <= 16, "{}", prog.len());
    let hex = |b: &[u8]| b.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(" ");
    let (a, b) = prog.split_at(8); // poke takes at most 14 bytes
    let input = format!(
        "mkfs\npoke 9000 {}\npoke 9008 {}\nsave k 9000 {:x}\nrun k\nchmod k +x\nrun k\nls -l\nchmod k -x\nrun k\nrm k\nrun k\n",
        hex(a),
        hex(b),
        prog.len()
    );
    let s = monitor(&input, blank(16));
    assert!(s.out.contains("> run k\nnot executable (chmod PATH +x first)\n"), "{}", s.out);
    assert!(s.out.contains("> run k\nK\n> "), "{}", s.out);
    assert_eq!(s.out.matches("\nK\n").count(), 1, "{}", s.out);
    assert!(s.out.contains(&format!(" -x- {:>10} ", prog.len()).trim_start().to_string()), "{}", s.out);
    assert!(s.out.ends_with("> run k\nnot a number (hex, or #decimal)\n> "), "{}", s.out);
}

// ---------------------------------------------------------------- a bigger disk

#[test]
fn a_disk_with_several_fat_sectors_works() {
    // 40 000 sectors: 313 FAT sectors; files land beyond the first FAT sector's reach (> sector 128)
    let sectors = 40_000;
    let c = code(2500);
    let said = agree(
        sectors,
        "save a 100 #2500\nsave b 100 #700\nrm a\nsave c 100 #1500\nmkdir d\nsave d/e 100 #2500\nappend b 100 #900\n",
        |fs| {
            let r = fs.root();
            fs.write("a", r, &c[..2500]).unwrap();
            fs.write("b", r, &c[..700]).unwrap();
            fs.remove("a", r).unwrap();
            fs.write("c", r, &c[..1500]).unwrap();
            fs.mkdir("d", r).unwrap();
            fs.write("d/e", r, &c[..2500]).unwrap();
            fs.append("b", r, &c[..900]).unwrap();
        },
    );
    assert_eq!(said, "ok\n".repeat(7));
}

// ---------------------------------------------------------------- fsck

fn fat_at(sector: usize) -> usize {
    512 + sector * 4
}

fn put32(d: &mut [u8], at: usize, v: u32) {
    d[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

/// Where the entry called `name` is in the first sector of directory `dir`.
fn entry(disk: &[u8], dir: usize, name: &str) -> usize {
    (0..8)
        .map(|i| dir * 512 + i * 64)
        .find(|&o| disk[o..o + name.len()] == *name.as_bytes() && disk[o + name.len()] == 0)
        .unwrap()
}

/// The guest's `fsck` on `disk`: (the number of problems it found, everything it printed).
fn guest_fsck(disk: &[u8]) -> (usize, String) {
    let s = monitor("fsck\n", disk.to_vec());
    assert_eq!(s.disk, disk, "fsck must not write");
    let line = s.out.lines().find(|l| l.contains(" directories, ")).unwrap_or_else(|| panic!("{}", s.out));
    let n = if line.ends_with("no problems") {
        0
    } else {
        line.split(", ").nth(2).unwrap().split(' ').next().unwrap().parse().unwrap()
    };
    (n, s.out)
}

#[test]
fn fsck_finds_what_the_host_finds() {
    // a disk with some of everything: files of 0, 1 and 2 sectors, a directory with a file, an empty one
    let sectors = 256;
    let c = code(700);
    let mut d = Mem(blank(sectors));
    Fs::mkfs(&mut d).unwrap();
    let mut first = std::collections::HashMap::new();
    {
        let mut fs = Fs::mount(&mut d).unwrap();
        fs.set_time(T);
        let r = fs.root();
        fs.write("a", r, &c[..700]).unwrap();
        fs.write("b", r, &c[..30]).unwrap();
        fs.write("emp", r, b"").unwrap();
        fs.mkdir("d", r).unwrap();
        fs.write("d/x", r, &c[..600]).unwrap();
        fs.mkdir("e", r).unwrap();
        for p in ["a", "b", "d", "d/x", "e"] {
            first.insert(p, fs.stat(p, r).unwrap().first as usize);
        }
    }
    let good = d.0.clone();
        let (n, out) = guest_fsck(&good);
    assert_eq!(n, 0, "{out}");
    assert!(out.contains("4 files, 3 directories, no problems"), "{out}");

    let (fa, fd, fe) = (first["a"], first["d"], first["e"]);
    let a_last = first["a"] + 1; // `a` is two sectors, allocated one after the other
    let free = 200usize;
    type Damage = Box<dyn Fn(&mut Vec<u8>)>;
    // (F = 2 FAT sectors on this disk, so the root is sector 3)
    let cases: Vec<(&str, Damage)> = vec![
        ("a leaked sector", Box::new(move |d| put32(d, fat_at(free), 0xFFFF_FFFF))),
        ("slack after a file", Box::new(move |d| {
            put32(d, fat_at(a_last), free as u32);
            put32(d, fat_at(free), 0xFFFF_FFFF);
        })),
        ("a stale ..", Box::new(move |d| put32(d, fd * 512 + 32, fe as u32))),
        ("a missing ..", Box::new(move |d| d[fd * 512..fd * 512 + 64].fill(0))),
        ("a bad name", Box::new(move |d| {
            let o = entry(d, 3, "b");
            d[o] = b'!';
        })),
        ("a name twice", Box::new(move |d| {
            let o = entry(d, 3, "b");
            d[o] = b'a';
        })),
        ("bad flags", Box::new(move |d| {
            let o = entry(d, 3, "b");
            d[o + 36] = 0x80;
        })),
        ("shared sectors", Box::new(move |d| {
            let o = entry(d, 3, "b");
            put32(d, o + 32, fa as u32);
        })),
        ("a chain that loops", Box::new(move |d| put32(d, fat_at(a_last), fa as u32))),
        ("a chain shorter than the size", Box::new(move |d| {
            let o = entry(d, 3, "a");
            d[o + 40..o + 48].copy_from_slice(&3000u64.to_le_bytes());
        })),
        ("a chain off the disk", Box::new(move |d| put32(d, fat_at(fa), 0x0FFF_FFF0))),
        ("a chain through a free sector", Box::new(move |d| put32(d, fat_at(fa), 0))),
        ("a FAT entry that is not reserved", Box::new(|d| put32(d, fat_at(1), 0))),
        ("an empty file with a chain", Box::new(move |d| {
            put32(d, fat_at(free), 0xFFFF_FFFF);
            let o = entry(d, 3, "emp");
            put32(d, o + 32, free as u32);
        })),
        ("a directory with no sectors", Box::new(move |d| {
            let o = entry(d, 3, "d");
            put32(d, o + 32, 0);
        })),
        ("two things at once", Box::new(move |d| {
            put32(d, fat_at(free), 0xFFFF_FFFF);
            let o = entry(d, 3, "b");
            d[o + 36] = 0x40;
        })),
    ];
    for (what, damage) in &cases {
        let mut bad = good.clone();
        damage(&mut bad);
        assert_ne!(bad, good, "{what}");
        let host = {
            let mut m = Mem(bad.clone());
            let mut fs = Fs::mount(&mut m).unwrap();
            fs.fsck(false).unwrap().findings.len()
        };
        let (n, out) = guest_fsck(&bad);
        assert!(host > 0, "{what}: the host sees nothing wrong");
        assert_eq!(n, host, "{what}: guest found {n}, host {host}\n{out}");
    }
}

#[test]
fn fsck_names_the_problem_and_what_a_crash_can_cause() {
    let c = code(700);
    let mut d = Mem(blank(64));
    Fs::mkfs(&mut d).unwrap();
    {
        let mut fs = Fs::mount(&mut d).unwrap();
        let r = fs.root();
        fs.write("file", r, &c[..700]).unwrap();
        fs.mkdir("sub", r).unwrap();
    }
    let mut bad = d.0.clone();
    bad[512 + 40 * 4..512 + 40 * 4 + 4].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes()); // a leaked sector
    let (n, out) = guest_fsck(&bad);
    assert_eq!(n, 1);
    assert!(out.contains("1 sector(s) are in use but nothing reaches them (a crash can leave this); the first is 40\n"), "{out}");
    assert!(out.contains("1 problem(s); repair on the host: vcomp fs check IMAGE --fix\n"), "{out}");
    let mut bad = d.0.clone();
    let o = 2 * 512 + 64; // the entry in slot 1 of the root
    bad[o] = b'!';
    let (_, out) = guest_fsck(&bad);
    assert!(out.contains("directory at sector 2: '!ile' has a bad name\n"), "{out}");
}

#[test]
fn fsck_says_so_when_the_bitmap_will_not_fit_in_ram() {
    // 36 KiB of RAM leaves nothing above the program area (0x8000) once the stack has its share
    let s = monitor_with_ram("mkfs\nfsck\n", blank(64), 0x9000);
    assert!(s.out.contains("> fsck\nnot enough RAM for that\n"), "{}", s.out);
    let s = monitor("mkfs\nfsck\n", blank(64));
    assert!(s.out.contains("> fsck\n0 files, 1 directories, no problems\n"), "{}", s.out);
}
