//! VCFS v2, host side (src/fs.rs): the format, every operation, `fsck`, `upgrade`, and the crash
//! sweep that proves the ordering rules in docs/vcfs2.md.

use pebble::disk::Storage;
use pebble::fs::{
    format_time, upgrade, valid_name, Entry, Fs, FsError, Report, F_DIR, F_EXEC, F_RO, FAT_END, FAT_FREE, FAT_RESERVED,
    MAGIC,
};
use pebble::fs1;

const T: u64 = 1_000_000_000;

/// A disk in memory that can be told to fail every write after the first `limit`.
#[derive(Clone)]
struct Disk {
    data: Vec<u8>,
    writes: usize,
    limit: Option<usize>,
}

impl Disk {
    fn new(sectors: usize) -> Disk {
        Disk { data: vec![0; sectors * 512], writes: 0, limit: None }
    }
    /// A formatted disk.
    fn formatted(sectors: usize) -> Disk {
        let mut d = Disk::new(sectors);
        Fs::mkfs(&mut d).unwrap();
        d
    }
    fn sector(&self, n: usize) -> &[u8] {
        &self.data[n * 512..(n + 1) * 512]
    }
}

impl Storage for Disk {
    fn len(&self) -> u64 {
        self.data.len() as u64
    }
    fn read_at(&mut self, off: u64, buf: &mut [u8]) -> std::io::Result<()> {
        buf.copy_from_slice(&self.data[off as usize..off as usize + buf.len()]);
        Ok(())
    }
    fn write_at(&mut self, off: u64, data: &[u8]) -> std::io::Result<()> {
        if self.limit.is_some_and(|l| self.writes >= l) {
            return Err(std::io::Error::other("power cut"));
        }
        self.writes += 1;
        self.data[off as usize..off as usize + data.len()].copy_from_slice(data);
        Ok(())
    }
}

fn mount(d: &mut Disk) -> Fs<'_> {
    let mut fs = Fs::mount(d).unwrap();
    fs.set_time(T);
    fs
}

fn bytes(n: usize, seed: u8) -> Vec<u8> {
    (0..n).map(|i| (i as u8).wrapping_mul(7).wrapping_add(seed)).collect()
}

fn u32_at(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(b[off..off + 4].try_into().unwrap())
}

fn u64_at(b: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(b[off..off + 8].try_into().unwrap())
}

fn clean(fs: &mut Fs) -> Report {
    let rep = fs.fsck(false).unwrap();
    assert!(rep.findings.is_empty(), "fsck found {:?}", rep.findings);
    rep
}

fn names(fs: &mut Fs, path: &str) -> Vec<String> {
    let root = fs.root();
    fs.list(path, root).unwrap().into_iter().map(|e| e.name).collect()
}

// ---------------------------------------------------------------- the format

#[test]
fn names_follow_the_rules() {
    for ok in ["a", "_x", "hello.asm", "a-b_c.1", &"n".repeat(31)] {
        assert!(valid_name(ok), "{ok}");
    }
    for bad in ["", "9lives", ".hidden", "-x", "a b", "a/b", "..", ".", "naïve", &"n".repeat(32)] {
        assert!(!valid_name(bad), "{bad}");
    }
}

#[test]
fn times_are_formatted_in_utc() {
    assert_eq!(format_time(0), "1970-01-01 00:00");
    assert_eq!(format_time(T), "2001-09-09 01:46");
    assert_eq!(format_time(951_782_400), "2000-02-29 00:00");
    assert_eq!(format_time(4_102_444_799), "2099-12-31 23:59");
}

#[test]
fn mkfs_lays_out_the_superblock_the_fat_and_the_root() {
    let mut d = Disk::formatted(300); // 300 sectors: a 3-sector FAT (sectors 1-3), root at 4
    let sb = d.sector(0);
    assert_eq!(u64_at(sb, 0), MAGIC);
    assert_eq!(&sb[..8], b"VCFS\0\0\0\x02");
    assert_eq!((u64_at(sb, 8), u64_at(sb, 16), u64_at(sb, 24)), (300, 3, 4));
    assert!(sb[32..].iter().all(|b| *b == 0));
    let fat: Vec<u32> = (0..3 * 128).map(|i| u32_at(&d.data, 512 + i * 4)).collect();
    assert!(fat[..4].iter().all(|e| *e == FAT_RESERVED), "superblock and FAT sectors");
    assert_eq!(fat[4], FAT_END, "the root is a chain of one");
    assert!(fat[5..300].iter().all(|e| *e == FAT_FREE));
    assert!(fat[300..].iter().all(|e| *e == FAT_RESERVED), "padding after the last sector");
    let root = d.sector(4);
    assert_eq!(&root[..2], b"..");
    assert_eq!((u32_at(root, 32), root[36], u64_at(root, 40)), (4, F_DIR, 0), "the root's .. is the root");
    assert!(root[64..].iter().all(|b| *b == 0));
    let mut fs = mount(&mut d);
    assert_eq!((fs.total_sectors(), fs.fat_sectors(), fs.root(), fs.free_sectors()), (300, 3, 4, 295));
    let rep = clean(&mut fs);
    assert_eq!((rep.files, rep.dirs), (0, 1));
}

#[test]
fn a_disk_must_be_big_enough_and_formatted() {
    let mut tiny = Disk::new(3);
    assert!(matches!(Fs::mkfs(&mut tiny), Err(FsError::BadSize(_))));
    let mut ok = Disk::new(4);
    Fs::mkfs(&mut ok).unwrap();
    let mut blank = Disk::new(10);
    assert!(matches!(Fs::mount(&mut blank), Err(FsError::NoFs)));
    let mut sb_lies = Disk::formatted(10);
    sb_lies.data[8] = 200; // more sectors than the disk has
    assert!(matches!(Fs::mount(&mut sb_lies), Err(FsError::Damaged(_))));
}

