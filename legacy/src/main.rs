use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{self, BufRead, Write};
use vcomp::asm;
use vcomp::cpu::{Cpu, Fault, Step, FLAG_C, FLAG_IE, FLAG_N, FLAG_V, FLAG_Z};
use vcomp::disasm::disassemble;
use vcomp::disk::FileDisk;
use vcomp::isa::{reg_name, vector_name, FAULT_ARG_ADDR, LOAD_ADDR};

const USAGE: &str = "\
vcomp - a simple 64-bit virtual computer

USAGE:
  vcomp run <prog.asm|prog.bin> [options]
  vcomp tui <prog.asm|prog.bin> [--ram SIZE] [--break LOC]... [--max-steps N] [--run]
  vcomp asm <prog.asm> [-o out.bin] [--symbols] [--strip]
  vcomp disasm <prog.bin> [--base ADDR]   (default base 0x100)
  vcomp fs <command> <image> ...   files and directories on a disk image (see FS below)

RUN OPTIONS:
  --ram SIZE         RAM size, e.g. 64K, 16M, 1G (default 1M)
  --trace, -t        print every executed instruction and register changes (stderr)
  --debug, -d        start in the interactive debugger
  --break, -b LOC    breakpoint at an address or label (repeatable); enters the debugger when hit
  --input FILE       feed the guest keyboard from FILE instead of stdin
  --disk FILE        attach FILE as the guest's disk (512-byte sectors; changes are written to it)
  --disk-size SIZE   create FILE with this size if it does not exist (e.g. 64K, 10M); if it does
                     exist the size must match
  --audio            play the sound device through the host's player (paplay, pw-cat, aplay or ffplay)
  --wav FILE         write the sound device's output to FILE (16-bit mono 44.1 kHz WAV); with --audio, both
  --max-steps N      stop after N steps
  --dump             print registers when the program ends
  --restore FILE     start from a snapshot (still needs the program, for its labels)
  --save FILE        write a snapshot when the run ends (including at --max-steps)

FS: the version 2 file system (docs/vcfs2.md): directories, growable files, times, crash-safe writes.
  vcomp fs mkfs IMAGE [--size SIZE]    format, using the whole disk (--size creates the image)
  vcomp fs ls [-l] [-R] IMAGE [PATH]   list a directory (-l: flags, size, modified time; -R: recurse)
  vcomp fs put IMAGE FILE [PATH]       add or replace a file; a .asm file is assembled for the monitor's
                                       load address, 0x8000, named after itself, and made executable
  vcomp fs get IMAGE PATH [OUT]        copy a file out (OUT defaults to its name; - is stdout)
  vcomp fs append IMAGE PATH FILE      add FILE's bytes to the end of a file
  vcomp fs mkdir|rmdir|rm|touch IMAGE PATH
  vcomp fs mv IMAGE FROM TO            rename or move (into TO if it is a directory)
  vcomp fs chmod IMAGE +x|-x|+w|-w PATH   executable / read-only (-w makes read-only)
  vcomp fs df IMAGE                    free space
  vcomp fs check IMAGE [--fix]         check the whole disk; --fix repairs what a crash can leave
  vcomp fs upgrade OLD NEW [--size SIZE] [--exec NAME]...   copy a version 1 disk into a new version 2 image
  Paths use / and may contain . and ..; they start at the root.

TUI: a full-screen view of console, registers, disassembly, memory and the framebuffer. It starts
paused at the entry point (--run starts it running). Tab switches between the guest console and
the debugger keys (the footer lists them); :save and :load take snapshots. Needs the default
`tui` feature. Takes --ram, --break, --max-steps, --restore, --disk, --disk-size, --audio and --wav,
but not --trace/--debug/--input.

Guest output goes to stdout; trace and debugger output go to stderr. The guest keyboard reads
stdin (a terminal is put in cbreak mode on first use; Ctrl-C quits with status 130), except
under --debug/--break where stdin belongs to the debugger: use --input there.
";

fn main() {
    // never leave the terminal in cbreak mode, even after a panic
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        vcomp::term::restore();
        default_hook(info);
    }));
    let code = match real_main() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    };
    vcomp::term::restore();
    std::process::exit(code);
}

fn real_main() -> Result<i32, String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("run") => cmd_run(&args[1..]),
        Some("tui") => cmd_tui(&args[1..]),
        Some("asm") => cmd_asm(&args[1..]),
        Some("fs") => cmd_fs(&args[1..]),
        Some("disasm") => cmd_disasm(&args[1..]),
        Some("-h") | Some("--help") | Some("help") | None => {
            print!("{USAGE}");
            Ok(0)
        }
        Some(other) => Err(format!("unknown command '{other}'\n\n{USAGE}")),
    }
}

