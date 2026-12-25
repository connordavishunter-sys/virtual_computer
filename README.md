# Pebble: a 64-bit RISC-V virtual computer

Pebble emulates a RISC-V computer: **RV64IMAC** with Zicsr and Zifencei, machine, supervisor and user
modes, **Sv39** paging, and the standard CLINT and PLIC. Around that sit Pebble's own small devices
(console, keyboard, disk, framebuffer, sound, timer), which kept their registers from the first
version of the project and moved to a window in the address space.

It is meant to be small enough to read and exact enough to run real software: the CPU is checked
against QEMU instruction by instruction (see "Testing").

```
cargo build --release
./target/release/pebble                                   # the terminal interface: menus, mouse, debugger
./target/release/pebble tui prog.elf --run                # the same, with a program loaded and running
./target/release/pebble run examples/riscv/hello.elf      # (build it first, see "Writing programs")
./target/release/pebble run prog.elf --trace              # every instruction and trap, to stderr
echo hello | ./target/release/pebble run echo.elf         # the keyboard reads stdin
./target/release/pebble run prog.elf --disk demo.img --disk-size 64K
./target/release/pebble run prog.elf --audio              # live sound (--volume 50, or --wav out.wav)
./target/release/pebble run prog.elf --max-steps 1000000 --save a.vcs ; ./target/release/pebble run prog.elf --restore a.vcs
./target/release/pebble disasm prog.bin                   # base 0x80000000
./target/release/pebble fs ls demo.img                    # the host side of the file system
cargo test
```

## The machine

| | |
|---|---|
| ISA | RV64I, M (multiply/divide), A (atomics, `lr`/`sc`), C (compressed, no floating-point forms), Zicsr, Zifencei. No F or D. |
| Privilege | M, S and U. Traps, `mret`/`sret`, `medeleg`/`mideleg`, `wfi` with `TW`, `TVM`, `TSR`, `MPRV`, `SUM`, `MXR`. |
| Paging | Sv39 with a software TLB (flushed on `satp` writes and `sfence.vma`). The hardware sets the accessed and dirty bits. Bare mode otherwise. |
| Memory | Little-endian. RAM from `0x8000_0000`, size set by `--ram` (default 16M). Misaligned loads and stores work; misaligned atomics trap. |
| Reset | M-mode, `pc = 0x8000_0000`, `sp` = top of RAM, `a0 = a1 = 0`, `mtimecmp` = never. |
| CSRs | The usual M/S set, `cycle`/`time`/`instret` with `counteren` gating, `pmpcfg`/`pmpaddr` (stored, **not enforced**), `misa` reports RV64 A C I M S U. |
| Timer | `mtime` at 10 MHz from the host clock, or one tick per N instructions with `--steps-timer N` (deterministic; `wfi` then jumps the clock to the deadline). |

A trap to a handler at address 0 (an unset `mtvec`/`stvec`) stops the run and reports the cause, so a
program that never installed a handler fails loudly instead of running off into zeroes.

### Memory map

| Range | What |
|---|---|
| `0x0200_0000` | CLINT: `msip` +0, `mtimecmp` +0x4000, `mtime` +0xBFF8 |
| `0x0C00_0000` | PLIC: source 1 = PIT, source 2 = keyboard, source 3 = sound stream. Contexts 0 (M) and 1 (S). Priority at 0, pending at 0x1000, enable at 0x2000 + 0x80 per context, threshold/claim at 0x200000 + 0x1000 per context |
| `0x1100_0000` | the Pebble device window (`DEV_BASE`, 0x200 bytes) |
| `0x8000_0000` | RAM |

The same layout as QEMU's `virt` machine for the CLINT, PLIC and RAM, so software written for it finds
them where it expects.

### The device window

Each register is an 8-byte slot at `DEV_BASE + offset`, accessed at its start with width 1, 2, 4 or 8.
An access inside the window that is not at a slot's start is an access fault; unassigned slots read as
zero. The offsets are the ones the first version of the project had at the bottom of memory. The
authoritative description, including the command-block layouts, is in [src/platform.rs](src/platform.rs).