#[test]
fn entries_are_64_bytes_with_the_documented_fields() {
    let mut d = Disk::formatted(64);
    {
        let mut fs = mount(&mut d);
        let root = fs.root();
        fs.write_as("a_name_of_thirty_one_characters", root, &[7; 600], F_EXEC).unwrap();
    }
    let root = d.sector(2);
    let e = &root[64..128]; // slot 1: slot 0 is ..
    assert_eq!(&e[..31], b"a_name_of_thirty_one_characters");
    assert_eq!(e[31], 0, "always NUL-terminated");
    assert_eq!((u32_at(e, 32), e[36], &e[37..40]), (3, F_EXEC, &[0u8, 0, 0][..]));
    assert_eq!((u64_at(e, 40), u64_at(e, 48), u64_at(e, 56)), (600, T, T));
    assert_eq!((u32_at(&d.data, 512 + 3 * 4), u32_at(&d.data, 512 + 4 * 4)), (4, FAT_END), "chain 3 -> 4");
}

// ---------------------------------------------------------------- files

#[test]
fn files_round_trip_replace_and_keep_their_times() {
    let mut d = Disk::formatted(128);
    let mut fs = mount(&mut d);
    let root = fs.root();
    let big = bytes(1300, 1);
    fs.write("big", root, &big).unwrap();
    fs.write("small", root, b"hi").unwrap();
    fs.write("empty", root, b"").unwrap();
    assert_eq!(fs.read("big", root).unwrap(), big);
    assert_eq!(fs.read("small", root).unwrap(), b"hi");
    assert_eq!(fs.read("empty", root).unwrap(), b"");
    assert_eq!(fs.stat("empty", root).unwrap().first, 0);
    let (b, s) = (fs.stat("big", root).unwrap(), fs.stat("small", root).unwrap());
    assert_eq!((b.first, b.sectors(), s.first), (3, 3, 6), "files follow each other from the lowest free sector");
    assert_eq!(names(&mut fs, "/"), ["big", "small", "empty"]);

    fs.set_time(T + 500);
    fs.write("small", root, b"hello again, and longer").unwrap();
    let s2 = fs.stat("small", root).unwrap();
    assert_eq!((s2.ctime, s2.mtime, s2.size), (T, T + 500, 23), "replacing keeps the created time");
    assert_eq!(fs.read("small", root).unwrap(), b"hello again, and longer");
    assert_eq!(names(&mut fs, "/").len(), 3, "replaced, not added");
    clean(&mut fs);
    drop(fs);
    let mut fs = mount(&mut d);
    assert_eq!(fs.read("big", fs.root()).unwrap(), big, "and it is all on the disk");
}

#[test]
fn a_replacement_needs_room_for_both_copies_and_a_failure_changes_nothing() {
    let mut d = Disk::formatted(10); // FAT 1 sector, root 2, data sectors 3..10: seven of them
    let mut fs = mount(&mut d);
    let root = fs.root();
    fs.write("x", root, &vec![1; 4 * 512]).unwrap();
    assert_eq!(fs.free_sectors(), 3);
    assert_eq!(fs.write("x", root, &vec![2; 4 * 512]), Err(FsError::Full), "old and new do not fit together");
    assert_eq!(fs.read("x", root).unwrap(), vec![1; 4 * 512]);
    fs.write("x", root, &vec![3; 3 * 512]).unwrap();
    assert_eq!(fs.read("x", root).unwrap(), vec![3; 3 * 512]);
    assert_eq!(fs.free_sectors(), 4, "the old sectors came back");
    assert_eq!(fs.write("y", root, &vec![0; 5 * 512]), Err(FsError::Full));
    assert_eq!(fs.stat("y", root), Err(FsError::NotFound("y".into())));
    clean(&mut fs);
    let before = d.data.clone();
    let mut fs = mount(&mut d);
    assert_eq!(fs.write("y", fs.root(), &vec![0; 5 * 512]), Err(FsError::Full));
    drop(fs);
    assert_eq!(d.data, before, "a failed write touches nothing");
}

#[test]
fn errors_name_what_went_wrong() {
    let mut d = Disk::formatted(64);
    let mut fs = mount(&mut d);
    let root = fs.root();
    fs.mkdir("d", root).unwrap();
    fs.write("f", root, b"x").unwrap();
    assert_eq!(fs.write("9x", root, b"x"), Err(FsError::BadName("9x".into())));
    assert_eq!(fs.write("d", root, b"x"), Err(FsError::IsDir("d".into())));
    assert_eq!(fs.write("f/g", root, b"x"), Err(FsError::NotDir("f".into())));
    assert_eq!(fs.write("nodir/g", root, b"x"), Err(FsError::NotFound("nodir".into())));
    assert!(matches!(fs.write("d/..", root, b"x"), Err(FsError::BadPath(_))));
    assert!(matches!(fs.write("", root, b"x"), Err(FsError::BadPath(_))));
    assert!(matches!(fs.write(&format!("{}x", "a/".repeat(130)), root, b"x"), Err(FsError::BadPath(_))));
    assert_eq!(fs.read("d", root), Err(FsError::IsDir("d".into())));
    assert_eq!(fs.read("nope", root), Err(FsError::NotFound("nope".into())));
    assert_eq!(fs.remove("d", root), Err(FsError::IsDir("d".into())));
    assert_eq!(fs.rmdir("f", root), Err(FsError::NotDir("f".into())));
    assert_eq!(fs.mkdir("f", root), Err(FsError::Exists("f".into())));
    assert!(matches!(fs.rmdir("/", root), Err(FsError::BadPath(_))));
    assert!(matches!(fs.remove("/", root), Err(FsError::IsDir(_))));
    clean(&mut fs);
}