/// Parse a size like `64K`, `16M`, `1G` or a plain byte count.
fn parse_bytes(s: &str) -> Result<u64, String> {
    let lower = s.trim().to_ascii_lowercase();
    let t = lower.strip_suffix("ib").or_else(|| lower.strip_suffix('b')).unwrap_or(&lower);
    let (digits, mult) = match t.chars().last() {
        Some('k') => (&t[..t.len() - 1], 1u64 << 10),
        Some('m') => (&t[..t.len() - 1], 1u64 << 20),
        Some('g') => (&t[..t.len() - 1], 1u64 << 30),
        _ => (t, 1),
    };
    let n: u64 = digits.trim().parse().map_err(|_| format!("invalid size '{s}'"))?;
    n.checked_mul(mult).ok_or_else(|| format!("size '{s}' is too large"))
}

fn parse_size(s: &str) -> Result<usize, String> {
    let total = parse_bytes(s)?;
    if total < 512 {
        return Err("RAM must be at least 512 bytes".to_string());
    }
    usize::try_from(total).map_err(|_| format!("size '{s}' is too large"))
}

/// A loaded program: its image, its labels, and how many bytes of the image are code (the rest
/// is `.data`).
type Program = (Vec<u8>, BTreeMap<String, u64>, usize);

fn load_program(path: &str) -> Result<Program, String> {
    if path.ends_with(".asm") || path.ends_with(".s") {
        let a = asm::assemble_file(path).map_err(|e| format!("{path}: {e}"))?;
        let code = ((a.text_end - LOAD_ADDR) as usize).min(a.image.len());
        Ok((a.image, a.symbols, code))
    } else {
        let bytes = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
        let n = bytes.len();
        Ok((bytes, BTreeMap::new(), n))
    }
}

// ---------------------------------------------------------------- asm / disasm

fn cmd_asm(args: &[String]) -> Result<i32, String> {
    let (mut input, mut output, mut symbols, mut strip) = (None, None, false, false);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "-o" => output = Some(it.next().ok_or("-o needs a file name")?.clone()),
            "--symbols" | "-s" => symbols = true,
            "--strip" => strip = true,
            s if s.starts_with('-') => return Err(format!("unknown option '{s}'")),
            _ => input = Some(a.clone()),
        }
    }
    let input = input.ok_or("asm needs an input file")?;
    let a = asm::assemble_file(&input).map_err(|e| format!("{input}: {e}"))?;
    let out = output.unwrap_or_else(|| {
        let stem = input.strip_suffix(".asm").or_else(|| input.strip_suffix(".s")).unwrap_or(&input);
        format!("{stem}.bin")
    });
    // --strip drops the zero padding in front of a program that starts with `.org`, leaving the
    // bytes that belong at the program's own load address
    let image = if strip { &a.image[(a.origin - LOAD_ADDR) as usize..] } else { &a.image[..] };
    std::fs::write(&out, image).map_err(|e| format!("{out}: {e}"))?;
    if strip {
        eprintln!("wrote {} bytes to {out}, to be loaded at {:#x}", image.len(), a.origin);
    } else {
        eprintln!("wrote {} bytes to {out}", image.len());
    }
    if symbols {
        for (name, addr) in &a.symbols {
            eprintln!("{addr:08x}  {name}");
        }
    }
    Ok(0)
}

fn cmd_disasm(args: &[String]) -> Result<i32, String> {
    let (mut input, mut base) = (None, LOAD_ADDR);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--base" => base = asm::parse_int(it.next().ok_or("--base needs an address")?)? as u64,
            s if s.starts_with('-') => return Err(format!("unknown option '{s}'")),
            _ => input = Some(a.clone()),
        }
    }
    let input = input.ok_or("disasm needs an input file")?;
    let bytes = std::fs::read(&input).map_err(|e| format!("{input}: {e}"))?;
    for line in disassemble(&bytes, base, None) {
        let off = (line.addr - base) as usize;
        let hex: Vec<String> = bytes[off..off + line.len].iter().map(|b| format!("{b:02x}")).collect();
        // stop quietly if the reader goes away (e.g. `| head`)
        if writeln!(io::stdout(), "{:08x}:  {:<30} {}", line.addr, hex.join(" "), line.text).is_err() {
            break;
        }
    }
    Ok(0)
}

// ---------------------------------------------------------------- fs

/// The address `run` loads programs at; `fs put` warns about a program built for another.
const USER_BASE: u64 = 0x8000;

const FS_COMMANDS: &str =
    "mkfs, ls, put, get, append, rm, rmdir, mkdir, mv, chmod, touch, df, check or upgrade";

/// One line of `ls -l`: `dxr size modified name`.
fn fs_long_line(e: &vcomp::fs::Entry) -> String {
    let flags = format!(
        "{}{}{}",
        if e.is_dir() { 'd' } else { '-' },
        if e.is_exec() { 'x' } else { '-' },
        if e.is_readonly() { 'r' } else { '-' }
    );
    let size = if e.is_dir() { "-".to_string() } else { e.size.to_string() };
    format!("{flags} {size:>10} {} {}{}", vcomp::fs::format_time(e.mtime), e.name, if e.is_dir() { "/" } else { "" })
}