| Offset | Register | |
|---|---|---|
| 0x90 | `CON_OUT` | write: print the low byte |
| 0x98 / 0xA0 / 0xA8 | `CON_DEC` / `CON_UDEC` / `CON_HEX` | write: print as signed decimal, unsigned decimal, `0x` hex |
| 0xB0 | `KBD_STATUS` | read: bit 0 a key is waiting, bit 1 input closed and drained |
| 0xB8 | `KBD_DATA` | read: take the next key |
| 0xC0 | `SYS_EXIT` | write: stop the machine; the value is the exit code |
| 0xC8 | `DISK_CMD` | write: physical address of a command block, which runs at once; read: last status |
| 0xD0 | `KBD_CTRL` | bit 0: raise PLIC source 2 while a key is waiting or input has closed |
| 0xD8 / 0xE0 / 0xE8 / 0xF0 | `FB_BASE` / `FB_WIDTH` / `FB_HEIGHT` / `FB_CTRL` | framebuffer scanned out of RAM: 32-bit `0x00RRGGBB`, up to 512x512 |
| 0xF8 | `AUDIO_CMD` | write: address of a sound command block; read: last status |
| 0x100 | `PIT_PERIOD` | period in milliseconds (0 = off); raises PLIC source 1 |
| 0x108 | `PIT_STATUS` | read: bit 0 a period passed; write: clear |
| 0x110 | `TIME_MS` | read: milliseconds since start |
| 0x118 | `RAM_SIZE` | read: bytes of RAM |
| 0x120 | `PCM_CMD` | write: address of a sound-stream command block; read: last status |
| 0x128 / 0x130 | `PCM_CTRL` / `PCM_WATER` | bit 0 of `PCM_CTRL` raises PLIC source 3 while the stream holds `PCM_WATER` samples or fewer |

The disk (512-byte sectors, backed by `--disk FILE`) and the sound device (four channels of notes mixed
to 44.1 kHz mono) are driven by command blocks in RAM; DMA addresses are physical. Their layouts are in
`src/platform.rs`. The sound device is played live with `--audio` and recorded with `--wav FILE`.

**Sound** has two parts that play together (mixed, and clipped if they add up too loud). The *note channels*
(`AUDIO_CMD`) take four rings of notes (a tone and a duration) for music and effects. The *stream* (`PCM_CMD`) takes
raw samples (16-bit signed, mono, 44.1 kHz) for sound the guest computes as it goes: a synthesizer, a mixer, a player.
The guest writes into a queue of 16384 samples (370 ms), the device plays it in order at real speed, and
`PCM_WATER` with `PCM_CTRL` raises an interrupt when the queue runs low, so the guest can sleep in `wfi` and wake
in time to refill it. How much it keeps queued is its latency. [examples/riscv/synth.c](examples/riscv/synth.c)
is a complete, interrupt-driven example (build it as the comment at the top says, run it with `--audio`).

**Live playback** (`--audio`, or Settings > Play sound) goes straight to ALSA, which PipeWire and PulseAudio both
answer to, from a thread of its own, so the emulation never waits for the sound card. The emulator hands the card
sound only 40 ms ahead of real time, with a 60 ms card buffer; a note or sample is heard about 40 to 100 ms after the
guest sends it. `libasound` is loaded when sound is first asked for, not linked, so Pebble runs without it; where it
is missing or cannot open the device, Pebble falls back to piping the samples to `paplay`, `pw-cat`, `aplay` or
`ffplay` (which add a buffer of their own, often much longer). `PEBBLE_AUDIO=alsa` or `=player` insists on one,
and `PEBBLE_ALSA_DEVICE=hw:1,0` (or `pulse`, ...) picks the ALSA device instead of `default`. `--volume N` (0 to
100) sets the loudness; the terminal interface changes it while running (Machine > Volume up, Volume down, Mute, or
Settings) and shows `♪ ALSA default 80%` in the status line, with a count if the sound ever stuttered.

The keyboard reads stdin (or `--input FILE`). On a terminal it switches to cbreak mode on first use and
restores it on exit; Ctrl-C arrives as a key, is caught by the reader, and exits with status 130.

## The terminal interface

`pebble` with no arguments, in a terminal, opens a full-screen interface. Everything works with the mouse
or the keyboard.

```
 File  Edit  Machine  View  Help                                              Pebble 0.1.0
┌ Console ──────────────────────────────┐┌ Registers ─────────────────────────┐
│ hello from RISC-V                     ││pc   0x80000010 <main+0x10>         │
│                                       ││mode M  steps 1234                  │
├ Disassembly ──────────────────────────┤│zero 0000000000000000 a6  0000...   │
│  80000008  0000bb37  lui s6, 0xb      │├ Memory @ 0x80000000 ───────────────┤
│▶ 8000000c  08a28823  sb a0, 144(t0)   ││80000000  b7 02 00 11 13 05 80 06   │
└───────────────────────────────────────┘└────────────────────────────────────┘
 PAUSED  breakpoint at 0x8000000c <main+0xc>                      echo.bin  1234 steps
```

- **Menus** (click, or F10, or Alt-F/E/M/V/H). *File*: open a program, reload it, attach or detach a disk,
  save and load a snapshot, settings, quit. *Edit*: copy or clear the console, go to an address, set and clear
  breakpoints. *Machine*: run, pause, step, reset. *View*: the debugger, the console alone or the display alone,
  and what the lower right pane shows (memory, the display, CSRs). *Help*: the keys.