#[test]
fn flags_protect_and_chmod_changes_them() {
    let mut d = Disk::formatted(64);
    let mut fs = mount(&mut d);
    let root = fs.root();
    fs.write("f", root, b"one").unwrap();
    assert!(!fs.stat("f", root).unwrap().is_exec());
    fs.chmod("f", root, F_EXEC | F_RO, 0).unwrap();
    let e = fs.stat("f", root).unwrap();
    assert!(e.is_exec() && e.is_readonly());
    assert_eq!(fs.write("f", root, b"two"), Err(FsError::ReadOnly("f".into())));
    assert_eq!(fs.append("f", root, b"two"), Err(FsError::ReadOnly("f".into())));
    assert_eq!(fs.remove("f", root), Err(FsError::ReadOnly("f".into())));
    fs.rename("f", "g", root).unwrap(); // renaming is not writing
    fs.chmod("g", root, 0, F_RO | F_DIR).unwrap(); // F_DIR is not one a caller may touch
    let e = fs.stat("g", root).unwrap();
    assert_eq!(e.flags, F_EXEC);
    fs.write("g", root, b"two").unwrap();
    assert_eq!(fs.stat("g", root).unwrap().flags, F_EXEC, "a replacement keeps the flags");
    fs.mkdir("d", root).unwrap();
    assert_eq!(fs.chmod("d", root, F_EXEC, 0), Err(FsError::IsDir("d".into())));
    fs.set_time(T + 9);
    fs.touch("g", root).unwrap();
    assert_eq!(fs.stat("g", root).unwrap().mtime, T + 9);
    fs.touch("new", root).unwrap();
    assert_eq!(fs.read("new", root).unwrap(), b"");
    clean(&mut fs);
}

#[test]
fn append_grows_files_across_sectors_and_fragments() {
    let mut d = Disk::formatted(128);
    let mut fs = mount(&mut d);
    let root = fs.root();
    fs.write("empty", root, b"").unwrap();
    fs.append("empty", root, b"abc").unwrap();
    assert_eq!(fs.read("empty", root).unwrap(), b"abc");
    let (mut a, mut b) = (Vec::new(), Vec::new());
    fs.write("a", root, b"").unwrap();
    fs.write("b", root, b"").unwrap();
    for i in 0..12 {
        // interleave, with chunks that land on, before and after sector boundaries
        let n = [1, 511, 512, 513, 100, 1000][i % 6];
        let (ca, cb) = (bytes(n, i as u8), bytes(n + 3, 200 + i as u8));
        fs.append("a", root, &ca).unwrap();
        fs.append("b", root, &cb).unwrap();
        a.extend(ca);
        b.extend(cb);
        assert_eq!(fs.read("a", root).unwrap(), a);
        assert_eq!(fs.read("b", root).unwrap(), b);
    }
    let ea = fs.stat("a", root).unwrap();
    assert_eq!(ea.size, a.len() as u64);
    fs.append("a", root, b"").unwrap();
    assert_eq!(fs.stat("a", root).unwrap().mtime, ea.mtime, "appending nothing changes nothing");
    clean(&mut fs);
    fs.remove("a", root).unwrap();
    fs.remove("b", root).unwrap();
    fs.remove("empty", root).unwrap();
    assert_eq!(fs.free_sectors(), 128 - 3, "everything came back");
    assert_eq!(fs.append("a", root, b"x"), Err(FsError::NotFound("a".into())));
}

#[test]
fn append_to_a_full_disk_fails_cleanly() {
    let mut d = Disk::formatted(8); // data sectors 3..8
    let mut fs = mount(&mut d);
    let root = fs.root();
    fs.write("f", root, &vec![1; 500]).unwrap();
    fs.write("g", root, &vec![2; 4 * 512]).unwrap();
    assert_eq!(fs.free_sectors(), 0);
    fs.append("f", root, &[9; 12]).unwrap(); // fits in the last sector
    assert_eq!(fs.append("f", root, &[9; 1]), Err(FsError::Full));
    assert_eq!(fs.stat("f", root).unwrap().size, 512);
    clean(&mut fs);
}

// ---------------------------------------------------------------- directories

#[test]
fn directories_nest_and_dotdot_is_real() {
    let mut d = Disk::formatted(128);
    let mut fs = mount(&mut d);
    let root = fs.root();
    fs.mkdir("a", root).unwrap();
    fs.mkdir("/a/b", root).unwrap();
    fs.mkdir("a/b/c", root).unwrap();
    fs.write("/a/b/c/deep", root, b"deep").unwrap();
    fs.write("a/top", root, b"top").unwrap();
    let (a, b, c) = (fs.chdir("/a", root).unwrap(), fs.chdir("/a/b", root).unwrap(), fs.chdir("a/b/c", root).unwrap());
    assert_eq!(fs.read("deep", c).unwrap(), b"deep");
    assert_eq!(fs.read("../../top", c).unwrap(), b"top");
    assert_eq!(fs.read("./../b/./c/deep", b).unwrap(), b"deep");
    assert_eq!(fs.read("/a/b/../../a/top", c).unwrap(), b"top");
    assert_eq!(fs.chdir("..", a).unwrap(), root);
    assert_eq!(fs.chdir("../../..", c).unwrap(), root, "the root's .. is the root");
    assert_eq!(fs.chdir("/..", c).unwrap(), root);
    assert_eq!(fs.chdir(".", c).unwrap(), c);
    assert_eq!(fs.chdir("", c).unwrap(), c, "an empty path is the working directory");
    assert_eq!(fs.pwd(root).unwrap(), "/");
    assert_eq!((fs.pwd(a).unwrap(), fs.pwd(c).unwrap()), ("/a".to_string(), "/a/b/c".to_string()));
    assert_eq!(names(&mut fs, "/a"), ["b", "top"]);
    assert_eq!(fs.stat("/a/b", root).unwrap().flags, F_DIR);
    assert_eq!(fs.chdir("/a/top", root), Err(FsError::NotDir("/a/top".into())));
    let rep = clean(&mut fs);
    assert_eq!((rep.files, rep.dirs), (2, 4));
}

#[test]
fn rmdir_wants_an_empty_directory_and_frees_everything() {
    let mut d = Disk::formatted(64);
    let mut fs = mount(&mut d);
    let root = fs.root();
    let free = fs.free_sectors();
    fs.mkdir("d", root).unwrap();
    fs.write("d/f", root, &[1; 700]).unwrap();
    assert_eq!(fs.rmdir("d", root), Err(FsError::NotEmpty("d".into())));
    fs.remove("d/f", root).unwrap();
    fs.rmdir("d", root).unwrap();
    assert_eq!(fs.free_sectors(), free);
    clean(&mut fs);
}