fn fs_list(
    fs: &mut vcomp::fs::Fs,
    path: &str,
    long: bool,
    recursive: bool,
    header: bool,
) -> Result<(), vcomp::fs::FsError> {
    let root = fs.root();
    let entries = fs.list(path, root)?;
    if header {
        println!("{path}:");
    }
    for e in &entries {
        if long {
            println!("{}", fs_long_line(e));
        } else {
            println!("{}{}", e.name, if e.is_dir() { "/" } else { "" });
        }
    }
    if recursive {
        for e in entries.iter().filter(|e| e.is_dir()) {
            println!();
            let sub = format!("{}/{}", path.trim_end_matches('/'), e.name);
            fs_list(fs, &sub, long, true, true)?;
        }
    }
    Ok(())
}

fn cmd_fs(args: &[String]) -> Result<i32, String> {
    use vcomp::fs::{self as vfs, Fs, F_EXEC, F_RO};
    let sub = args.first().map(String::as_str).ok_or_else(|| format!("fs needs a command: {FS_COMMANDS}"))?;
    let mut it = args[1..].iter();
    let (mut pos, mut size, mut long, mut recursive, mut fix) = (Vec::new(), None, false, false, false);
    let mut exec: Vec<String> = Vec::new();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--size" if sub == "mkfs" || sub == "upgrade" => {
                size = Some(parse_bytes(it.next().ok_or("--size needs a size")?)?)
            }
            "--exec" if sub == "upgrade" => exec.push(it.next().ok_or("--exec needs a file name")?.clone()),
            "-l" if sub == "ls" => long = true,
            "-R" if sub == "ls" => recursive = true,
            "--fix" if sub == "check" => fix = true,
            "-x" | "-w" if sub == "chmod" => pos.push(a.clone()),
            "-" => pos.push(a.clone()),
            s if s.starts_with('-') => return Err(format!("unknown option '{s}'")),
            _ => pos.push(a.clone()),
        }
    }
    let image = pos.first().ok_or_else(|| format!("fs {sub} needs a disk image"))?.clone();
    let need = |n: usize, what: &str| -> Result<(), String> {
        if pos.len() == n { Ok(()) } else { Err(format!("usage: vcomp fs {sub} IMAGE{what}")) }
    };
    let fserr = |e: vfs::FsError| format!("{image}: {e}");
    let open_image = |path: &str| -> Result<FileDisk, String> {
        if !std::path::Path::new(path).exists() {
            return Err(format!("{path}: no such disk image (make one with `vcomp fs mkfs {path} --size SIZE`)"));
        }
        FileDisk::open(path).map_err(|e| e.to_string())
    };
    match sub {
        "mkfs" => {
            need(1, " [--size SIZE]")?;
            let mut disk = FileDisk::open_or_create(&image, size)?;
            Fs::mkfs(&mut disk).map_err(fserr)?;
            let fs = Fs::mount(&mut disk).map_err(fserr)?;
            println!(
                "formatted {image}: {} sectors, {} FAT sector(s), {} free",
                fs.total_sectors(),
                fs.fat_sectors(),
                fs.free_sectors()
            );
        }
        "ls" => {
            if pos.len() > 2 {
                return Err("usage: vcomp fs ls [-l] [-R] IMAGE [PATH]".to_string());
            }
            let path = pos.get(1).map(String::as_str).unwrap_or("/");
            let mut disk = open_image(&image)?;
            let mut fs = Fs::mount(&mut disk).map_err(fserr)?;
            let root = fs.root();
            let e = fs.stat(path, root).map_err(fserr)?;
            if e.is_dir() {
                fs_list(&mut fs, path, long, recursive, recursive).map_err(fserr)?;
            } else if long {
                println!("{}", fs_long_line(&e));
            } else {
                println!("{}", e.name);
            }
        }
        "put" => {
            if pos.len() < 2 || pos.len() > 3 {
                return Err("usage: vcomp fs put IMAGE FILE [PATH]".to_string());
            }
            let file = &pos[1];
            let is_asm = file.ends_with(".asm") || file.ends_with(".s");
            let (data, default_name) = if is_asm {
                let a = asm::assemble_file(file).map_err(|e| format!("{file}: {e}"))?;
                if a.origin != USER_BASE {
                    eprintln!(
                        "warning: {file} is built to load at {:#x}, but the monitor runs programs at {USER_BASE:#x} \
                         (start it with `.org {USER_BASE:#x}`)",
                        a.origin
                    );
                }
                let stem = std::path::Path::new(file).file_stem().and_then(|s| s.to_str()).unwrap_or("program");
                (a.image[(a.origin - LOAD_ADDR) as usize..].to_vec(), stem.to_string())
            } else {
                let base = std::path::Path::new(file).file_name().and_then(|s| s.to_str()).unwrap_or(file);
                (std::fs::read(file).map_err(|e| format!("{file}: {e}"))?, base.to_string())
            };
            let mut dest = pos.get(2).cloned().unwrap_or(default_name.clone());
            let mut disk = open_image(&image)?;
            let mut fs = Fs::mount(&mut disk).map_err(fserr)?;
            let root = fs.root();
            if fs.stat(&dest, root).is_ok_and(|e| e.is_dir()) {
                dest = format!("{}/{}", dest.trim_end_matches('/'), default_name);
            }
            fs.write_as(&dest, root, &data, if is_asm { F_EXEC } else { 0 }).map_err(fserr)?;
            let e = fs.stat(&dest, root).map_err(fserr)?;
            println!("{dest}: {} bytes{}", e.size, if is_asm { " (executable)" } else { "" });
        }
        "get" => {
            if pos.len() < 2 || pos.len() > 3 {
                return Err("usage: vcomp fs get IMAGE PATH [OUT]".to_string());
            }
            let mut disk = open_image(&image)?;
            let mut fs = Fs::mount(&mut disk).map_err(fserr)?;
            let root = fs.root();
            let data = fs.read(&pos[1], root).map_err(fserr)?;
            match pos.get(2).map(String::as_str) {
                Some("-") => io::stdout().write_all(&data).map_err(|e| e.to_string())?,
                out => {
                    let base = pos[1].rsplit('/').next().unwrap_or(&pos[1]);
                    let out = out.unwrap_or(base);
                    std::fs::write(out, &data).map_err(|e| format!("{out}: {e}"))?;
                    eprintln!("wrote {} bytes to {out}", data.len());
                }
            }
        }
        "append" => {
            need(3, " PATH FILE")?;
            let data = std::fs::read(&pos[2]).map_err(|e| format!("{}: {e}", pos[2]))?;
            let mut disk = open_image(&image)?;
            let mut fs = Fs::mount(&mut disk).map_err(fserr)?;
            let root = fs.root();
            fs.append(&pos[1], root, &data).map_err(fserr)?;
            println!("{}: {} bytes now", pos[1], fs.stat(&pos[1], root).map_err(fserr)?.size);
        }
        "rm" | "rmdir" | "mkdir" | "touch" => {
            need(2, " PATH")?;
            let mut disk = open_image(&image)?;
            let mut fs = Fs::mount(&mut disk).map_err(fserr)?;
            let root = fs.root();
            match sub {
                "rm" => fs.remove(&pos[1], root),
                "rmdir" => fs.rmdir(&pos[1], root),
                "mkdir" => fs.mkdir(&pos[1], root),
                _ => fs.touch(&pos[1], root),
            }
            .map_err(fserr)?;
        }
        "mv" => {
            need(3, " FROM TO")?;
            let mut disk = open_image(&image)?;
            let mut fs = Fs::mount(&mut disk).map_err(fserr)?;
            let root = fs.root();
            fs.rename(&pos[1], &pos[2], root).map_err(fserr)?;
        }
        "chmod" => {
            need(3, " +x|-x|+w|-w PATH")?;
            let (set, clear) = match pos[1].as_str() {
                "+x" => (F_EXEC, 0),
                "-x" => (0, F_EXEC),
                "+w" => (0, F_RO),
                "-w" => (F_RO, 0),
                m => return Err(format!("unknown mode '{m}' (+x -x +w -w)")),
            };
            let mut disk = open_image(&image)?;
            let mut fs = Fs::mount(&mut disk).map_err(fserr)?;
            let root = fs.root();
            fs.chmod(&pos[2], root, set, clear).map_err(fserr)?;
        }
        "df" => {
            need(1, "")?;
            let mut disk = open_image(&image)?;
            let fs = Fs::mount(&mut disk).map_err(fserr)?;
            let (total, free) = (fs.total_sectors(), fs.free_sectors());
            println!("{total} sectors: {} for the file system itself, {} used, {free} free", fs.fat_sectors() + 1, total - free - fs.fat_sectors() - 1);
            println!("{} bytes free", free * vfs::SECTOR);
        }
        "check" => {
            need(1, " [--fix]")?;
            let mut disk = open_image(&image)?;
            let mut fs = Fs::mount(&mut disk).map_err(fserr)?;
            let rep = fs.fsck(fix).map_err(fserr)?;
            for f in &rep.findings {
                println!("{}{}", if fix { "fixed: " } else { "" }, f.msg);
            }
            if fix {
                let again = fs.fsck(false).map_err(fserr)?;
                for f in &again.findings {
                    println!("still wrong: {}", f.msg);
                }
                if !again.findings.is_empty() {
                    return Ok(1);
                }
            } else if !rep.findings.is_empty() {
                return Ok(1);
            }
            println!(
                "ok: {} file(s), {} director{}, {} sectors free",
                rep.files,
                rep.dirs,
                if rep.dirs == 1 { "y" } else { "ies" },
                fs.free_sectors()
            );
        }
        "upgrade" => {
            need(2, " NEW [--size SIZE] [--exec NAME]...")?;
            let new = &pos[1];
            if std::path::Path::new(new).exists() {
                return Err(format!("{new} already exists (upgrade writes a new image and never overwrites one)"));
            }
            let mut old = open_image(&image)?;
            let bytes = size.unwrap_or(vcomp::disk::Storage::len(&old));
            let mut newdisk = FileDisk::create(new, bytes)?;
            match vfs::upgrade(&mut old, &mut newdisk, &exec, None) {
                Ok(n) => println!("copied {n} file(s) from {image} to {new}"),
                Err(e) => {
                    let _ = std::fs::remove_file(new);
                    return Err(format!("{image}: {e}"));
                }
            }
        }
        other => return Err(format!("unknown fs command '{other}' ({FS_COMMANDS})")),
    }
    Ok(0)
}

