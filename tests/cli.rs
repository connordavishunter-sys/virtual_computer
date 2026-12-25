//! End-to-end tests that run the real `vcomp` binary.

use std::path::PathBuf;
use std::process::{Command, Output};

fn vcomp(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_vcomp")).args(args).current_dir(env!("CARGO_MANIFEST_DIR")).output().unwrap()
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).to_string()
}

fn tmp(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("vcomp-cli-{}-{name}", std::process::id()))
}

#[test]
fn every_example_assembles() {
    let mut n = 0;
    for entry in std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/examples")).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|e| e == "asm") {
            vcomp::asm::assemble_file(path.to_str().unwrap()).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            n += 1;
        }
    }
    assert!(n >= 8, "found {n} examples");
}

#[test]
fn include_demo_runs() {
    let o = vcomp(&["run", "examples/include_demo.asm"]);
    assert!(o.status.success());
    assert_eq!(stdout(&o), "hello from .data\n42\nconsole 1.0\n");
}

#[test]
fn incbin_embeds_a_text_file_in_the_current_section() {
    let dir = tmp("incbin");
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    std::fs::write(dir.join("sub/blob.txt"), "AB\nC").unwrap();
    std::fs::write(
        dir.join("main.asm"),
        "li r1, text\nli r2, text_end\nsub r2, r1\nst64 [r0 + CON_DEC], r2\nhalt\n.data\ntext: .incbin \"sub/blob.txt\"\ntext_end:\n.byte 7\n",
    )
    .unwrap();
    let a = vcomp::asm::assemble_file(dir.join("main.asm").to_str().unwrap()).unwrap();
    let at = a.symbols["text"] as usize - 0x100;
    assert_eq!(&a.image[at..at + 4], b"AB\nC", "the file's bytes, with no terminator");
    assert_eq!(a.image[at + 4], 7, "and the next byte follows directly");
    let o = vcomp(&["run", dir.join("main.asm").to_str().unwrap()]);
    assert_eq!(stdout(&o), "4");
    // a missing file is an error that names the file
    std::fs::write(dir.join("bad.asm"), ".incbin \"nope.bin\"\n").unwrap();
    let o = vcomp(&["run", dir.join("bad.asm").to_str().unwrap()]);
    let _ = std::fs::remove_dir_all(&dir);
    assert!(!o.status.success() && String::from_utf8_lossy(&o.stderr).contains("nope.bin"));
}

#[test]
fn include_errors_name_the_included_file() {
    let dir = tmp("inc");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("main.asm"), ".include \"bad.asm\"\nhalt\n").unwrap();
    std::fs::write(dir.join("bad.asm"), "nop\nnonsense\n").unwrap();
    let o = vcomp(&["run", dir.join("main.asm").to_str().unwrap()]);
    let _ = std::fs::remove_dir_all(&dir);
    assert!(!o.status.success());
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("bad.asm: line 2") && err.contains("nonsense"), "{err}");
}

#[test]
fn save_then_restore_continues_the_run() {
    let snap = tmp("fib.vcs");
    let s = snap.to_str().unwrap();
    let whole = stdout(&vcomp(&["run", "examples/fib.asm"]));
    let first = vcomp(&["run", "examples/fib.asm", "--max-steps", "60", "--save", s]);
    assert_eq!(first.status.code(), Some(3), "stopped at the step limit");
    let rest = vcomp(&["run", "examples/fib.asm", "--restore", s]);
    assert!(rest.status.success());
    assert_eq!(format!("{}{}", stdout(&first), stdout(&rest)), whole, "the two halves make the whole run");
    // a snapshot fixes the RAM size; asking for another is an error, not corruption
    let bad = vcomp(&["run", "examples/fib.asm", "--restore", s, "--ram", "8K"]);
    let _ = std::fs::remove_file(&snap);
    assert!(!bad.status.success());
    assert!(String::from_utf8_lossy(&bad.stderr).contains("bytes of RAM"));
}

#[test]
fn framebuffer_demo_draws_without_a_tui() {
    // headless: just make sure the program runs and the display registers took effect
    let a = vcomp::asm::assemble_file("examples/fb_demo.asm").unwrap();
    let mut cpu = vcomp::cpu::Cpu::new(1 << 20, Box::new(std::io::empty()), Box::new(std::io::sink()));
    cpu.load_image(&a.image).unwrap();
    for _ in 0..200_000 {
        cpu.step().unwrap();
    }
    let fb = cpu.framebuffer().expect("demo enables the framebuffer");
    assert_eq!((fb.width, fb.height), (64, 48));
    assert!(fb.pixels.chunks(4).any(|p| p[0] != 0 || p[1] != 0 || p[2] != 0), "something was drawn");
}

