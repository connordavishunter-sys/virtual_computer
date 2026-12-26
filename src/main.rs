use std::io::{self, Write};
use pebble::cpu::{cause_name, Cpu, Fault, Step, CAUSE_INTERRUPT};
use pebble::disasm::{disassemble, reg_name};
use pebble::disk::FileDisk;

const USAGE: &str = "\
pebble - a simple 64-bit virtual computer (RISC-V RV64IMAC, Sv39)

USAGE:
  pebble                                   open the terminal interface (menus, mouse, debugger)
  pebble tui [prog.bin|prog.elf] [options] the same, with a program loaded
  pebble run <prog.bin|prog.elf> [options] run a program in this terminal, no interface
  pebble boot <kernel> [options]           boot a kernel under OpenSBI, with a device tree (see BOOT below)
  pebble dtb <file> [--ram SIZE] [--append ARGS]   write the machine's device tree (dtc -I dtb -O dts shows it)
  pebble disasm <prog.bin> [--base ADDR]   (default base 0x80000000)
  pebble fs <command> <image> ...   files and directories on a disk image (see FS below)

The program is a flat binary (loaded at 0x80000000, the start of RAM, where execution begins) or
an ELF executable (loaded where its segments say, started at its entry point). The machine starts
in machine mode with sp at the top of RAM. Memory map, CPU and devices: README.md.

TERMINAL INTERFACE: pebble with no arguments opens it (when run in a terminal). File > Open program
loads a program, File > Attach disk picks a disk image, File > Settings configures the machine; every
menu and dialog works with the mouse or the keyboard (F10 opens the menus, F1 lists the keys). Settings
are kept in ~/.config/pebble/config (or $PEBBLE_CONFIG). `tui` accepts --ram, --disk, --disk-size,
--steps-timer, --audio, --volume, --wav and --restore, and starts the program paused unless --run is given.

BOOT: `boot` starts OpenSBI (found where QEMU installs it, or --firmware FILE or $PEBBLE_FIRMWARE) in
machine mode at the start of RAM, with a device tree, and OpenSBI starts the kernel in supervisor mode.
The kernel is a RISC-V Linux Image, an ELF file, or any flat binary (loaded at 0x80200000). Options:
--initrd FILE, --append ARGS (the kernel command line; default is console=ttyS0 earlycon),
--firmware FILE, and the run options below; --ram defaults to 128M. The console is the 16550 UART, on stdin and stdout.

RUN OPTIONS:
  --ram SIZE         RAM size, e.g. 64K, 16M, 1G (default 16M)
  --trace, -t        print every executed instruction and every trap (stderr)
  --input FILE       feed the guest keyboard from FILE instead of stdin
  --disk FILE        attach FILE as the guest's disk (512-byte sectors; changes are written to it). Linux sees it
                     as /dev/vda (a virtio block device); bare-metal programs use the DISK_CMD register
  --disk-size SIZE   create FILE with this size if it does not exist (e.g. 64K, 10M); if it does
                     exist the size must match
  --audio            play the sound live: straight to ALSA (PipeWire and PulseAudio answer to it), else
                     through a player (paplay, pw-cat, aplay or ffplay). PEBBLE_AUDIO=alsa or =player insists
  --volume N         with --audio: how loud, 0 to 100 (default 100)
  --wav FILE         write the sound device's output to FILE (16-bit mono 44.1 kHz WAV); with --audio, both
  --max-steps N      stop after N steps
  --steps-timer N    make the timer tick once per N instructions instead of by the host clock (deterministic)
  --dump             print registers when the program ends
  --stats            print instructions executed, time taken and MIPS when the program ends
  --restore FILE     start from a snapshot (the program is still loaded first)
  --save FILE        write a snapshot when the run ends (including at --max-steps)

FS: the version 2 file system (docs/vcfs2.md): directories, growable files, times, crash-safe writes.
  pebble fs mkfs IMAGE [--size SIZE]    format, using the whole disk (--size creates the image)
  pebble fs ls [-l] [-R] IMAGE [PATH]   list a directory (-l: flags, size, modified time; -R: recurse)
  pebble fs put IMAGE FILE [PATH] [-x]  add or replace a file (named after FILE unless PATH says
                                       otherwise; -x makes it executable)
  pebble fs get IMAGE PATH [OUT]        copy a file out (OUT defaults to its name; - is stdout)
  pebble fs append IMAGE PATH FILE      add FILE's bytes to the end of a file
  pebble fs mkdir|rmdir|rm|touch IMAGE PATH
  pebble fs mv IMAGE FROM TO            rename or move (into TO if it is a directory)
  pebble fs chmod IMAGE +x|-x|+w|-w PATH   executable / read-only (-w makes read-only)
  pebble fs df IMAGE                    free space
  pebble fs check IMAGE [--fix]         check the whole disk; --fix repairs what a crash can leave
  pebble fs upgrade OLD NEW [--size SIZE] [--exec NAME]...   copy a version 1 disk into a new version 2 image
  Paths use / and may contain . and ..; they start at the root.