// ---------------------------------------------------------------- tui

#[cfg(feature = "tui")]
fn cmd_tui(args: &[String]) -> Result<i32, String> {
    let autorun = args.iter().any(|a| a == "--run");
    let rest: Vec<String> = args.iter().filter(|a| *a != "--run").cloned().collect();
    let mut o = parse_run(&rest)?;
    if o.trace || o.debug || o.dump || o.input.is_some() || o.save.is_some() {
        return Err("tui does not take --trace, --debug, --dump, --input or --save (use :save)".to_string());
    }
    let (image, symbols, code_len) = load_program(&o.file)?;
    let restore = read_snapshot(&mut o)?;
    // create the image now, so a bad --disk is reported before the screen is taken over
    if let Some(path) = &o.disk {
        FileDisk::open_or_create(path, o.disk_size)?;
    }
    let snapshot_path = match o.file.rsplit_once('.') {
        Some((stem, _)) => format!("{stem}.vcs"),
        None => format!("{}.vcs", o.file),
    };
    let breakpoints = o
        .breaks
        .iter()
        .map(|b| vcomp::tui::resolve_location(&symbols, b))
        .collect::<Result<Vec<_>, _>>()?;
    vcomp::tui::run(vcomp::tui::Config {
        image,
        symbols,
        ram: o.ram,
        breakpoints,
        max_steps: o.max_steps,
        autorun,
        code_len,
        restore,
        snapshot_path,
        disk: o.disk.clone(),
        audio: o.audio.clone(),
    })
}