#[test]
fn a_directory_grows_by_a_sector_after_seven_entries() {
    let mut d = Disk::formatted(128);
    let mut fs = mount(&mut d);
    let root = fs.root();
    for i in 0..7 {
        fs.write(&format!("f{i}"), root, b"x").unwrap();
    }
    assert_eq!(fs.free_sectors(), 128 - 3 - 7, "seven fit in the root's one sector");
    fs.write("f7", root, b"x").unwrap();
    // the new directory sector is taken before the data: it is the lowest free one
    assert_eq!(fs.free_sectors(), 128 - 3 - 7 - 2);
    assert_eq!(fs.stat("f7", root).unwrap().first, 2 + 1 + 7 + 1);
    for i in 8..30 {
        fs.write(&format!("f{i}"), root, &[i as u8; 513]).unwrap();
    }
    assert_eq!(names(&mut fs, "/").len(), 30);
    for i in 0..30 {
        let n = if i < 8 { 1 } else { 513 };
        assert_eq!(fs.read(&format!("f{i}"), root).unwrap().len(), n);
    }
    let rep = clean(&mut fs);
    assert_eq!(rep.files, 30);
    // removed entries leave holes the next file fills, in directory order
    fs.remove("f3", root).unwrap();
    fs.write("late", root, b"x").unwrap();
    assert_eq!(names(&mut fs, "/")[3], "late");
    clean(&mut fs);
}

#[test]
fn rename_and_move() {
    let mut d = Disk::formatted(128);
    let mut fs = mount(&mut d);
    let root = fs.root();
    fs.mkdir("a", root).unwrap();
    fs.mkdir("b", root).unwrap();
    fs.mkdir("a/sub", root).unwrap();
    fs.write("a/f", root, b"data").unwrap();
    fs.write("a/sub/g", root, b"gee").unwrap();

    fs.rename("a/f", "a/h", root).unwrap(); // same directory: the name is rewritten in place
    assert_eq!(fs.read("a/h", root).unwrap(), b"data");
    assert_eq!(fs.rename("a/h", "a/h", root), Ok(()));
    fs.rename("a/h", "b", root).unwrap(); // into an existing directory, keeping the name
    assert_eq!(fs.read("b/h", root).unwrap(), b"data");
    assert_eq!(fs.stat("a/h", root), Err(FsError::NotFound("a/h".into())));
    fs.rename("b/h", "/a/sub/moved", root).unwrap(); // to a new name elsewhere
    assert_eq!(fs.read("a/sub/moved", root).unwrap(), b"data");

    assert_eq!(fs.rename("a/sub/moved", "b", root), Ok(()), "into an existing directory by name");
    assert_eq!(fs.read("b/moved", root).unwrap(), b"data");
    fs.write("a/clash", root, b"clash").unwrap();
    assert_eq!(fs.rename("a/clash", "/", root), Ok(()), "moves into the root");
    assert_eq!(fs.read("/clash", root).unwrap(), b"clash");
    assert_eq!(fs.rename("b", "/b", root), Ok(()), "already there: nothing to do");
    assert_eq!(fs.rename("a/sub", "/b/dirmoved", root), Ok(()), "a directory moves too");
    let sub = fs.chdir("/b/dirmoved", root).unwrap();
    assert_eq!(fs.read("g", sub).unwrap(), b"gee");
    assert_eq!(fs.pwd(sub).unwrap(), "/b/dirmoved");
    assert_eq!(fs.chdir("..", sub).unwrap(), fs.chdir("/b", root).unwrap(), "its .. was rewritten");

    assert_eq!(fs.rename("b", "/b/dirmoved/inside", root), Err(FsError::MoveIntoSelf("b".into())));
    assert_eq!(fs.rename("b", "/b/dirmoved", root), Err(FsError::MoveIntoSelf("b".into())));
    assert_eq!(fs.rename("b", "b/dirmoved/..", root), Ok(()), "that path is b itself");
    fs.write("x", root, b"1").unwrap();
    fs.write("y", root, b"2").unwrap();
    assert_eq!(fs.rename("x", "y", root), Err(FsError::Exists("y".into())), "never overwrites");
    fs.write("b/y", root, b"3").unwrap();
    assert_eq!(fs.rename("y", "b", root), Err(FsError::Exists("b".into())));
    assert!(matches!(fs.rename("/", "b/r", root), Err(FsError::BadPath(_))));
    assert_eq!(fs.rename("nope", "z", root), Err(FsError::NotFound("nope".into())));
    assert_eq!(fs.read("y", root).unwrap(), b"2");
    clean(&mut fs);
}

#[test]
fn pwd_notices_a_working_directory_that_is_gone() {
    let mut d = Disk::formatted(64);
    let mut fs = mount(&mut d);
    let root = fs.root();
    fs.mkdir("a", root).unwrap();
    fs.mkdir("a/b", root).unwrap();
    let b = fs.chdir("/a/b", root).unwrap();
    assert_eq!(fs.pwd(b).unwrap(), "/a/b");
    fs.rename("a", "renamed", root).unwrap();
    assert_eq!(fs.pwd(b).unwrap(), "/renamed/b", "a sector number survives renaming an ancestor");
    fs.rmdir("renamed/b", root).unwrap();
    assert!(matches!(fs.pwd(b), Err(FsError::Damaged(_))), "deleted");
    assert!(matches!(fs.pwd(1), Err(FsError::Damaged(_))), "not a directory at all");
    assert!(matches!(fs.pwd(10_000), Err(FsError::Damaged(_))));
}

// ---------------------------------------------------------------- big disks and old disks

#[test]
fn disks_past_65536_sectors_work() {
    let sectors = 70_000;
    let mut d = Disk::formatted(sectors);
    let mut fs = mount(&mut d);
    let root = fs.root();
    assert_eq!((fs.total_sectors(), fs.fat_sectors()), (70_000, 547), "70000 / 128, rounded up");
    assert_eq!(fs.free_sectors(), 70_000 - 548 - 1);
    // fill the first 65000 sectors so the next file lands where a 16-bit FAT could not point
    fs.write("filler", root, &vec![1; 65_000 * 512]).unwrap();
    let data = bytes(5 * 512 + 9, 3);
    fs.write("far", root, &data).unwrap();
    let e = fs.stat("far", root).unwrap();
    assert!(e.first > 65_536, "first sector {}", e.first);
    assert_eq!(fs.read("far", root).unwrap(), data);
    clean(&mut fs);
    fs.remove("filler", root).unwrap();
    clean(&mut fs);
}