#[test]
fn disk_demo_counts_runs_through_a_disk_file() {
    let img = tmp("demo.img");
    let i = img.to_str().unwrap();
    let _ = std::fs::remove_file(&img);
    // no disk at all, and a disk that does not exist yet: both are clear errors
    let o = vcomp(&["run", "examples/disk_demo.asm"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(stdout(&o).contains("no disk"), "{}", stdout(&o));
    let o = vcomp(&["run", "examples/disk_demo.asm", "--disk", i]);
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("--disk-size"));
    assert!(!img.exists(), "a failed run does not create the image");

    let first = vcomp(&["run", "examples/disk_demo.asm", "--disk", i, "--disk-size", "64K"]);
    assert!(first.status.success());
    assert_eq!(stdout(&first), "128 sectors on the disk\nfresh disk, writing a new counter\nthis is run number 1\n");
    assert_eq!(std::fs::metadata(&img).unwrap().len(), 65536);
    for n in 2..=3 {
        let o = vcomp(&["run", "examples/disk_demo.asm", "--disk", i]);
        assert_eq!(stdout(&o), format!("128 sectors on the disk\nthis is run number {n}\n"));
    }
    // the same size is accepted, a different one is refused and leaves the image alone
    assert!(vcomp(&["run", "examples/disk_demo.asm", "--disk", i, "--disk-size", "64K"]).status.success());
    let bad = vcomp(&["run", "examples/disk_demo.asm", "--disk", i, "--disk-size", "1M"]);
    assert!(!bad.status.success());
    assert!(String::from_utf8_lossy(&bad.stderr).contains("already exists"));
    assert_eq!(std::fs::metadata(&img).unwrap().len(), 65536);
    // the counter is on the disk, in sector 0, where the program put it
    let bytes = std::fs::read(&img).unwrap();
    assert_eq!(&bytes[..4], b"DISK");
    assert_eq!(bytes[8], 4, "runs 1-3, plus the one that re-checked --disk-size");
    let _ = std::fs::remove_file(&img);
}

#[test]
fn disk_options_are_checked() {
    let o = vcomp(&["run", "examples/hello.asm", "--disk-size", "64K"]);
    assert!(String::from_utf8_lossy(&o.stderr).contains("needs --disk"));
    let tiny = tmp("tiny.img");
    std::fs::write(&tiny, [0u8; 100]).unwrap();
    let o = vcomp(&["run", "examples/hello.asm", "--disk", tiny.to_str().unwrap()]);
    let _ = std::fs::remove_file(&tiny);
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("at least 512"));
}

#[test]
fn a_disk_image_is_not_part_of_a_snapshot() {
    // run the demo to its end, snapshot it, and restore: the machine comes back, and the counter
    // on the disk is whatever the disk holds, not what it held at the snapshot
    let img = tmp("snap.img");
    let snap = tmp("snap.vcs");
    let (i, s) = (img.to_str().unwrap(), snap.to_str().unwrap());
    let _ = std::fs::remove_file(&img);
    let o = vcomp(&["run", "examples/disk_demo.asm", "--disk", i, "--disk-size", "4K", "--save", s]);
    assert!(o.status.success());
    let size = std::fs::metadata(&snap).unwrap().len();
    assert!(size < 20_000, "the 4 KiB disk is not stored, and RAM is mostly zeros: {size} bytes");
    let r = vcomp(&["run", "examples/disk_demo.asm", "--disk", i, "--restore", s]);
    let _ = std::fs::remove_file(&img);
    let _ = std::fs::remove_file(&snap);
    assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
}

