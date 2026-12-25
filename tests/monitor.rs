//! Drives examples/monitor.asm with scripted keyboard input, in-memory disks and small programs.

use std::cell::RefCell;
use std::io::{Cursor, Read, Write};
use std::rc::Rc;
use vcomp::asm::{assemble, assemble_file};
use vcomp::cpu::{Cpu, Fault};
use vcomp::disk::Storage;
use vcomp::isa::LOAD_ADDR;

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
struct MemDisk(Rc<RefCell<Vec<u8>>>);

impl Storage for MemDisk {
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
    result: Result<i32, Fault>,
    disk: Vec<u8>,
    steps: u64,
}

fn monitor_image() -> Vec<u8> {
    assemble_file(concat!(env!("CARGO_MANIFEST_DIR"), "/examples/monitor.asm")).unwrap().image
}

fn run_monitor(input: Box<dyn Read + Send>, disk: Option<Vec<u8>>) -> Session {
    let out = Buf::default();
    let mut cpu = Cpu::new(1 << 20, input, Box::new(out.clone()));
    let disk = Rc::new(RefCell::new(disk.clone().unwrap_or_default()));
    if !disk.borrow().is_empty() {
        cpu.attach_disk(Box::new(MemDisk(disk.clone())));
    }
    cpu.load_image(&monitor_image()).unwrap();
    let result = cpu.run(50_000_000);
    let out = String::from_utf8_lossy(&out.0.borrow()).to_string();
    let disk = disk.borrow().clone();
    Session { out, result, disk, steps: cpu.steps }
}

/// Run the monitor on `input`, with an optional disk image.
fn session(input: &str, disk: Option<Vec<u8>>) -> Session {
    run_monitor(Box::new(Cursor::new(input.as_bytes().to_vec())), disk)
}

/// Machine code for the monitor to run: `src` assembled to load at 0x8000, without the padding.
fn program(src: &str) -> Vec<u8> {
    let a = assemble(&format!(".org 0x8000\n{src}")).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(a.origin, 0x8000);
    a.image[(a.origin - LOAD_ADDR) as usize..].to_vec()
}

/// A disk of `sectors` sectors with each program placed at the start of its sector.
fn disk_with(sectors: usize, programs: &[(usize, Vec<u8>)]) -> Vec<u8> {
    let mut d = vec![0u8; sectors * 512];
    for (sector, code) in programs {
        d[sector * 512..sector * 512 + code.len()].copy_from_slice(code);
    }
    d
}

#[test]
fn it_starts_up_says_what_it_has_and_quits_at_end_of_input() {
    let s = session("", None);
    assert_eq!(s.result, Ok(0));
    assert!(s.out.starts_with("vcomp monitor"), "{}", s.out);
    assert!(s.out.contains("ram:  0x100000 bytes\n"));
    assert!(s.out.contains("disk: none"));
    assert!(s.out.contains("programs load at 0x8000\n"));
    assert!(s.out.ends_with("> "), "the prompt is waiting when the input ends: {:?}", s.out);

    let s = session("info\n", Some(vec![0; 3 * 512 + 100]));
    assert!(s.out.contains("disk: 0x3 sectors of 512 bytes\n"), "{}", s.out);
}

#[test]
fn quit_takes_an_exit_code() {
    assert_eq!(session("quit\n", None).result, Ok(0));
    assert_eq!(session("q 2a\n", None).result, Ok(42));
    assert_eq!(session("quit #7\n", None).result, Ok(7));
    assert!(session("quit zz\ninfo\n", None).out.contains("not a number"));
}

#[test]
fn poke_and_dump_agree_and_format_rows_exactly() {
    let s = session("poke 5000 48 69 21 7a\nd 5000 4\n", None);
    let row = format!("00005000: 48 69 21 7a{} |Hi!z|\n", "   ".repeat(12));
    assert!(s.out.contains(&row), "{}", s.out);

    // two rows, the second one partial; default length is 0x80
    let s = session("poke 5400 41 42 43 44 45 46 47 48\npoke 5408 49 4a 4b 4c 4d 4e 4f 50\npoke 5410 51 7f 00\nd 5400 13\n", None);
    assert!(s.out.contains("00005400: 41 42 43 44 45 46 47 48 49 4a 4b 4c 4d 4e 4f 50 |ABCDEFGHIJKLMNOP|\n"), "{}", s.out);
    assert!(s.out.contains(&format!("00005410: 51 7f 00{} |Q..|\n", "   ".repeat(13))), "{}", s.out);
    let s = session("d 6000\n", None);
    assert_eq!(s.out.matches("|................|").count(), 8, "0x80 bytes is eight rows");
}

#[test]
fn numbers_may_be_hex_prefixed_hex_upper_case_or_decimal() {
    let s = session("poke 0x5000 0xAb #10 Ff\nd #20480 4\nd 5000 #4\n", None);
    let row = format!("00005000: ab 0a ff 00{} |....|\n", "   ".repeat(12));
    assert_eq!(s.out.matches(&row).count(), 2, "{}", s.out);
}