Guest output goes to stdout; trace output goes to stderr. The guest keyboard reads stdin (a terminal
is put in cbreak mode on first use; Ctrl-C quits with status 130).
";

const FS_COMMANDS: &str =
    "mkfs, ls, put, get, append, rm, rmdir, mkdir, mv, chmod, touch, df, check or upgrade";

fn main() {
    // never leave the terminal in cbreak mode, even after a panic
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        pebble::term::restore();
        default_hook(info);
    }));
    let code = match real_main() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    };
    pebble::term::restore();
    std::process::exit(code);
}

fn real_main() -> Result<i32, String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None if pebble::term::stdin_is_tty() && io::IsTerminal::is_terminal(&io::stdout()) => cmd_tui(&[]),
        Some("tui") => cmd_tui(&args[1..]),
        Some("run") => cmd_run(&args[1..], false),
        Some("boot") => cmd_run(&args[1..], true),
        Some("dtb") => cmd_dtb(&args[1..]),
        Some("fs") => cmd_fs(&args[1..]),
        Some("disasm") => cmd_disasm(&args[1..]),
        Some("-h") | Some("--help") | Some("help") | None => {
            print!("{USAGE}");
            Ok(0)
        }
        Some(other) => Err(format!("unknown command '{other}'\n\n{USAGE}")),
    }
}

use pebble::util::{parse_bytes, parse_int, parse_ram as parse_size};

// ---------------------------------------------------------------- disasm

/// An instruction in hex: four digits if it is compressed, eight if not.
fn hex_inst(inst: u32) -> String {
    if inst & 3 == 3 {
        format!("{inst:08x}")
    } else {
        format!("{:04x}    ", inst & 0xFFFF)
    }
}

fn cmd_disasm(args: &[String]) -> Result<i32, String> {
    let (mut input, mut base) = (None, pebble::platform::RAM_BASE);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--base" => base = parse_int(it.next().ok_or("--base needs an address")?)?,
            s if s.starts_with('-') => return Err(format!("unknown option '{s}'")),
            _ => input = Some(a.clone()),
        }
    }
    let input = input.ok_or("disasm needs an input file")?;
    let bytes = std::fs::read(&input).map_err(|e| format!("{input}: {e}"))?;
    let mut at = 0;
    while at < bytes.len() {
        let half = u16::from_le_bytes([bytes[at], *bytes.get(at + 1).unwrap_or(&0)]);
        let len = pebble::disasm::inst_len(half);
        let mut buf = [0u8; 4];
        let n = len.min(bytes.len() - at);
        buf[..n].copy_from_slice(&bytes[at..at + n]);
        let (pc, inst) = (base + at as u64, u32::from_le_bytes(buf));
        println!("{pc:08x}: {}  {}", hex_inst(inst), disassemble(inst, pc));
        at += len;
    }
    Ok(0)
}

// ---------------------------------------------------------------- fs

fn fs_long_line(e: &pebble::fs::Entry) -> String {
    let flags = format!(
        "{}{}{}",
        if e.is_dir() { 'd' } else { '-' },
        if e.is_exec() { 'x' } else { '-' },
        if e.is_readonly() { 'r' } else { '-' }
    );
    let size = if e.is_dir() { "-".to_string() } else { e.size.to_string() };
    format!("{flags} {size:>10} {} {}{}", pebble::fs::format_time(e.mtime), e.name, if e.is_dir() { "/" } else { "" })
}