#[cfg(not(feature = "tui"))]
fn cmd_tui(_args: &[String]) -> Result<i32, String> {
    Err("this build has no TUI; rebuild with the default `tui` feature".to_string())
}

// ---------------------------------------------------------------- run

struct RunOpts {
    file: String,
    ram: usize,
    trace: bool,
    debug: bool,
    breaks: Vec<String>,
    max_steps: Option<u64>,
    dump: bool,
    input: Option<String>,
    restore: Option<String>,
    save: Option<String>,
    ram_set: bool,
    disk: Option<String>,
    disk_size: Option<u64>,
    audio: vcomp::audio::AudioOpts,
}

fn parse_run(args: &[String]) -> Result<RunOpts, String> {
    let mut o = RunOpts {
        file: String::new(),
        ram: 1 << 20,
        trace: false,
        debug: false,
        breaks: Vec::new(),
        max_steps: None,
        dump: false,
        input: None,
        restore: None,
        save: None,
        ram_set: false,
        disk: None,
        disk_size: None,
        audio: Default::default(),
    };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--ram" => {
                o.ram = parse_size(it.next().ok_or("--ram needs a size")?)?;
                o.ram_set = true;
            }
            "--restore" => o.restore = Some(it.next().ok_or("--restore needs a file")?.clone()),
            "--save" => o.save = Some(it.next().ok_or("--save needs a file")?.clone()),
            "--trace" | "-t" => o.trace = true,
            "--debug" | "-d" => o.debug = true,
            "--break" | "-b" => o.breaks.push(it.next().ok_or("--break needs a location")?.clone()),
            "--max-steps" => {
                let v = it.next().ok_or("--max-steps needs a number")?;
                o.max_steps = Some(v.parse().map_err(|_| format!("invalid step count '{v}'"))?);
            }
            "--dump" => o.dump = true,
            "--audio" => o.audio.play = true,
            "--wav" => o.audio.wav = Some(it.next().ok_or("--wav needs a file")?.clone()),
            "--disk" => o.disk = Some(it.next().ok_or("--disk needs a file")?.clone()),
            "--disk-size" => {
                let v = it.next().ok_or("--disk-size needs a size")?;
                let n = parse_bytes(v)?;
                if n == 0 {
                    return Err("--disk-size must be at least one byte (it is rounded up to 512)".to_string());
                }
                o.disk_size = Some(n);
            }
            "--input" => o.input = Some(it.next().ok_or("--input needs a file")?.clone()),
            s if s.starts_with('-') => return Err(format!("unknown option '{s}'")),
            _ => {
                if !o.file.is_empty() {
                    return Err("only one program file may be given".to_string());
                }
                o.file = a.clone();
            }
        }
    }
    if o.file.is_empty() {
        return Err("run needs a program file".to_string());
    }
    if o.disk_size.is_some() && o.disk.is_none() {
        return Err("--disk-size needs --disk FILE".to_string());
    }
    Ok(o)
}