#[test]
fn dump_does_not_touch_the_device_window() {
    // reading KBD_DATA would eat a key, and most of the window faults: dump shows -- instead
    let s = session("d 90 10\nd f8 10\n", None);
    assert!(s.out.contains("00000090: -- -- -- -- -- -- -- -- -- -- -- -- -- -- -- -- |................|\n"), "{}", s.out);
    assert!(s.out.contains("000000f8: -- -- -- -- -- -- -- -- 85 10"), "{}", s.out);
    assert_eq!(s.result, Ok(0));
}

#[test]
fn bad_commands_say_so_and_the_prompt_comes_back() {
    let long = "x".repeat(300);
    let many = (0..17).map(|n| n.to_string()).collect::<Vec<_>>().join(" ");
    let input = format!("frobnicate\npoke\npoke 5000\npoke zz 1\npoke 5000 100\nd 5000 xyz\nread 1\ni {many}\n{long}\n\n   \ninfo\n");
    let s = session(&input, None);
    for want in [
        "unknown command 'frobnicate' (try help)",
        "missing argument",
        "not a number (hex, or #decimal)",
        "a byte is 0..ff",
        "too many words on the line",
        "unknown command 'xxxx",
    ] {
        assert!(s.out.contains(want), "missing {want:?} in {}", s.out);
    }
    assert!(s.out.matches("not a number").count() >= 2, "both `poke zz 1` and `d 5000 xyz`");
    assert!(s.out.matches("missing argument").count() >= 3, "`poke`, `poke 5000` and `read 1`");
    assert!(s.out.ends_with("> "), "still prompting at the end");
    assert!(s.out.contains("ram:  0x100000 bytes\n"), "the final info ran: it is still alive");
    assert_eq!(s.result, Ok(0));
    // a line longer than the buffer is cut, not allowed to run over what follows it
    let echoed = s.out.lines().find(|l| l.starts_with("> xxxx")).unwrap();
    assert_eq!(echoed.len(), 2 + 120, "{echoed}");
}

#[test]
fn backspace_edits_the_line() {
    let s = session("infx\x7fo\npox\x08ke\x7f\x7f\x7f\x7f\x7f\x7f\x7f\x7f\x7f\x7f\x7f\n\x7f\x7finfo\n", None);
    assert!(s.out.matches("ram:  0x100000").count() >= 3, "{}", s.out);
    assert!(!s.out.contains("unknown command"), "{}", s.out);
}

#[test]
fn a_last_line_without_a_newline_still_runs() {
    let s = session("info\nd 0 4", None);
    assert!(s.out.contains("00000000: a5"), "{}", s.out);
    assert_eq!(s.result, Ok(0));
}

#[test]
fn memory_faults_are_reported_and_survived() {
    let s = session("d ffffff00 10\nd fffffffffffffff0\ninfo\n", None);
    assert!(s.out.contains("*** memory fault at pc 0x"), "{}", s.out);
    assert!(s.out.contains(", arg 0xffffff00\n"), "{}", s.out);
    assert!(s.out.contains(", arg 0xfffffffffffffff0\n"), "{}", s.out);
    assert!(s.out.matches("ram:  0x100000").count() >= 2, "{}", s.out);
    assert_eq!(s.result, Ok(0));
}

#[test]
fn read_and_write_move_sectors_between_ram_and_disk() {
    let mut disk = vec![0u8; 8 * 512];
    for (i, b) in disk[2 * 512..3 * 512].iter_mut().enumerate() {
        *b = (i % 200) as u8 + 1;
    }
    let before = disk.clone();
    // read sector 2 to 0x6000, check, scribble, write it to sector 5, and two sectors back from 0
    let input = "read 2 6000\nd 6000 4\nd 61fc 4\npoke 6000 aa bb\nwrite 5 6000\nwrite 6 5ffe 2\n";
    let s = session(input, Some(disk));
    assert_eq!(s.out.matches("ok\n").count(), 3, "{}", s.out);
    assert!(s.out.contains("00006000: 01 02 03 04"), "{}", s.out);
    assert!(s.out.contains("000061fc: 6d 6e 6f 70"), "the last bytes of the sector: {}", s.out);
    assert_eq!(s.disk[..5 * 512], before[..5 * 512], "nothing before sector 5 changed");
    assert_eq!(&s.disk[5 * 512..5 * 512 + 4], &[0xaa, 0xbb, 3, 4]);
    assert_eq!(&s.disk[5 * 512 + 4..6 * 512], &before[2 * 512 + 4..3 * 512]);
    assert_eq!(&s.disk[6 * 512..6 * 512 + 3], &[0, 0, 0xaa], "write 6 5ffe 2: two sectors from 0x5ffe");
    // `write 6 5ffe 2` is two sectors, 6 and 7: RAM 0x5ffe..0x63fe, whose second half is the tail
    // of the sector that was read (0x61fe, 0x61ff) and then zeros
    let mut seven = vec![0u8; 512];
    seven[..2].copy_from_slice(&before[2 * 512 + 510..3 * 512]);
    assert_eq!(s.disk[7 * 512..], seven[..]);
}