#[test]
fn a_version_1_disk_is_recognised_and_can_be_upgraded() {
    let mut old = Disk::new(64);
    fs1::Fs::mkfs(&mut old, 2).unwrap();
    {
        let mut v1 = fs1::Fs::mount(&mut old).unwrap();
        v1.write("hello", b"hi there").unwrap();
        v1.write("prog", &bytes(900, 5)).unwrap();
        v1.write("empty", b"").unwrap();
    }
    assert!(matches!(Fs::mount(&mut old), Err(FsError::OldFormat)));
    let before = old.data.clone();

    let mut new = Disk::new(64);
    new.data.fill(0xAA); // upgrade formats it, whatever it held
    assert_eq!(upgrade(&mut old, &mut new, &["prog".to_string()], Some(T)), Ok(3));
    assert_eq!(old.data, before, "the old disk is only read");
    let mut fs = mount(&mut new);
    let root = fs.root();
    assert_eq!(names(&mut fs, "/"), ["hello", "prog", "empty"]);
    assert_eq!(fs.read("hello", root).unwrap(), b"hi there");
    assert_eq!(fs.read("prog", root).unwrap(), bytes(900, 5));
    assert_eq!(fs.read("empty", root).unwrap(), b"");
    assert!(fs.stat("prog", root).unwrap().is_exec());
    assert!(!fs.stat("hello", root).unwrap().is_exec());
    assert_eq!(fs.stat("hello", root).unwrap().mtime, T);
    clean(&mut fs);
    drop(fs);

    let mut again = Disk::new(64);
    assert_eq!(upgrade(&mut old, &mut again, &["nope".to_string()], None), Err(FsError::NotFound("nope".into())));
    assert_eq!(upgrade(&mut new, &mut again, &[], None), Err(FsError::NoFs), "only version 1 disks upgrade");
}

// ---------------------------------------------------------------- fsck

/// A disk with a few files for the damage tests: /a (2 sectors), /d/b (1), /d/e/c (1).
fn sample() -> Disk {
    let mut d = Disk::formatted(64);
    {
        let mut fs = mount(&mut d);
        let root = fs.root();
        fs.write("a", root, &bytes(600, 1)).unwrap();
        fs.mkdir("d", root).unwrap();
        fs.write("d/b", root, &bytes(100, 2)).unwrap();
        fs.mkdir("d/e", root).unwrap();
        fs.write("d/e/c", root, &bytes(50, 3)).unwrap();
    }
    d
}

/// Damage the disk with `hurt`, then check that `fsck` reports something, that `fix` repairs it
/// without touching `keep`, and that the disk is clean afterwards.
fn damaged(hurt: impl Fn(&mut Disk), expect: &str, crash: bool, keep: &[(&str, Vec<u8>)]) {
    let mut d = sample();
    hurt(&mut d);
    let mut fs = Fs::mount(&mut d).unwrap();
    let rep = fs.fsck(false).unwrap();
    assert!(rep.findings.iter().any(|f| f.msg.contains(expect)), "wanted '{expect}' in {:?}", rep.findings);
    if crash {
        assert!(rep.findings.iter().all(|f| f.crash), "crash flags in {:?}", rep.findings);
    } else {
        // real damage; the sectors it orphans are reported too, as the leaks they are
        assert!(rep.findings.iter().any(|f| !f.crash && f.msg.contains(expect)), "not flagged as damage: {:?}", rep.findings);
    }
    fs.fsck(true).unwrap();
    let again = fs.fsck(false).unwrap();
    assert!(again.findings.is_empty(), "after the fix: {:?}", again.findings);
    let root = fs.root();
    for (path, data) in keep {
        assert_eq!(&fs.read(path, root).unwrap(), data, "{path}");
    }
}