/// Read the `--restore` file, if any, and adopt its RAM size unless `--ram` was given.
fn read_snapshot(o: &mut RunOpts) -> Result<Option<Vec<u8>>, String> {
    let Some(path) = &o.restore else { return Ok(None) };
    let bytes = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
    if !o.ram_set {
        o.ram = vcomp::cpu::snapshot_ram_size(&bytes).map_err(|e| format!("{path}: {e}"))?;
    }
    Ok(Some(bytes))
}

fn cmd_run(args: &[String]) -> Result<i32, String> {
    let mut o = parse_run(args)?;
    let (image, symbols, _) = load_program(&o.file)?;
    let restore = read_snapshot(&mut o)?;
    let keyboard: Box<dyn std::io::Read + Send> = match &o.input {
        Some(path) => Box::new(std::fs::File::open(path).map_err(|e| format!("{path}: {e}"))?),
        // the debugger owns stdin, so the guest keyboard is empty unless --input is given
        None if o.debug || !o.breaks.is_empty() => Box::new(std::io::empty()),
        // an interactive terminal gets cbreak mode: keys arrive as they are pressed
        None if vcomp::term::stdin_is_tty() => Box::new(vcomp::term::TtyKeyboard::new()),
        None => Box::new(io::stdin()),
    };
    let mut cpu = Cpu::new(o.ram, keyboard, Box::new(io::stdout()));
    cpu.load_image(&image)?;
    if let Some(path) = &o.disk {
        cpu.attach_disk(Box::new(FileDisk::open_or_create(path, o.disk_size)?));
    }
    for sink in o.audio.sinks()? {
        cpu.attach_audio(sink);
    }
    if let Some(snap) = &restore {
        cpu.load_state(snap)?;
    }

    let mut s = Session::new(cpu, symbols, o.trace, o.max_steps);
    for b in &o.breaks {
        let addr = s.resolve(b)?;
        s.breakpoints.insert(addr);
    }

    let code = if o.debug {
        s.debug_loop()
    } else {
        match s.exec(None, true) {
            Stop::Breakpoint => {
                eprintln!("breakpoint at {}", s.describe_addr(s.cpu.pc));
                s.debug_loop()
            }
            other => s.finish(other),
        }
    };
    s.cpu.flush();
    // let the notes still queued play out (a WAV file gets its header, a player is waited for)
    for problem in s.cpu.audio_finish() {
        eprintln!("{problem}");
    }
    if let Some(path) = &o.save {
        std::fs::write(path, s.cpu.save_state()).map_err(|e| format!("{path}: {e}"))?;
        eprintln!("snapshot written to {path}");
    }
    if o.dump {
        s.print_regs();
    }
    Ok(code)
}

enum Stop {
    Breakpoint,
    Limit,
    MaxSteps,
    Halted(i32),
    Fault(Fault),
}

struct Session {
    cpu: Cpu,
    symbols: BTreeMap<String, u64>,
    rev: HashMap<u64, String>,
    breakpoints: BTreeSet<u64>,
    trace: bool,
    max_steps: Option<u64>,
    finished: Option<i32>,
}

fn flags_str(f: u64) -> String {
    let mut s = String::new();
    for (bit, ch) in [(FLAG_Z, 'Z'), (FLAG_N, 'N'), (FLAG_C, 'C'), (FLAG_V, 'V'), (FLAG_IE, 'I')] {
        s.push(if f & bit != 0 { ch } else { '-' });
    }
    s
}

impl Session {
    fn new(cpu: Cpu, symbols: BTreeMap<String, u64>, trace: bool, max_steps: Option<u64>) -> Session {
        let rev = symbols.iter().map(|(k, v)| (*v, k.clone())).collect();
        Session { cpu, symbols, rev, breakpoints: BTreeSet::new(), trace, max_steps, finished: None }
    }

    fn resolve(&self, s: &str) -> Result<u64, String> {
        if let Some(a) = self.symbols.get(s.trim()) {
            return Ok(*a);
        }
        asm::parse_int(s).map(|v| v as u64).map_err(|_| format!("unknown location '{s}'"))
    }

    fn describe_addr(&self, a: u64) -> String {
        match self.rev.get(&a) {
            Some(n) => format!("{a:#x} <{n}>"),
            None => format!("{a:#x}"),
        }
    }

