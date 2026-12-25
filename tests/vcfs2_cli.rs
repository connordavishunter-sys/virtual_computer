//! `vcomp fs ...`, the command line for VCFS v2 (the library itself is tested in tests/vcfs2.rs).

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
fn ok(args: &[&str]) -> String {
    let o = vcomp(args);
    assert!(o.status.success(), "{args:?}: {}", err(&o));
    out(&o)
}
/// A version 1 disk of `size` bytes holding `files`, made with the legacy library (src/fs1.rs).
fn make_v1(path: &std::path::Path, size: u64, files: &[(&str, Vec<u8>)]) {
    use vcomp::disk::FileDisk;
    let mut disk = FileDisk::open_or_create(path.to_str().unwrap(), Some(size)).unwrap();
    vcomp::fs1::Fs::mkfs(&mut disk, 2).unwrap();
    let mut fs = vcomp::fs1::Fs::mount(&mut disk).unwrap();
    for (name, data) in files {
        fs.write(name, data).unwrap();
    }
}

/// examples/user_hello.asm as `run` loads it: the bytes from its origin on.
fn hello() -> Vec<u8> {
    let a = vcomp::asm::assemble_file(concat!(env!("CARGO_MANIFEST_DIR"), "/examples/user_hello.asm")).unwrap();
    a.image[(a.origin - vcomp::isa::LOAD_ADDR) as usize..].to_vec()
}

fn tmp(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("vcomp-fs2-{}-{name}", std::process::id()))
}