fn set_fat(d: &mut Disk, sector: usize, v: u32) {
    let at = 512 + sector * 4;
    d.data[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

fn entry_at(d: &Disk, dir_sector: usize, slot: usize) -> Entry {
    let mut e = [0u8; 64];
    e.copy_from_slice(&d.data[dir_sector * 512 + slot * 64..][..64]);
    // decoded through the public API's own layout
    Entry {
        name: String::from_utf8_lossy(&e[..e.iter().position(|b| *b == 0).unwrap_or(32).min(32)]).to_string(),
        first: u32_at(&e, 32),
        flags: e[36],
        size: u64_at(&e, 40),
        mtime: u64_at(&e, 48),
        ctime: u64_at(&e, 56),
    }
}

#[test]
fn a_clean_disk_is_clean_and_fsck_counts() {
    let mut d = sample();
    let mut fs = Fs::mount(&mut d).unwrap();
    let rep = clean(&mut fs);
    assert_eq!((rep.files, rep.dirs), (3, 3));
}

#[test]
fn fsck_frees_leaked_sectors() {
    let keep = [("a", bytes(600, 1)), ("d/e/c", bytes(50, 3))];
    damaged(|d| { set_fat(d, 40, FAT_END); set_fat(d, 41, 40); }, "2 sector(s) are in use", true, &keep);
}

#[test]
fn fsck_trims_slack() {
    // /a is sectors 3 -> 4; chain a third sector onto it
    let keep = [("a", bytes(600, 1))];
    damaged(|d| { set_fat(d, 4, 30); set_fat(d, 30, FAT_END); }, "more than its size needs", true, &keep);
}

#[test]
fn fsck_rewrites_a_stale_dotdot() {
    let keep = [("d/e/c", bytes(50, 3))];
    // d/e's .. should name d; make it name the root
    damaged(
        |d| {
            let e_first = entry_at(d, entry_at(d, 2, 2).first as usize, 2).first as usize;
            d.data[e_first * 512 + 32..e_first * 512 + 36].copy_from_slice(&2u32.to_le_bytes());
        },
        "names sector 2 but the parent is sector",
        true,
        &keep,
    );
}

#[test]
fn fsck_drops_the_second_of_two_names_for_one_file() {
    let mut d = sample();
    // slot 3 of the root becomes a second name for /a
    let mut dup = entry_at(&d, 2, 1);
    assert_eq!(dup.name, "a");
    dup.name = "alias".into();
    let mut raw = [0u8; 64];
    raw[..5].copy_from_slice(b"alias");
    raw[32..36].copy_from_slice(&dup.first.to_le_bytes());
    raw[40..48].copy_from_slice(&dup.size.to_le_bytes());
    d.data[2 * 512 + 3 * 64..][..64].copy_from_slice(&raw);
    let mut fs = Fs::mount(&mut d).unwrap();
    let rep = fs.fsck(false).unwrap();
    assert_eq!(rep.findings.len(), 1, "{:?}", rep.findings);
    assert!(rep.findings[0].crash && rep.findings[0].msg.contains("'/alias'"), "the later one goes");
    fs.fsck(true).unwrap();
    clean(&mut fs);
    let root = fs.root();
    assert_eq!(fs.read("a", root).unwrap(), bytes(600, 1));
    assert_eq!(fs.stat("alias", root), Err(FsError::NotFound("alias".into())));
}

#[test]
fn fsck_reports_real_damage_and_drops_what_cannot_be_read() {
    let keep = [("d/b", bytes(100, 2)), ("d/e/c", bytes(50, 3))];
    // /a's chain runs into a free sector
    damaged(|d| set_fat(d, 3, FAT_FREE), "'/a'", false, &keep);
    // /a's chain loops
    damaged(|d| set_fat(d, 4, 3), "loops", false, &keep);
    // /a's chain leaves the disk
    damaged(|d| set_fat(d, 4, 9999), "outside the data area", false, &keep);
    // /a's size claims more than its chain has
    damaged(|d| d.data[2 * 512 + 64 + 40..][..8].copy_from_slice(&5000u64.to_le_bytes()), "size needs", false, &keep);
    // a bad name, bad flags
    damaged(|d| d.data[2 * 512 + 64] = b'9', "not a valid name", false, &keep);
    damaged(|d| d.data[2 * 512 + 64 + 36] = 0x80, "bad flags", false, &keep);
    // a directory with no sectors
    damaged(|d| d.data[2 * 512 + 128 + 32..][..4].fill(0), "no sectors", false, &[("a", bytes(600, 1))]);
}

#[test]
fn fsck_repairs_a_missing_dotdot_and_the_reserved_area() {
    let keep = [("a", bytes(600, 1)), ("d/b", bytes(100, 2))];
    damaged(|d| d.data[2 * 512..2 * 512 + 64].fill(0), "no '..'", false, &keep);
    damaged(|d| set_fat(d, 0, FAT_FREE), "FAT entry 0", false, &keep);
}

// ---------------------------------------------------------------- the crash sweep

/// Run `op` on a copy of `base` and count the disk writes it makes.
fn writes_in(base: &Disk, op: &dyn Fn(&mut Fs) -> Result<(), FsError>) -> usize {
    let mut d = base.clone();
    d.writes = 0;
    {
        let mut fs = mount(&mut d);
        op(&mut fs).expect("the operation succeeds on a working disk");
    }
    d.writes
}

/// Cut the power after every possible number of writes during `op`. Each time, the disk must show
/// only what a crash may leave (`Finding::crash`), `verify` must accept what is readable, and
/// `fsck --fix` must leave a clean disk that `verify` still accepts and that takes a new file.
/// `verify(fs, writes_done, total_writes, repaired)`.
fn sweep(
    name: &str,
    base: &Disk,
    op: impl Fn(&mut Fs) -> Result<(), FsError>,
    verify: impl Fn(&mut Fs, usize, usize, bool),
) {
    let total = writes_in(base, &op);
    assert!(total > 0, "{name}: wrote nothing");
    for n in 0..=total {
        let mut d = base.clone();
        d.writes = 0;
        d.limit = Some(n);
        {
            let mut fs = mount(&mut d);
            let r = op(&mut fs);
            assert_eq!(r.is_ok(), n == total, "{name}: after {n} of {total} writes the call returned {r:?}");
        }
        d.limit = None;
        let mut fs = mount(&mut d);
        let rep = fs.fsck(false).unwrap_or_else(|e| panic!("{name} after {n}: fsck failed: {e}"));
        for f in &rep.findings {
            assert!(f.crash, "{name} after {n} of {total} writes: '{}' is not something a crash does", f.msg);
        }
        verify(&mut fs, n, total, false);
        fs.fsck(true).unwrap();
        let after = fs.fsck(false).unwrap();
        assert!(after.findings.is_empty(), "{name} after {n}: not clean after the fix: {:?}", after.findings);
        verify(&mut fs, n, total, true);
        let root = fs.root();
        fs.write("after_the_crash", root, &bytes(1500, 9)).unwrap_or_else(|e| panic!("{name} after {n}: {e}"));
        assert_eq!(fs.read("after_the_crash", root).unwrap(), bytes(1500, 9));
        let after = fs.fsck(false).unwrap();
        assert!(after.findings.is_empty(), "{name} after {n}: {:?}", after.findings);
    }
}

/// A base disk for the sweeps: 200 sectors, with a few files and directories.
fn base() -> Disk {
    let mut d = Disk::formatted(200);
    {
        let mut fs = mount(&mut d);
        let root = fs.root();
        fs.write("old", root, &bytes(1000, 1)).unwrap();
        fs.write("part", root, &bytes(700, 2)).unwrap(); // ends mid-sector
        fs.write("whole", root, &bytes(1024, 3)).unwrap(); // ends on a sector boundary
        fs.write("empty", root, b"").unwrap();
        fs.mkdir("dir", root).unwrap();
        fs.mkdir("dir/inner", root).unwrap();
        fs.write("dir/inner/deep", root, &bytes(300, 4)).unwrap();
        fs.mkdir("other", root).unwrap();
    }
    d
}

/// A base whose root directory is full (7 entries), so the next entry grows it.
fn base_full_root() -> Disk {
    let mut d = Disk::formatted(200);
    {
        let mut fs = mount(&mut d);
        let root = fs.root();
        for i in 0..7 {
            fs.write(&format!("f{i}"), root, &bytes(100 + i, i as u8)).unwrap();
        }
    }
    d
}

fn readable(fs: &mut Fs, path: &str) -> Option<Vec<u8>> {
    let root = fs.root();
    fs.read(path, root).ok()
}

/// Whole-file check: `path` reads as exactly `old`, or exactly `new` (None = absent).
fn is_old_or_new(fs: &mut Fs, path: &str, old: Option<&[u8]>, new: Option<&[u8]>, ctx: &str) {
    let got = readable(fs, path);
    assert!(got.as_deref() == old || got.as_deref() == new, "{ctx}: '{path}' is neither old nor new ({:?} bytes)", got.map(|g| g.len()));
}

fn unchanged(fs: &mut Fs, paths: &[(&str, Vec<u8>)], ctx: &str) {
    for (p, data) in paths {
        assert_eq!(readable(fs, p).as_deref(), Some(&data[..]), "{ctx}: '{p}' changed");
    }
}

#[test]
fn crash_sweep_replace_a_file() {
    let (old, new) = (bytes(1000, 1), bytes(3000, 77));
    sweep(
        "replace",
        &base(),
        |fs| { let r = fs.root(); fs.write("old", r, &bytes(3000, 77)) },
        |fs, n, t, _| {
            let ctx = format!("replace after {n}/{t}");
            is_old_or_new(fs, "old", Some(&old), Some(&new), &ctx);
            unchanged(fs, &[("part", bytes(700, 2)), ("whole", bytes(1024, 3)), ("dir/inner/deep", bytes(300, 4))], &ctx);
            let root = fs.root();
            assert_eq!(fs.stat("old", root).unwrap().ctime, T, "the created time survives");
        },
    );
}

#[test]
fn crash_sweep_create_a_file() {
    let new = bytes(2000, 5);
    sweep(
        "create",
        &base(),
        |fs| { let r = fs.root(); fs.write("fresh", r, &bytes(2000, 5)) },
        |fs, n, t, _| {
            let ctx = format!("create after {n}/{t}");
            is_old_or_new(fs, "fresh", None, Some(&new), &ctx);
            unchanged(fs, &[("old", bytes(1000, 1)), ("whole", bytes(1024, 3))], &ctx);
        },
    );
}

#[test]
fn crash_sweep_create_a_file_that_grows_the_directory() {
    let new = bytes(1200, 5);
    sweep(
        "create+grow",
        &base_full_root(),
        |fs| { let r = fs.root(); fs.write("eighth", r, &bytes(1200, 5)) },
        |fs, n, t, _| {
            let ctx = format!("create+grow after {n}/{t}");
            is_old_or_new(fs, "eighth", None, Some(&new), &ctx);
            for i in 0..7 {
                assert_eq!(readable(fs, &format!("f{i}")).unwrap(), bytes(100 + i, i as u8), "{ctx}: f{i}");
            }
        },
    );
}

#[test]
fn crash_sweep_append() {
    for (file, old_len) in [("part", 700), ("whole", 1024), ("empty", 0), ("old", 1000)] {
        let seed = match file { "part" => 2, "whole" => 3, "old" => 1, _ => 0 };
        let old = bytes(old_len, seed);
        let add = bytes(1300, 99);
        let mut new = old.clone();
        new.extend(&add);
        sweep(
            &format!("append to {file}"),
            &base(),
            |fs| { let r = fs.root(); fs.append(file, r, &bytes(1300, 99)) },
            |fs, n, t, _| {
                let ctx = format!("append to {file} after {n}/{t}");
                is_old_or_new(fs, file, Some(&old), Some(&new), &ctx);
                if file != "old" {
                    unchanged(fs, &[("old", bytes(1000, 1))], &ctx);
                }
            },
        );
    }
}

#[test]
fn crash_sweep_append_after_an_interrupted_append_reuses_the_slack() {
    // cut an append short just after the chain was extended, mount the wreckage, append again
    let b = base();
    let total = writes_in(&b, &|fs| { let r = fs.root(); fs.append("part", r, &bytes(2000, 8)) });
    let mut hit_slack = false;
    for n in 0..total {
        let mut d = b.clone();
        d.writes = 0;
        d.limit = Some(n);
        { let mut fs = mount(&mut d); let r = fs.root(); let _ = fs.append("part", r, &bytes(2000, 8)); }
        d.limit = None;
        let mut fs = mount(&mut d);
        let slack = fs.fsck(false).unwrap().findings.iter().any(|f| f.msg.contains("more than its size needs"));
        hit_slack |= slack;
        let root = fs.root();
        fs.append("part", root, &bytes(500, 9)).unwrap();
        let mut want = bytes(700, 2);
        want.extend(bytes(500, 9));
        assert_eq!(fs.read("part", root).unwrap(), want, "after {n}");
        let rep = fs.fsck(false).unwrap();
        assert!(rep.findings.iter().all(|f| f.crash), "after {n}: {:?}", rep.findings);
        fs.fsck(true).unwrap();
        clean(&mut fs);
        assert_eq!(fs.read("part", root).unwrap(), want, "after the fix, {n}");
    }
    assert!(hit_slack, "the sweep never produced slack, so it tested nothing");
}

#[test]
fn crash_sweep_remove_a_file_and_a_directory() {
    let old = bytes(1000, 1);
    sweep(
        "rm",
        &base(),
        |fs| { let r = fs.root(); fs.remove("old", r) },
        |fs, n, t, _| is_old_or_new(fs, "old", Some(&old), None, &format!("rm after {n}/{t}")),
    );
    sweep(
        "rmdir",
        &base(),
        |fs| { let r = fs.root(); fs.rmdir("other", r) },
        |fs, n, t, _| {
            let root = fs.root();
            let there = fs.stat("other", root).is_ok();
            assert!(there == (n == 0) || !there, "rmdir after {n}/{t}");
            unchanged(fs, &[("dir/inner/deep", bytes(300, 4))], "rmdir");
        },
    );
}

#[test]
fn crash_sweep_mkdir() {
    sweep(
        "mkdir",
        &base(),
        |fs| { let r = fs.root(); fs.mkdir("fresh", r) },
        |fs, n, t, _| {
            let root = fs.root();
            if let Ok(e) = fs.stat("fresh", root) {
                assert!(e.is_dir(), "mkdir after {n}/{t}");
                assert!(fs.list("fresh", root).unwrap().is_empty());
                let d = fs.chdir("fresh", root).unwrap();
                assert_eq!(fs.pwd(d).unwrap(), "/fresh");
            }
        },
    );
    sweep(
        "mkdir+grow",
        &base_full_root(),
        |fs| { let r = fs.root(); fs.mkdir("eighth", r) },
        |fs, _, _, _| {
            let root = fs.root();
            for i in 0..7 {
                assert_eq!(readable(fs, &format!("f{i}")).unwrap(), bytes(100 + i, i as u8));
            }
            if fs.stat("eighth", root).is_ok() {
                assert!(fs.chdir("eighth", root).is_ok());
            }
        },
    );
}

#[test]
fn crash_sweep_rename_chmod_and_touch() {
    let old = bytes(1000, 1);
    sweep(
        "rename",
        &base(),
        |fs| { let r = fs.root(); fs.rename("old", "newname", r) },
        |fs, n, t, _| {
            let (a, b) = (readable(fs, "old"), readable(fs, "newname"));
            assert!(a.as_deref() == Some(&old[..]) && b.is_none() || a.is_none() && b.as_deref() == Some(&old[..]), "rename after {n}/{t}");
        },
    );
    sweep(
        "chmod",
        &base(),
        |fs| { let r = fs.root(); fs.chmod("old", r, F_EXEC, 0) },
        |fs, _, _, _| {
            let root = fs.root();
            let e = fs.stat("old", root).unwrap();
            assert!(e.flags == 0 || e.flags == F_EXEC);
            assert_eq!(fs.read("old", root).unwrap(), bytes(1000, 1));
        },
    );
    sweep("touch", &base(), |fs| { let r = fs.root(); fs.touch("old", r) }, |fs, _, _, _| {
        let root = fs.root();
        assert_eq!(fs.read("old", root).unwrap(), bytes(1000, 1));
    });
}

#[test]
fn crash_sweep_move_a_file_across_directories() {
    let old = bytes(1000, 1);
    sweep(
        "move file",
        &base(),
        |fs| { let r = fs.root(); fs.rename("old", "dir/inner", r) },
        |fs, n, t, repaired| {
            let (a, b) = (readable(fs, "old"), readable(fs, "dir/inner/old"));
            let ctx = format!("move file after {n}/{t}");
            assert!(a.is_some() || b.is_some(), "{ctx}: the file vanished");
            assert!([&a, &b].iter().all(|x| x.is_none() || x.as_deref() == Some(&old[..])), "{ctx}");
            if repaired {
                assert!(a.is_some() != b.is_some(), "{ctx}: after the fix there is exactly one name");
            }
            unchanged(fs, &[("dir/inner/deep", bytes(300, 4)), ("part", bytes(700, 2))], &ctx);
        },
    );
}

#[test]
fn crash_sweep_move_a_directory_across_directories() {
    sweep(
        "move dir",
        &base(),
        |fs| { let r = fs.root(); fs.rename("dir/inner", "other", r) },
        |fs, n, t, repaired| {
            let ctx = format!("move dir after {n}/{t}");
            let (a, b) = (readable(fs, "dir/inner/deep"), readable(fs, "other/inner/deep"));
            assert!(a.is_some() || b.is_some(), "{ctx}: the directory vanished");
            assert!([&a, &b].iter().all(|x| x.is_none() || x.as_deref() == Some(&bytes(300, 4)[..])), "{ctx}");
            if repaired {
                assert!(a.is_some() != b.is_some(), "{ctx}: one name after the fix");
                let root = fs.root();
                let path = if a.is_some() { "/dir/inner" } else { "/other/inner" };
                let d = fs.chdir(path, root).unwrap();
                assert_eq!(fs.pwd(d).unwrap(), path, "{ctx}: .. leads back");
                assert_eq!(fs.chdir("..", d).unwrap(), fs.chdir(&path[..path.rfind('/').unwrap()], root).unwrap(), "{ctx}");
            }
        },
    );
}

#[test]
fn crash_sweep_move_a_file_into_a_full_directory() {
    sweep(
        "move+grow",
        &{
            let mut b = base_full_root();
            let mut fs = mount(&mut b);
            let r = fs.root();
            fs.mkdir("tgt", r).unwrap(); // the root is full: this grows it
            for i in 0..7 {
                fs.write(&format!("tgt/g{i}"), r, &bytes(50, i as u8)).unwrap();
            }
            fs.write("mover", r, &bytes(600, 6)).unwrap();
            drop(fs);
            b
        },
        |fs| { let r = fs.root(); fs.rename("mover", "tgt", r) },
        |fs, n, t, _| {
            let ctx = format!("move+grow after {n}/{t}");
            let (a, b) = (readable(fs, "mover"), readable(fs, "tgt/mover"));
            assert!(a.is_some() || b.is_some(), "{ctx}");
            for i in 0..7 {
                assert_eq!(readable(fs, &format!("tgt/g{i}")).unwrap(), bytes(50, i as u8), "{ctx}");
            }
        },
    );
}

#[test]
fn crash_sweep_replace_in_a_subdirectory_on_a_nearly_full_disk() {
    // 15 data sectors: 11 are used, and the 4-sector replacement just fits next to the old copy
    let mut b = Disk::formatted(18);
    {
        let mut fs = mount(&mut b);
        let r = fs.root();
        fs.mkdir("d", r).unwrap();
        fs.write("d/f", r, &bytes(5 * 512, 1)).unwrap();
        fs.write("filler", r, &bytes(5 * 512, 2)).unwrap();
    }
    let (old, new) = (bytes(5 * 512, 1), bytes(3 * 512 + 3, 50));
    sweep(
        "replace, tight",
        &b,
        |fs| { let r = fs.root(); fs.write("d/f", r, &bytes(3 * 512 + 3, 50)) },
        |fs, n, t, _| {
            is_old_or_new(fs, "d/f", Some(&old), Some(&new), &format!("tight replace after {n}/{t}"));
            assert_eq!(readable(fs, "filler").unwrap(), bytes(5 * 512, 2));
        },
    );
}