    /// Run up to `limit` steps (unbounded if None). Breakpoints are honoured when
    /// `check_breaks` is set, except at the very first instruction.
    fn exec(&mut self, limit: Option<u64>, check_breaks: bool) -> Stop {
        let mut done = 0u64;
        loop {
            if let Some(l) = limit {
                if done >= l {
                    return Stop::Limit;
                }
            }
            if let Some(m) = self.max_steps {
                if self.cpu.steps >= m {
                    return Stop::MaxSteps;
                }
            }
            if check_breaks && done > 0 && self.breakpoints.contains(&self.cpu.pc) {
                return Stop::Breakpoint;
            }
            let before = self.cpu.regs;
            let before_flags = self.cpu.flags;
            match self.cpu.step() {
                Ok(Step::Executed { pc, instr }) => {
                    if self.trace {
                        let mut line = format!("{pc:08x}: {:<34}", instr.to_asm(pc, Some(&self.rev)));
                        for i in 0..16 {
                            if before[i] != self.cpu.regs[i] {
                                line.push_str(&format!(" {}={:#x}", reg_name(i as u8), self.cpu.regs[i]));
                            }
                        }
                        if before_flags != self.cpu.flags {
                            line.push_str(&format!(" flags={}", flags_str(self.cpu.flags)));
                        }
                        eprintln!("{line}");
                    }
                }
                Ok(Step::Interrupt(v)) => {
                    if self.trace {
                        let arg = self.cpu.read(FAULT_ARG_ADDR, 8).unwrap_or(0);
                        eprintln!(
                            "-- {} (vector {v}, arg={arg:#x}): entering handler at {}",
                            vector_name(v),
                            self.describe_addr(self.cpu.pc)
                        );
                    }
                }
                Ok(Step::Halted(c)) => return Stop::Halted(c),
                Err(f) => return Stop::Fault(f),
            }
            done += 1;
        }
    }

    /// Report a terminal stop and return the process exit code.
    fn finish(&mut self, stop: Stop) -> i32 {
        self.cpu.flush();
        match stop {
            Stop::Halted(c) => {
                self.finished = Some(c);
                if self.trace {
                    eprintln!("-- halted (exit code {c}) after {} steps", self.cpu.steps);
                }
                c
            }
            Stop::Fault(f) => {
                eprintln!("fault at pc={}: {f}", self.describe_addr(self.cpu.pc));
                self.print_regs();
                self.finished = Some(1);
                1
            }
            Stop::MaxSteps => {
                eprintln!("stopped: step limit reached at pc={}", self.describe_addr(self.cpu.pc));
                self.finished = Some(3);
                3
            }
            Stop::Breakpoint | Stop::Limit => 0,
        }
    }

    fn print_regs(&self) {
        let c = &self.cpu;
        for row in 0..4 {
            let mut line = String::new();
            for col in 0..4 {
                let i = row * 4 + col;
                line.push_str(&format!("{:>3}={:016x}  ", reg_name(i as u8), c.regs[i]));
            }
            eprintln!("{}", line.trim_end());
        }
        eprintln!("pc={:016x}  flags={}  steps={}", c.pc, flags_str(c.flags), c.steps);
    }

    fn show_position(&self) {
        match self.cpu.fetch(self.cpu.pc) {
            Ok(i) => eprintln!("=> {:08x}: {}", self.cpu.pc, i.to_asm(self.cpu.pc, Some(&self.rev))),
            Err(f) => eprintln!("=> {:08x}: <{f}>", self.cpu.pc),
        }
    }