fn fs_list(
    fs: &mut pebble::fs::Fs,
    path: &str,
    long: bool,
    recursive: bool,
    header: bool,
) -> Result<(), pebble::fs::FsError> {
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
    use pebble::fs::{self as vfs, Fs, F_EXEC, F_RO};
    let sub = args.first().map(String::as_str).ok_or_else(|| format!("fs needs a command: {FS_COMMANDS}"))?;
    let mut it = args[1..].iter();
    let (mut pos, mut size, mut long, mut recursive, mut fix) = (Vec::new(), None, false, false, false);
    let mut exec: Vec<String> = Vec::new();
    let mut exec_put = false;
    while let Some(a) = it.next() {
        match a.as_str() {
            "--size" if sub == "mkfs" || sub == "upgrade" => {
                size = Some(parse_bytes(it.next().ok_or("--size needs a size")?)?)
            }
            "--exec" if sub == "upgrade" => exec.push(it.next().ok_or("--exec needs a file name")?.clone()),
            "-x" | "--exec" if sub == "put" => exec_put = true,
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
        if pos.len() == n { Ok(()) } else { Err(format!("usage: pebble fs {sub} IMAGE{what}")) }
    };
    let fserr = |e: vfs::FsError| format!("{image}: {e}");
    let open_image = |path: &str| -> Result<FileDisk, String> {
        if !std::path::Path::new(path).exists() {
            return Err(format!("{path}: no such disk image (make one with `pebble fs mkfs {path} --size SIZE`)"));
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
                return Err("usage: pebble fs ls [-l] [-R] IMAGE [PATH]".to_string());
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
                return Err("usage: pebble fs put IMAGE FILE [PATH]".to_string());
            }
            let file = &pos[1];
            let base = std::path::Path::new(file).file_name().and_then(|s| s.to_str()).unwrap_or(file);
            let (data, default_name) = (std::fs::read(file).map_err(|e| format!("{file}: {e}"))?, base.to_string());
            let mut dest = pos.get(2).cloned().unwrap_or(default_name.clone());
            let mut disk = open_image(&image)?;
            let mut fs = Fs::mount(&mut disk).map_err(fserr)?;
            let root = fs.root();
            if fs.stat(&dest, root).is_ok_and(|e| e.is_dir()) {
                dest = format!("{}/{}", dest.trim_end_matches('/'), default_name);
            }
            fs.write_as(&dest, root, &data, if exec_put { F_EXEC } else { 0 }).map_err(fserr)?;
            let e = fs.stat(&dest, root).map_err(fserr)?;
            println!("{dest}: {} bytes{}", e.size, if exec_put { " (executable)" } else { "" });
        }
        "get" => {
            if pos.len() < 2 || pos.len() > 3 {
                return Err("usage: pebble fs get IMAGE PATH [OUT]".to_string());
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
            let bytes = size.unwrap_or(pebble::disk::Storage::len(&old));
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

fn cmd_tui(args: &[String]) -> Result<i32, String> {
    use pebble::tui::{settings::Settings, Launch};
    if !pebble::term::stdin_is_tty() || !io::IsTerminal::is_terminal(&io::stdout()) {
        return Err("the terminal interface needs a terminal (use `pebble run` for scripts)".to_string());
    }
    let mut settings = Settings::load();
    let (mut program, mut restore) = (None, None);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--ram" => {
                let v = it.next().ok_or("--ram needs a size")?;
                parse_size(v)?;
                settings.ram = v.clone();
            }
            "--disk" => settings.disk = it.next().ok_or("--disk needs a file")?.clone(),
            "--disk-size" => {
                let v = it.next().ok_or("--disk-size needs a size")?;
                parse_bytes(v)?;
                settings.disk_size = v.clone();
            }
            "--steps-timer" => {
                let v = it.next().ok_or("--steps-timer needs a number")?;
                match v.parse::<u64>() {
                    Ok(n) if n > 0 => {
                        settings.steps_timer = true;
                        settings.steps_per_tick = n.to_string();
                    }
                    _ => return Err(format!("invalid instruction count '{v}'")),
                }
            }
            "--audio" => settings.audio_play = true,
            "--wav" => settings.wav = it.next().ok_or("--wav needs a file")?.clone(),
            "--volume" => {
                settings.volume = it.next().ok_or("--volume needs a number from 0 to 100")?.clone();
                settings.volume_percent()?;
            }
            "--run" => settings.autorun = true,
            "--restore" => restore = Some(it.next().ok_or("--restore needs a file")?.clone()),
            s if s.starts_with('-') => return Err(format!("unknown option '{s}'")),
            _ => {
                if program.is_some() {
                    return Err("only one program file may be given".to_string());
                }
                program = Some(a.clone());
            }
        }
    }
    if restore.is_some() && program.is_none() {
        return Err("--restore needs a program file".to_string());
    }
    pebble::tui::run(Launch { settings, program, restore, config: None })
}


// ---------------------------------------------------------------- run

struct RunOpts {
    /// `boot`: start OpenSBI and a kernel instead of running a program on the bare machine.
    boot: bool,
    initrd: Option<String>,
    append: Option<String>,
    firmware: Option<String>,
    file: String,
    ram: usize,
    trace: bool,
    max_steps: Option<u64>,
    steps_timer: Option<u64>,
    dump: bool,
    stats: bool,
    input: Option<String>,
    restore: Option<String>,
    save: Option<String>,
    ram_set: bool,
    disk: Option<String>,
    disk_size: Option<u64>,
    audio: pebble::audio::AudioOpts,
}

fn parse_run(args: &[String], boot: bool) -> Result<RunOpts, String> {
    let mut o = RunOpts {
        boot,
        initrd: None,
        append: None,
        firmware: None,
        file: String::new(),
        ram: if boot { 128 << 20 } else { 16 << 20 },
        trace: false,
        max_steps: None,
        steps_timer: None,
        dump: false,
        stats: false,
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
            "--initrd" if boot => o.initrd = Some(it.next().ok_or("--initrd needs a file")?.clone()),
            "--append" if boot => o.append = Some(it.next().ok_or("--append needs the kernel arguments")?.clone()),
            "--firmware" if boot => o.firmware = Some(it.next().ok_or("--firmware needs a file")?.clone()),
            "--restore" => o.restore = Some(it.next().ok_or("--restore needs a file")?.clone()),
            "--save" => o.save = Some(it.next().ok_or("--save needs a file")?.clone()),
            "--trace" | "-t" => o.trace = true,
            "--max-steps" => {
                let v = it.next().ok_or("--max-steps needs a number")?;
                o.max_steps = Some(v.parse().map_err(|_| format!("invalid step count '{v}'"))?);
            }
            "--steps-timer" => {
                let v = it.next().ok_or("--steps-timer needs a number")?;
                match v.parse::<u64>() {
                    Ok(n) if n > 0 => o.steps_timer = Some(n),
                    _ => return Err(format!("invalid instruction count '{v}'")),
                }
            }
            "--dump" => o.dump = true,
            "--stats" => o.stats = true,
            "--audio" => o.audio.play = true,
            "--wav" => o.audio.wav = Some(it.next().ok_or("--wav needs a file")?.clone()),
            "--volume" => {
                let v = it.next().ok_or("--volume needs a number from 0 to 100")?;
                let n = v.trim_end_matches('%').parse::<u8>().ok().filter(|&n| n <= 100).ok_or(format!("--volume: '{v}' is not a number from 0 to 100"))?;
                o.audio.volume.store(n, std::sync::atomic::Ordering::Relaxed);
            }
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
        return Err(if boot { "boot needs a kernel file" } else { "run needs a program file" }.to_string());
    }
    if o.disk_size.is_some() && o.disk.is_none() {
        return Err("--disk-size needs --disk FILE".to_string());
    }
    Ok(o)
}

/// `pebble dtb FILE`: write the device tree the machine gives its firmware.
fn cmd_dtb(args: &[String]) -> Result<i32, String> {
    let (mut out, mut ram, mut append) = (None, 128u64 << 20, String::new());
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--ram" => ram = parse_size(it.next().ok_or("--ram needs a size")?)? as u64,
            "--append" => append = it.next().ok_or("--append needs the kernel arguments")?.clone(),
            s if s.starts_with('-') => return Err(format!("unknown option '{s}'")),
            _ => out = Some(a.clone()),
        }
    }
    let out = out.ok_or("dtb needs an output file")?;
    let blob = pebble::fdt::machine_dtb(&pebble::fdt::DtbConfig { ram, bootargs: append, initrd: None });
    std::fs::write(&out, &blob).map_err(|e| format!("{out}: {e}"))?;
    eprintln!("{} bytes written to {out}", blob.len());
    Ok(0)
}