#[test]
fn the_whole_cycle() {
    let (img, dir, back) = (tmp("cycle.img"), tmp("cycle-dir"), tmp("back.txt"));
    for p in [&img, &back] {
        let _ = std::fs::remove_file(p);
    }
    std::fs::create_dir_all(&dir).unwrap();
    let notes = dir.join("notes.txt");
    std::fs::write(&notes, "remember the milk\n").unwrap();
    let (i, n, b) = (img.to_str().unwrap(), notes.to_str().unwrap(), back.to_str().unwrap());

    let s = ok(&["fs", "mkfs", i, "--size", "64K"]);
    assert!(s.contains("128 sectors, 1 FAT sector(s), 125 free"), "{s}");
    assert_eq!(std::fs::metadata(&img).unwrap().len(), 65536);

    ok(&["fs", "mkdir", i, "/docs"]);
    ok(&["fs", "mkdir", i, "/docs/old"]);
    assert!(ok(&["fs", "put", i, n, "/docs/milk.txt"]).contains("/docs/milk.txt: 18 bytes"));
    let s = ok(&["fs", "put", i, "examples/user_hello.asm"]);
    assert!(s.contains("user_hello: 46 bytes (executable)"), "{s}");
    assert!(ok(&["fs", "put", i, n, "/docs"]).contains("/docs/notes.txt"), "a directory as the destination");

    assert_eq!(ok(&["fs", "ls", i]), "docs/\nuser_hello\n");
    let l = ok(&["fs", "ls", "-l", i, "/docs"]);
    assert!(l.contains("d--          - ") && l.contains(" old/\n") && l.contains("---         18 ") && l.contains(" milk.txt\n"), "{l}");
    assert!(ok(&["fs", "ls", "-l", i, "/user_hello"]).starts_with("-x-         46 "));
    let r = ok(&["fs", "ls", "-R", i]);
    assert!(r.contains("/:\ndocs/\nuser_hello\n\n/docs:\nold/\nmilk.txt\nnotes.txt\n\n/docs/old:\n"), "{r}");

    ok(&["fs", "get", i, "/docs/milk.txt", b]);
    assert_eq!(std::fs::read(&back).unwrap(), b"remember the milk\n");
    assert_eq!(ok(&["fs", "get", i, "docs/milk.txt", "-"]), "remember the milk\n");
    ok(&["fs", "append", i, "/docs/milk.txt", n]);
    assert_eq!(ok(&["fs", "get", i, "docs/milk.txt", "-"]), "remember the milk\nremember the milk\n");

    ok(&["fs", "mv", i, "/docs/milk.txt", "/docs/old"]);
    ok(&["fs", "mv", i, "/docs/old", "/older"]);
    assert_eq!(ok(&["fs", "ls", i, "/older"]), "milk.txt\n");
    ok(&["fs", "chmod", i, "-w", "/older/milk.txt"]);
    let o = vcomp(&["fs", "rm", i, "/older/milk.txt"]);
    assert!(err(&o).contains("read-only"), "{}", err(&o));
    ok(&["fs", "chmod", i, "+w", "/older/milk.txt"]);
    ok(&["fs", "rm", i, "/older/milk.txt"]);
    ok(&["fs", "rmdir", i, "/older"]);
    ok(&["fs", "touch", i, "/stamp"]);

    assert!(ok(&["fs", "df", i]).contains("128 sectors"));
    let s = ok(&["fs", "check", i]);
    assert!(s.starts_with("ok: 3 file(s), 2 directories"), "{s}"); // notes.txt, user_hello, stamp; root and docs
    ok(&["fs", "rm", i, "/user_hello"]);
    ok(&["fs", "rm", i, "/stamp"]);
    ok(&["fs", "rm", i, "/docs/notes.txt"]);
    ok(&["fs", "rmdir", i, "/docs"]);
    assert!(ok(&["fs", "check", i]).starts_with("ok: 0 file(s), 1 directory, 125 sectors free"));
    for p in [&img, &back] {
        let _ = std::fs::remove_file(p);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn mistakes_are_explained() {
    let img = tmp("err.img");
    let _ = std::fs::remove_file(&img);
    let i = img.to_str().unwrap();
    let o = vcomp(&["fs", "ls", i]);
    assert!(!o.status.success() && err(&o).contains("no such disk image"), "{}", err(&o));
    ok(&["fs", "mkfs", i, "--size", "16K"]);
    let o = vcomp(&["fs", "mkfs", i, "--size", "32K"]);
    assert!(err(&o).contains("already exists"), "{}", err(&o));
    for (args, want) in [
        (vec!["fs", "get", i, "nope"], "no such file or directory 'nope'"),
        (vec!["fs", "put", i, "Cargo.toml", "9bad"], "bad file name '9bad'"),
        (vec!["fs", "mkdir", i, "/a/b"], "no such file or directory 'a'"),
        (vec!["fs", "rmdir", i, "/"], "the root cannot be removed"),
        (vec!["fs", "chmod", i, "+q", "/x"], "unknown mode"),
        (vec!["fs", "mv", i, "/nope", "/y"], "no such file"),
        (vec!["fs", "frobnicate", i], "unknown fs command"),
        (vec!["fs", "mkfs", i, "--dir", "2"], "unknown option '--dir'"),
    ] {
        let o = vcomp(&args);
        assert!(!o.status.success() && err(&o).contains(want), "{args:?}: {}", err(&o));
    }
    assert!(!vcomp(&["fs"]).status.success());
    // a program built for the wrong address gets a warning but is stored
    let o = vcomp(&["fs", "put", i, "examples/hello.asm"]);
    assert!(o.status.success() && err(&o).contains("0x8000"), "{}", err(&o));
    // a version 1 disk is recognised
    let old = tmp("v1.img");
    let _ = std::fs::remove_file(&old);
    make_v1(&old, 16 * 1024, &[]);
    let o = vcomp(&["fs", "ls", old.to_str().unwrap()]);
    assert!(err(&o).contains("version 1") && err(&o).contains("upgrade"), "{}", err(&o));
    let _ = std::fs::remove_file(&old);
    let _ = std::fs::remove_file(&img);
}

#[test]
fn check_reports_and_fix_repairs() {
    let img = tmp("fsck.img");
    let _ = std::fs::remove_file(&img);
    let i = img.to_str().unwrap();
    ok(&["fs", "mkfs", i, "--size", "16K"]);
    ok(&["fs", "put", i, "Cargo.toml", "keep"]);
    // leak two sectors the way a crash would: mark them used in the FAT with nothing pointing at them
    let mut d = std::fs::read(&img).unwrap();
    let before = d.clone();
    d[512 + 20 * 4..512 + 20 * 4 + 4].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
    std::fs::write(&img, &d).unwrap();
    let o = vcomp(&["fs", "check", i]);
    assert_eq!(o.status.code(), Some(1), "{}", out(&o));
    assert!(out(&o).contains("1 sector(s) are in use but nothing reaches them (first: 20)"), "{}", out(&o));
    let o = vcomp(&["fs", "check", i, "--fix"]);
    assert!(o.status.success(), "{}{}", out(&o), err(&o));
    assert!(out(&o).contains("fixed: 1 sector(s)"), "{}", out(&o));
    assert_eq!(std::fs::read(&img).unwrap(), before, "the repair put everything back");
    ok(&["fs", "check", i]);
    let _ = std::fs::remove_file(&img);
}

#[test]
fn upgrade_copies_a_version_1_disk_into_a_new_image() {
    let (old, new) = (tmp("up-old.img"), tmp("up-new.img"));
    for p in [&old, &new] {
        let _ = std::fs::remove_file(p);
    }
    let (o, n) = (old.to_str().unwrap(), new.to_str().unwrap());
    let cargo = std::fs::read("Cargo.toml").unwrap();
    make_v1(&old, 64 * 1024, &[("user_hello", hello()), ("cargo", cargo)]);
    let before = std::fs::read(&old).unwrap();

    let s = ok(&["fs", "upgrade", o, n, "--exec", "user_hello"]);
    assert!(s.contains("copied 2 file(s)"), "{s}");
    assert_eq!(std::fs::read(&old).unwrap(), before, "the old image is untouched");
    assert_eq!(std::fs::metadata(&new).unwrap().len(), 65536);
    let l = ok(&["fs", "ls", "-l", n]);
    assert!(l.contains("-x-         46 ") && l.contains("user_hello"), "{l}");
    assert_eq!(ok(&["fs", "get", n, "cargo", "-"]), std::fs::read_to_string("Cargo.toml").unwrap());
    ok(&["fs", "check", n]);

    let again = vcomp(&["fs", "upgrade", o, n]);
    assert!(err(&again).contains("already exists"), "never overwrites: {}", err(&again));
    let bad = vcomp(&["fs", "upgrade", o, tmp("up-bad.img").to_str().unwrap(), "--exec", "nope"]);
    assert!(err(&bad).contains("no such file"), "{}", err(&bad));
    assert!(!tmp("up-bad.img").exists(), "a failed upgrade leaves no image behind");
    for p in [&old, &new] {
        let _ = std::fs::remove_file(p);
    }
}