#[test]
fn asm_strip_gives_the_bytes_that_belong_at_the_programs_own_address() {
    let bin = tmp("hello.bin");
    let b = bin.to_str().unwrap();
    let plain = vcomp(&["asm", "examples/user_hello.asm", "-o", b]);
    let padded = std::fs::read(&bin).unwrap();
    let stripped = vcomp(&["asm", "examples/user_hello.asm", "--strip", "-o", b]);
    let tight = std::fs::read(&bin).unwrap();
    let _ = std::fs::remove_file(&bin);
    assert!(plain.status.success() && stripped.status.success());
    assert_eq!(padded.len(), 0x8000 - 0x100 + tight.len(), "the .org is padding in front of the program");
    assert_eq!(&padded[0x8000 - 0x100..], &tight[..]);
    assert!(String::from_utf8_lossy(&stripped.stderr).contains("loaded at 0x8000"));
    // a program with no .org starts at 0x100, and --strip changes nothing
    let o = vcomp(&["asm", "examples/hello.asm", "--strip", "-o", b]);
    let _ = std::fs::remove_file(&bin);
    assert!(String::from_utf8_lossy(&o.stderr).contains("loaded at 0x100"));
}

#[test]
fn the_monitor_runs_a_program_from_a_disk_image_made_on_the_host() {
    use std::io::Write;
    use std::process::Stdio;
    let (img, bin) = (tmp("mon.img"), tmp("mon.bin"));
    let (i, b) = (img.to_str().unwrap(), bin.to_str().unwrap());
    assert!(vcomp(&["asm", "examples/user_hello.asm", "--strip", "-o", b]).status.success());
    // what the README's `dd ... seek=1 conv=notrunc` does: the program goes in sector 1
    let mut disk = vec![0u8; 16 * 512];
    let code = std::fs::read(&bin).unwrap();
    disk[512..512 + code.len()].copy_from_slice(&code);
    std::fs::write(&img, &disk).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_vcomp"))
        .args(["run", "examples/monitor.asm", "--disk", i])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"info\nrun 1\nquit 5\n").unwrap();
    let o = child.wait_with_output().unwrap();
    let _ = std::fs::remove_file(&img);
    let _ = std::fs::remove_file(&bin);
    let out = String::from_utf8_lossy(&o.stdout);
    assert_eq!(o.status.code(), Some(5), "{out}");
    assert!(out.contains("disk: 0x10 sectors of 512 bytes"), "{out}");
    assert!(out.contains("> run 1\nhello from the disk!\n> quit 5\n"), "{out}");
}

#[test]
fn wav_records_what_the_sound_device_played() {
    let path = std::env::temp_dir().join(format!("vcomp-cli-{}.wav", std::process::id()));
    let o = vcomp(&["run", "examples/audio_demo.asm", "--wav", path.to_str().unwrap()]);
    let bytes = std::fs::read(&path).unwrap();
    let _ = std::fs::remove_file(&path);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(stdout(&o), "queueing four channels... done\n");
    assert_eq!(&bytes[..4], b"RIFF");
    assert_eq!(&bytes[8..12], b"WAVE");
    let data = u32::from_le_bytes(bytes[40..44].try_into().unwrap()) as usize;
    assert_eq!(data, 2 * 16 * 17640, "sixteen quarter notes of 16-bit samples: the notes still queued when the program ended were played out");
    assert_eq!(bytes.len(), 44 + data);
    assert_eq!(u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize, 36 + data);
}

#[test]
fn audio_options_are_checked() {
    let o = vcomp(&["run", "examples/hello.asm", "--wav"]);
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("--wav needs a file"));
    let o = vcomp(&["run", "examples/hello.asm", "--wav", "/nonexistent-dir/x.wav"]);
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("/nonexistent-dir/x.wav"));
    // with no player installed, --audio says what to install instead of running silently
    let o = Command::new(env!("CARGO_BIN_EXE_vcomp"))
        .args(["run", "examples/hello.asm", "--audio"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .env("PATH", "")
        .output()
        .unwrap();
    assert!(!o.status.success());
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("paplay") && err.contains("--wav"), "{err}");
    assert_eq!(stdout(&o), "", "it did not run the program");
}

#[test]
fn a_program_that_never_touches_the_sound_device_leaves_no_wav_data() {
    let path = std::env::temp_dir().join(format!("vcomp-cli-quiet-{}.wav", std::process::id()));
    let o = vcomp(&["run", "examples/hello.asm", "--wav", path.to_str().unwrap()]);
    let bytes = std::fs::read(&path).unwrap();
    let _ = std::fs::remove_file(&path);
    assert!(o.status.success());
    assert_eq!(bytes.len(), 44, "just the header: silence before the first note is not recorded");
}