- **File picker** (for programs, disks and snapshots): folders first, click or type to select, double-click or
  Enter to open, Tab completes a name, Backspace on an empty name goes up, a new name makes a new file where that
  is allowed (a disk image is created at the size in the settings).
- **Settings** (File > Settings): RAM size, whether the timer follows the host clock or counts instructions, the
  disk image (with a Browse button), the size of a new disk, sound (play through the host, its volume, and/or write
  a WAV file), whether a program starts running when loaded, and the snapshot file. They are checked before they are kept and are
  saved in `~/.config/pebble/config` (or `$PEBBLE_CONFIG`). Changing a disk or the volume takes effect at once; the
  other settings restart the machine.
- **The panes**: the *console* is the guest's keyboard and screen (the wheel scrolls back, the terminal's paste
  types into the guest); *registers* (changed ones are highlighted); *disassembly*, which follows the program counter
  until you scroll (click an address to set a breakpoint, `.` follows again); and *memory*, *display* or *CSRs*.
  Click a pane or press F2 to move the keyboard to it. With the console focused every key goes to the program, so
  only function keys, Alt-keys and Ctrl-Q are the interface's: F3 open, F4 attach disk, F5 run, F6 pause, F7 step,
  F8 step 10, F9 reset, F1 keys. With the disassembly or memory focused: `s` `S` `c` `p` `b` `g` `.` `f` and the arrows.
- The machine runs on its own thread, so a program that spins or sleeps in `wfi` never freezes the interface.
  The code is in `src/tui/` (`app` state and input, `ui` drawing, `machine` the worker, `picker`, `settings`).

## Command line

```
pebble                          the terminal interface (when stdin and stdout are terminals)
pebble tui [PROG] [options]     the same with a program loaded; --ram, --disk, --disk-size, --steps-timer,
                                --audio, --volume, --wav, --restore, and --run to start it at once
pebble run PROG [options]       PROG is an ELF executable or a flat binary loaded at 0x80000000
pebble disasm PROG [--base A]   disassemble a flat binary
pebble fs ...                   the file system on a disk image (below)
```

`run` options: `--ram SIZE` (16M), `--trace`, `--input FILE`, `--disk FILE` with `--disk-size SIZE` to make
it, `--audio`, `--volume N`, `--wav FILE`, `--max-steps N`, `--steps-timer N`, `--dump` (registers at the end), `--save FILE`,
`--restore FILE`. Guest output goes to stdout, traces to stderr. The exit status is the guest's
`SYS_EXIT` value.

**Snapshots** hold the registers, CSRs, privilege mode, devices' registers and all of RAM, stored
compactly (runs of zeros cost almost nothing). Pending keyboard input, what the console already
printed, the contents of an attached disk and the sound device's queues and registers are not included. The format
starts with `VCSNAP\0` and a version (now 3); snapshots from the old machine are not read.

## Writing programs

There is no assembler of our own yet; use LLVM. With clang and lld installed:

```
cd examples/riscv
clang --target=riscv64 -march=rv64imac -mabi=lp64 -nostdlib -static -fuse-ld=lld -Wl,-T,link.ld hello.S -o hello.elf
../../target/release/pebble run hello.elf          # hello from RISC-V
```

`link.ld` places the program at `0x8000_0000`. A C program needs a few lines of startup code to set up
a stack (the machine starts with `sp` at the top of RAM) and a trap vector; `tests/riscv/rt.S`,
`rt.c` and `rt.h` are a complete example with console helpers, trap handlers and S/U-mode entry.

## File system
A small file system (VCFS version 2) on the disk, so programs and data have names and directories instead
of sector numbers. The host reads and writes it with `pebble fs` (`src/fs.rs`). A guest-side implementation in assembly
exists for the old machine (`legacy/examples/lib/fs.asm`, with the monitor and the Forth that used it);
it is waiting to be ported, see "What is not here yet". The design and the reasons for it are in `docs/vcfs2.md`; this is the summary.

**Format** (little-endian, 512-byte sectors):

| Sectors | Holds |
|---|---|
| 0 | superblock: magic `"VCFS"` + version 2, total sectors, FAT sectors F, root directory sector |
| 1 to F | the FAT: one 32-bit entry per sector. 0 free, `0xFFFFFFFF` end of chain, `0xFFFFFFFE` reserved, else the next sector |
| F + 1 | the root directory; every other sector is file data or a directory sector |

- A directory is a chain of sectors of 64-byte entries (8 to a sector): a 31-character name, first sector,
  flags (directory, executable, read-only), a 64-bit size, modified and created times. Slot 0 of every
  directory is `..`. A name is `A-Z a-z 0-9 . _ -`, starting with a letter or `_`; paths use `/`, `.` and `..`.