    fn debug_loop(&mut self) -> i32 {
        eprintln!("vcomp debugger - type 'help' for commands");
        let stdin = io::stdin();
        loop {
            if self.finished.is_none() {
                self.show_position();
            }
            eprint!("(dbg) ");
            let _ = io::stderr().flush();
            self.cpu.flush();
            let mut line = String::new();
            if stdin.lock().read_line(&mut line).unwrap_or(0) == 0 {
                return self.finished.unwrap_or(0);
            }
            let parts: Vec<&str> = line.split_whitespace().collect();
            let Some(cmd) = parts.first() else { continue };
            let arg = &parts[1..];
            match *cmd {
                "q" | "quit" | "exit" => return self.finished.unwrap_or(0),
                "h" | "help" | "?" => eprintln!(
                    "  s|step [n]      execute n instructions (default 1)\n  \
                     c|continue      run to the next breakpoint or the end\n  \
                     b|break LOC     set a breakpoint (address or label)\n  \
                     d|delete LOC    remove a breakpoint\n  \
                     bl              list breakpoints\n  \
                     r|regs          show registers\n  \
                     x ADDR [n]      hex dump n bytes (default 64)\n  \
                     dis [ADDR] [n]  disassemble n instructions (default 8, from pc)\n  \
                     trace on|off    toggle instruction tracing\n  \
                     save FILE       write a snapshot of the machine\n  \
                     load FILE       restore a snapshot\n  \
                     q|quit          leave the debugger"
                ),
                "s" | "step" | "c" | "continue" => {
                    if self.finished.is_some() {
                        eprintln!("program has finished (q to quit)");
                        continue;
                    }
                    let stepping = matches!(*cmd, "s" | "step");
                    let n = if stepping {
                        match arg.first().map(|a| a.parse::<u64>()) {
                            None => Some(1),
                            Some(Ok(n)) => Some(n),
                            Some(Err(_)) => {
                                eprintln!("invalid step count");
                                continue;
                            }
                        }
                    } else {
                        None
                    };
                    // stepping may land on a breakpoint without stopping early; continuing may not
                    match self.exec(n, !stepping) {
                        Stop::Breakpoint => eprintln!("breakpoint at {}", self.describe_addr(self.cpu.pc)),
                        Stop::Limit => {}
                        other => {
                            let code = self.finish(other);
                            if self.finished == Some(code) && code == 0 {
                                eprintln!("program halted (exit code 0)");
                            } else if self.finished.is_some() {
                                eprintln!("program ended (exit code {code})");
                            }
                        }
                    }
                }
                "b" | "break" | "d" | "delete" => {
                    let Some(loc) = arg.first() else {
                        eprintln!("needs a location");
                        continue;
                    };
                    match self.resolve(loc) {
                        Ok(a) => {
                            if matches!(*cmd, "b" | "break") {
                                self.breakpoints.insert(a);
                                eprintln!("breakpoint set at {}", self.describe_addr(a));
                            } else if self.breakpoints.remove(&a) {
                                eprintln!("breakpoint removed at {}", self.describe_addr(a));
                            } else {
                                eprintln!("no breakpoint at {}", self.describe_addr(a));
                            }
                        }
                        Err(e) => eprintln!("{e}"),
                    }
                }
                "bl" | "breakpoints" => {
                    if self.breakpoints.is_empty() {
                        eprintln!("no breakpoints");
                    }
                    for a in &self.breakpoints {
                        eprintln!("  {}", self.describe_addr(*a));
                    }
                }
                "r" | "regs" => self.print_regs(),
                "save" | "load" => {
                    let Some(path) = arg.first() else {
                        eprintln!("usage: {cmd} FILE");
                        continue;
                    };
                    if *cmd == "save" {
                        match std::fs::write(path, self.cpu.save_state()) {
                            Ok(()) => eprintln!("snapshot written to {path}"),
                            Err(e) => eprintln!("{path}: {e}"),
                        }
                    } else {
                        match std::fs::read(path).map_err(|e| e.to_string()).and_then(|b| self.cpu.load_state(&b)) {
                            Ok(()) => {
                                self.finished = self.cpu.halted;
                                eprintln!("snapshot restored from {path}");
                            }
                            Err(e) => eprintln!("{path}: {e}"),
                        }
                    }
                }
                "trace" => match arg.first().copied() {
                    Some("on") => self.trace = true,
                    Some("off") => self.trace = false,
                    _ => eprintln!("usage: trace on|off"),
                },
                "x" => {
                    let Some(loc) = arg.first() else {
                        eprintln!("usage: x ADDR [n]");
                        continue;
                    };
                    let n = arg.get(1).and_then(|v| v.parse::<usize>().ok()).unwrap_or(64);
                    match self.resolve(loc) {
                        Ok(a) => self.hexdump(a, n),
                        Err(e) => eprintln!("{e}"),
                    }
                }
                "dis" => {
                    let addr = match arg.first() {
                        Some(l) => match self.resolve(l) {
                            Ok(a) => a,
                            Err(e) => {
                                eprintln!("{e}");
                                continue;
                            }
                        },
                        None => self.cpu.pc,
                    };
                    let n = arg.get(1).and_then(|v| v.parse::<usize>().ok()).unwrap_or(8);
                    let mem = self.cpu.mem();
                    let start = (addr as usize).min(mem.len());
                    let end = (start + n * 10).min(mem.len());
                    for l in disassemble(&mem[start..end], addr, Some(&self.rev)).into_iter().take(n) {
                        let mark = if l.addr == self.cpu.pc { "=>" } else { "  " };
                        eprintln!("{mark} {:08x}: {}", l.addr, l.text);
                    }
                }
                other => eprintln!("unknown command '{other}' (try 'help')"),
            }
        }
    }

    fn hexdump(&self, addr: u64, n: usize) {
        let mem = self.cpu.mem();
        let start = (addr as usize).min(mem.len());
        let end = start.saturating_add(n).min(mem.len());
        for (row, chunk) in mem[start..end].chunks(16).enumerate() {
            let hex: Vec<String> = chunk.iter().map(|b| format!("{b:02x}")).collect();
            let text: String = chunk
                .iter()
                .map(|&b| if (0x20..0x7f).contains(&b) { b as char } else { '.' })
                .collect();
            eprintln!("{:08x}:  {:<47}  {}", start + row * 16, hex.join(" "), text);
        }
        if start == end {
            eprintln!("address out of range");
        }
    }
}