fn print_regs(cpu: &Cpu) {
    for row in 0..8 {
        let line: Vec<String> =
            (0..4).map(|c| format!("{:>4} {:016x}", reg_name(row * 4 + c), cpu.regs[row * 4 + c])).collect();
        eprintln!("{}", line.join("  "));
    }
    eprintln!("  pc {:016x}  prv {}  steps {}", cpu.pc, ["U", "S", "?", "M"][cpu.prv as usize & 3], cpu.steps);
}

fn cmd_run(args: &[String], boot: bool) -> Result<i32, String> {
    let mut o = parse_run(args, boot)?;
    let program = std::fs::read(&o.file).map_err(|e| format!("{}: {e}", o.file))?;
    let snapshot = match &o.restore {
        Some(path) => {
            let bytes = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
            if !o.ram_set {
                o.ram = pebble::cpu::snapshot_ram_size(&bytes).map_err(|e| format!("{path}: {e}"))?;
            }
            Some(bytes)
        }
        None => None,
    };
    let keyboard: Box<dyn std::io::Read + Send> = match &o.input {
        Some(path) => Box::new(std::fs::File::open(path).map_err(|e| format!("{path}: {e}"))?),
        // an interactive terminal gets cbreak mode: keys arrive as they are pressed
        None if pebble::term::stdin_is_tty() => Box::new(pebble::term::TtyKeyboard::new()),
        None => Box::new(io::stdin()),
    };
    let mut cpu = Cpu::new(o.ram, keyboard, Box::new(io::stdout()));
    if o.boot {
        let fw_path = match &o.firmware {
            Some(p) => std::path::PathBuf::from(p),
            None => pebble::boot::find_firmware().ok_or(pebble::boot::NO_FIRMWARE)?,
        };
        let firmware = std::fs::read(&fw_path).map_err(|e| format!("{}: {e}", fw_path.display()))?;
        let initrd = match &o.initrd {
            Some(p) => Some(std::fs::read(p).map_err(|e| format!("{p}: {e}"))?),
            None => None,
        };
        let append = o.append.clone().unwrap_or_else(|| "console=ttyS0 earlycon".to_string());
        let image = pebble::boot::BootImage { firmware: &firmware, kernel: &program, initrd: initrd.as_deref(), bootargs: &append };
        pebble::boot::load(&mut cpu, &image).map_err(|e| format!("{}: {e}", o.file))?;
    } else if pebble::elf::is_elf(&program) {
        cpu.load_elf(&program).map_err(|e| format!("{}: {e}", o.file))?;
    } else {
        cpu.load_image(&program)?;
    }
    if let Some(n) = o.steps_timer {
        cpu.set_timebase(pebble::bus::Timebase::Steps(n));
    }
    if let Some(path) = &o.disk {
        cpu.attach_disk(Box::new(FileDisk::open_or_create(path, o.disk_size)?));
    }
    for sink in o.audio.sinks()? {
        cpu.attach_audio(sink);
    }
    if let Some(snap) = &snapshot {
        cpu.load_state(snap)?;
    }

    let limit = o.max_steps.unwrap_or(u64::MAX);
    let (started, steps_at_start) = (std::time::Instant::now(), cpu.steps);
    let code = loop {
        if cpu.steps >= limit {
            cpu.flush();
            eprintln!("step limit reached after {} steps", cpu.steps);
            break 2;
        }
        match cpu.step() {
            Ok(Step::Halted(code)) => break code,
            Ok(Step::Executed { pc, inst }) => {
                if o.trace {
                    eprintln!("{pc:08x}: {}  {}", hex_inst(inst), disassemble(inst, pc));
                }
            }
            Ok(Step::Trapped { pc, cause, tval }) => {
                if o.trace {
                    let kind = if cause & CAUSE_INTERRUPT != 0 { "interrupt" } else { "exception" };
                    eprintln!("{pc:08x}: *** {kind}: {} (tval {tval:#x}) -> {:08x}", cause_name(cause), cpu.pc);
                }
            }
            Err(Fault::StepLimit) => break 2,
            Err(f) => {
                cpu.flush();
                eprintln!("fault at pc {:#x}: {f}", cpu.pc);
                print_regs(&cpu);
                break 1;
            }
        }
    };
    cpu.flush();
    if o.stats {
        let (secs, steps) = (started.elapsed().as_secs_f64(), cpu.steps - steps_at_start);
        eprintln!("{steps} instructions in {secs:.2} s: {:.1} MIPS", steps as f64 / secs.max(1e-9) / 1e6);
    }
    // let the notes still queued play out (a WAV file gets its header, a player is waited for)
    for problem in cpu.audio_finish() {
        eprintln!("{problem}");
    }
    if let Some(path) = &o.save {
        std::fs::write(path, cpu.save_state()).map_err(|e| format!("{path}: {e}"))?;
        eprintln!("snapshot written to {path}");
    }
    if o.dump {
        print_regs(&cpu);
    }
    Ok(code)
}