- Files and directories grow by chains, so a disk can have up to 2^32 sectors and nothing needs to be contiguous.
- Every change is **one sector write that commits it**, after the data is in place: a power cut can leak
  sectors, leave a chain longer than its size, or leave a stale `..`, but never a damaged file. `fsck` finds
  all of those, and the host's `check --fix` repairs them. A replacement needs room for both copies.
- A version 1 disk is recognised and left alone; `pebble fs upgrade OLD NEW` copies it into a new image.
- Disks are not in snapshots, and neither are files.

**From the host.**
```
pebble fs mkfs demo.img --size 64K          # format (--size makes the image)
pebble fs put demo.img prog.bin -x                        # stored as `prog.bin`; -x marks it executable
pebble fs mkdir demo.img /docs
pebble fs put demo.img notes.txt /docs                    # into a directory; anything else is stored as it is
pebble fs ls -l -R demo.img                               # flags (d x r), size, modified, name
pebble fs get demo.img /docs/notes.txt back.txt           # (OUT of - is stdout)
pebble fs mv demo.img /docs/notes.txt /notes.txt          # also: rm, rmdir, append, chmod +x|-x|+w|-w, touch, df
pebble fs check demo.img [--fix]                          # exit 1 if anything is wrong
```

## Testing

`cargo test` runs everything, and needs nothing but Rust (the one dependency is `ratatui`, for the terminal interface; the emulator itself uses only the standard library). Tests that compare with **QEMU**
(`qemu-system-riscv64`, if installed; they skip otherwise):

- `tests/rv_diff.rs`: random programs (ALU, M, atomics, loads and stores including misaligned ones,
  branches, CSR ops) run on both machines; every register and the scratch memory must agree.
  Compressed instructions are mixed in. `PEBBLE_DIFF_N=600` runs more, `PEBBLE_DIFF_SEED=n` replays one.
- `tests/rv_system.rs`: bare-metal C programs in `tests/riscv/` (CSRs, traps and delegation,
  interrupts, Sv39 with every combination of PTE flags, superpages, `A`/`D` updates, `MPRV`) print a
  transcript. It must match the checked-in `expected/*.out` and QEMU's output. The binaries are
  committed; `tests/riscv/build.sh` rebuilds them (needs clang and lld), and
  `PEBBLE_BLESS=1 cargo test --test rv_system` rewrites the expected files. Two of the programs are
  about the C extension: `c.c` (mixed 2- and 4-byte code, links, an instruction that straddles a page
  or the end of RAM) and `cexh.c`, which runs **every one of the 49152 compressed encodings** alone in
  a known register state and prints what happened; only its digest is checked in.
- Deliberate differences from QEMU (the transcripts skip those lines): Pebble implements fewer optional
  bits (`medeleg`, `mideleg`, `mie`, `mip` and `*counteren` masks, `marchid`), has no hypervisor, and
  its `mtimecmp` resets to "never". (Four `cexh` encodings jump into QEMU's PCI window, where a fetch
  reads all ones: an illegal instruction there, an access fault here.)

`tests/tui.rs` drives the terminal interface the way a terminal does (keys, clicks, the wheel, paste) and
draws it into a test buffer: the menus, the file picker, the settings, breakpoints, snapshots, disks, every pane
at ten terminal sizes, random keys and clicks, and (where util-linux's `script` exists) the real program on a
pseudo-terminal, checking that it takes the screen and the mouse and gives them back.

The rest: `tests/rv_basic.rs` (instruction edge cases, the disassembler, the CLI), `tests/devices.rs`
(console, keyboard, disk, sound, timer, PIT/PLIC interrupts, snapshots, ELF loading), `tests/audio.rs`
(the synthesizer, the mixer and the sound stream), `tests/alsa.rs` (the live output, on ALSA's silent `null` device, skipped without
`libasound`), `tests/vcfs2.rs` and `tests/vcfs2_cli.rs` (the file system).

## What is not here yet

The project used to be a different machine with its own instruction set. That machine, its assembler,
debugger and TUI (the new terminal interface above replaces its debugger), a monitor, a compiling Forth and a guest file-system library, all written in its
assembly, are kept in [legacy/](legacy/) (with their old README and tests) and are **not built**. The
devices kept their registers so that these can be ported. Next steps, roughly in order:

1. A small **SBI** (or OpenSBI) and a device tree, which is what a kernel expects from firmware.
2. A **16550 UART** (or a Linux driver for the console register), and drivers for the disk and timer.
3. A RISC-V assembler and the monitor and Forth ported to it; the guest file-system library.
4. Booting Linux (nommu first, then with Sv39).