#[test]
fn disk_problems_are_reported_in_words() {
    let s = session("read 0 5000\nrun 1\n", None);
    assert_eq!(s.out.matches("disk: no disk attached").count(), 2, "{}", s.out);
    let s = session("read 4 5000\nread 3 5000 2\nread 0 fffff00 2\nwrite 0 ffffffffffffff00\nread 0 5000 0\n", Some(vec![0; 4 * 512]));
    assert_eq!(s.out.matches("disk: those sectors are not on the disk").count(), 2, "{}", s.out);
    assert_eq!(s.out.matches("disk: that address range is not inside RAM").count(), 2, "{}", s.out);
    assert_eq!(s.out.matches("ok\n").count(), 1, "a zero-sector read is fine: {}", s.out);
    assert_eq!(s.result, Ok(0));
}

#[test]
fn run_loads_a_program_from_disk_and_returns_to_the_prompt() {
    let hello = program("li r2, m\nl: ld8 r3, [r2]\ncmpi r3, 0\nbeq e\nst8 [r0 + CON_OUT], r3\naddi r2, 1\njmp l\ne: ret\n.data\nm: .string \"hi from disk\\n\"\n");
    let disk = disk_with(4, &[(1, hello)]);
    let s = session("run 1\nrun 1\ninfo\n", Some(disk));
    assert_eq!(s.out.matches("hi from disk\n").count(), 2, "{}", s.out);
    assert!(s.out.ends_with("> "));
    assert!(s.out.matches("ram:  0x100000").count() >= 2, "the monitor carried on after it: {}", s.out);
    assert_eq!(s.result, Ok(0));
}

#[test]
fn a_program_can_span_sectors_and_end_the_machine() {
    // 600 bytes of padding push the real work into the second sector
    let big = program("jmp far\n.space 600\nfar: li r1, 33\nst64 [r0 + SYS_EXIT], r1\n");
    assert!(big.len() > 512);
    let s = session("run 1 2\ninfo\n", Some(disk_with(4, &[(1, big)])));
    assert_eq!(s.result, Ok(33), "{}", s.out);
    assert_eq!(s.out.matches("ram:").count(), 1, "only the banner's: the machine ended before `info`");
}

#[test]
fn go_calls_code_that_poke_wrote() {
    // li r1, 0x2a ; st64 [r0 + SYS_EXIT], r1 -- assembled by hand would be fragile, so use the assembler
    let code = assemble("li r1, 7\nret\n").unwrap().image;
    let pokes: String = code.iter().map(|b| format!(" {b:x}")).collect();
    let s = session(&format!("poke 6000{pokes}\ngo 6000\ninfo\n"), None);
    assert!(s.out.matches("ram:  0x100000").count() >= 2, "go returned: {}", s.out);
    assert_eq!(s.result, Ok(0));
}

#[test]
fn faults_in_programs_are_reported_and_the_monitor_survives_each() {
    let div = program("li r1, 1\nli r2, 0\ndivu r1, r2\nret\n");
    let mem = program("li r1, -1\nld64 r2, [r1]\nret\n");
    let bad = program(".byte 0xff\nret\n");
    let quiet = program("di\nret\n"); // returns with interrupts off: the prompt must cope
    let disk = disk_with(8, &[(1, div), (2, mem), (3, bad), (4, quiet)]);
    let s = session("run 1\nrun 2\nrun 3\nrun 4\nrun 1\ninfo\n", Some(disk));
    assert_eq!(s.out.matches("*** divide by zero at pc 0x8").count(), 2, "{}", s.out);
    assert!(s.out.contains("*** memory fault at pc 0x8"), "{}", s.out);
    assert!(s.out.contains(", arg 0xffffffffffffffff\n"), "{}", s.out);
    assert!(s.out.contains("*** illegal instruction at pc 0x8"), "{}", s.out);
    assert!(s.out.contains(", arg 0xff\n"), "{}", s.out);
    assert!(s.out.ends_with("> "), "{}", s.out);
    assert!(s.out.matches("ram:  0x100000").count() >= 2, "alive at the end: {}", s.out);
    assert_eq!(s.result, Ok(0), "{}", s.out);
}

#[test]
fn an_idle_monitor_sleeps_and_wakes_for_a_late_key() {
    // the keys arrive 150 ms in: a spinning monitor would burn millions of steps meanwhile
    struct Late(std::vec::IntoIter<u8>, bool);
    impl Read for Late {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if !self.1 {
                self.1 = true;
                std::thread::sleep(std::time::Duration::from_millis(150));
            }
            match self.0.next() {
                Some(b) => {
                    buf[0] = b;
                    Ok(1)
                }
                None => Ok(0),
            }
        }
    }
    let t = std::time::Instant::now();
    let s = run_monitor(Box::new(Late(b"info\n".to_vec().into_iter(), false)), None);
    assert!(t.elapsed() >= std::time::Duration::from_millis(150));
    assert_eq!(s.out.matches("ram:  0x100000").count(), 2, "{}", s.out);
    assert_eq!(s.result, Ok(0));
    assert!(s.steps < 200_000, "it slept instead of spinning: {} steps", s.steps);
}
