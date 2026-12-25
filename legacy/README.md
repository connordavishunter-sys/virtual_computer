> Pebble was called `vcomp` when this was written. This is the README of the original machine (its own instruction set), kept for reference; nothing in this directory is built.

# vcomp: a simple 64-bit virtual computer

```
cargo build --release
./target/release/vcomp run examples/hello.asm
./target/release/vcomp run examples/sysinfo.asm --ram 16M
./target/release/vcomp run examples/fib.asm --trace          # trace to stderr
echo hello | ./target/release/vcomp run examples/echo.asm    # keyboard from stdin
./target/release/vcomp run examples/echo_irq.asm             # interactive; q quits, Ctrl-C aborts
./target/release/vcomp run examples/fib.asm --break next     # run to a label, then debug
./target/release/vcomp run examples/pit_demo.asm --debug     # start in the debugger
./target/release/vcomp tui examples/echo_irq.asm             # full-screen UI (see "TUI" below)
./target/release/vcomp tui examples/fb_demo.asm --run        # framebuffer demo, drawn with half blocks
./target/release/vcomp run examples/fib.asm --max-steps 60 --save fib.vcs   # snapshot ...
./target/release/vcomp run examples/fib.asm --restore fib.vcs               # ... and carry on
./target/release/vcomp run examples/disk_demo.asm --disk demo.img --disk-size 64K   # a disk; run it again
./target/release/vcomp run examples/macro_demo.asm    # FizzBuzz with macros (see "Macros")
./target/release/vcomp run examples/monitor.asm --disk demo.img --disk-size 64K   # a command line (see "Monitor")
./target/release/vcomp fs ls demo.img                                             # its files (see "File system")
./target/release/vcomp run examples/forth.asm                                    # a compiling Forth (see "Forth")
./target/release/vcomp run examples/audio_demo.asm --audio                        # four channels of sound (see "Sound")
./target/release/vcomp run examples/audio_demo.asm --wav demo.wav                 # ... or record it
./target/release/vcomp asm examples/hello.asm -o hello.bin --symbols
./target/release/vcomp disasm hello.bin   # base 0x100
cargo test
```

## Machine
- 16 registers of 64 bits: `r0` is always 0; `sp` = `r14` (starts at top of RAM), `lr` = `r15`.
- `pc` and `flags` (Z N C V, plus the interrupt-enable bit). `C` on `sub`/`cmp` means *borrow*.
- Flat little-endian RAM, size set by the emulator's `--ram` (default 1 MiB, minimum 512 bytes, never by software).
  The program image loads at address `0x100` (256) and execution starts there; the first 256
  bytes are reserved and left zeroed. Assembly addresses are absolute, so labels and `.org` include
  the 0x100 offset (`.org` below 0x100 is an error). Unaligned access is allowed;
  out-of-range access, bad opcodes and divide by zero raise faults (see below).

## Encoding (1 to 10 bytes)
```
byte 0   [ op:6 | sz:2 ]    sz = immediate width 8/16/32/64 bits (assembler picks the smallest)
byte 1   [ rd:4 | rs:4 ]    when the op has registers
bytes 2+ signed immediate
```
Branches are PC-relative (from the end of the instruction); the assembler relaxes branch and
immediate widths until the layout is stable.

## Instructions
| Group | Instructions |
|---|---|
| none | `nop halt ret iret ei di wfi` |
| one register | `push pop not ramsize time timems pit jr callr` |
| reg, reg | `mov add sub mul divu divs remu rems and or xor shl shr sar cmp` |
| reg, imm | `li addi andi ori xori shli shri sari cmpi` |
| memory | `ld8/16/32/64 rd, [rb + imm]`, `st8/16/32/64 [rb + imm], rv` |
| branch | `jmp beq bne blt bge bltu bgeu call label` |
| immediate | `trap n` (n = 0..7) |

ALU ops set flags; `mov li ld st` do not. Shift counts are taken mod 64.
`ramsize rd` = RAM bytes, `time rd` = Unix seconds, `timems rd` = Unix milliseconds.

## PIT, interrupts, faults and traps
One mechanism handles all of them. The **vector table** lives at address 0 (the reserved area):
one 64-bit handler address per vector, at address `8 * vector`. A zero entry means no handler.
Install one with `st64 [r0 + VEC_PIT], r1`.

| Vector | Cause | `FAULT_ARG` |
|---|---|---|
| 0 `VEC_PIT` | PIT tick | 0 |
| 1 `VEC_ILLEGAL` | illegal instruction | the opcode byte |
| 2 `VEC_MEMORY` | out-of-range access or fetch | the address |
| 3 `VEC_DIVIDE` | division or remainder by zero | 0 |
| 4 `VEC_KBD` | keyboard (see Devices) | 0 |
| 8..15 `VEC_TRAP0 + n` | `trap n` | n |

- **Entering a handler:** the CPU pushes `pc`, then `flags`, so `[sp]` = flags and `[sp+8]` = pc,
  clears the interrupt-enable bit and jumps to the handler. It also stores the argument at
  `FAULT_ARG` (0x80) and the vector number at `FAULT_VEC` (0x88). `iret` pops flags and pc,
  which re-enables interrupts if they were on.
- **Faults** save the address of the faulting instruction, and it has not modified anything,
  so `iret` retries it. A handler that fixes the cause (e.g. repairs a register) just returns;
  one that wants to carry on elsewhere overwrites `[sp+8]`.
- **`trap n`** is a software interrupt: it saves the *next* instruction, so `iret` returns after it.
  Use it for custom system calls.
- **No handler installed:** the machine stops with an error, as before. Failing to push the
  saved state (stack out of range) is a fatal double fault. Faults are delivered even when
  interrupts are disabled; a handler that faults again re-enters itself.
- **PIT:** `pit rs` sets the period in milliseconds (0 = off, the reset state). It raises vector 0
  when interrupts are enabled (`ei`; they are off at reset). Ticks missed while interrupts are
  off coalesce into one pending interrupt. The host clock is polled every 1024 steps, and `wfi`
  sleeps until the next tick or keyboard interrupt (a fault if interrupts are disabled, or if
  neither the PIT nor the keyboard interrupt is enabled, since nothing could wake it). `wfi` may
  also return when nothing happened: a host program embedding the CPU can set the flag from
  `Cpu::wake_handle()` to get a sleeping `wfi` back (this is how the TUI stays responsive), so
  guests should re-check their condition in a loop, as the examples do.
- The assembler predefines `VEC_PIT VEC_ILLEGAL VEC_MEMORY VEC_DIVIDE VEC_TRAP0`
  (table entry addresses; trap n is `VEC_TRAP0 + 8*n`), `FAULT_ARG`, `FAULT_VEC` and the device
  registers above.

See `examples/pit_demo.asm` and `examples/faults.asm`.

## Devices (memory-mapped I/O)
There is no syscall instruction: all I/O is done by loading and storing device registers.
They live in the reserved area at `0x90..0x100`, so they are reachable with a short offset from
`r0` (`st8 [r0 + CON_OUT], r2`) and never overlap RAM, whatever `--ram` is. Memory map of the
reserved area: `0x00-0x7F` vector table, `0x80-0x8F` fault info, `0x90-0xFF` devices.

| Register | Address | Access | Effect |
|---|---|---|---|
| `CON_OUT` | 0x90 | write | print the low byte as a character |
| `CON_DEC` | 0x98 | write | print the value as a signed decimal (sign-extended from the store width) |
| `CON_UDEC` | 0xA0 | write | print the value as an unsigned decimal |
| `CON_HEX` | 0xA8 | write | print the value as `0x...` hex |
| `KBD_STATUS` | 0xB0 | read | bit 0 `KBD_READY`: a key is waiting; bit 1 `KBD_EOF`: input closed and drained |
| `KBD_DATA` | 0xB8 | read | take the next key (0 if none is waiting, so check `KBD_STATUS` first) |
| `SYS_EXIT` | 0xC0 | write | stop the machine; the value is the exit code |
| `DISK_CMD` | 0xC8 | read/write | write: RAM address of a disk command block, which runs at once; read: status of the last command (see Disk) |
| `KBD_CTRL` | 0xD0 | read/write | bit 0 `KBD_IRQ_EN`: raise `VEC_KBD` while a key is waiting or input has closed |
| `FB_BASE` | 0xD8 | read/write | RAM address of the framebuffer's pixels |
| `FB_WIDTH` | 0xE0 | read/write | framebuffer width in pixels, 1..=512 |
| `FB_HEIGHT` | 0xE8 | read/write | framebuffer height in pixels, 1..=512 |
| `FB_CTRL` | 0xF0 | read/write | bit 0 `FB_ENABLE`: show the framebuffer |
| `AUDIO_CMD` | 0xF8 | read/write | write: RAM address of a sound command block, which runs at once; read: status of the last command (see Sound) |

- Each register is an 8-byte slot. Access it at the **start** of the slot with any width
  (`ld8`/`st8` ... `ld64`/`st64`). Any other access inside the window (misaligned, or straddling
  the edge) is a memory fault (vector 2). Reading a write-only register gives 0; writing a
  read-only slot is ignored.
- Keys come from stdin (or `--input FILE`) and queue up in order. You can poll `KBD_STATUS` in a
  loop (`examples/echo.asm`) or use the interrupt (`examples/echo_irq.asm`).
- **Keyboard interrupt.** Set `KBD_IRQ_EN` in `KBD_CTRL` (and `ei`) to get `VEC_KBD` whenever a
  key is waiting or the input has closed. It is *level-triggered*: it stays asserted until the
  handler takes the key by reading `KBD_DATA`, and after the input closes it stays asserted
  forever, so the handler should clear `KBD_CTRL` when `KBD_STATUS` shows no key. `wfi` wakes on a
  key, so an idle program sleeps instead of spinning. With no handler installed it is fatal,
  like the PIT.
- **Framebuffer.** A display that scans out of RAM. Set `FB_BASE`, `FB_WIDTH` and `FB_HEIGHT`,
  then `FB_ENABLE` in `FB_CTRL`. Pixels are 32-bit little-endian `0x00RRGGBB` (so `st32` writes one),
  row by row from the top left, with no padding: pixel (x, y) is at `FB_BASE + 4 * (y * width + x)`.
  There is no flip or vsync; the display just shows whatever is in RAM when it looks. If the
  registers describe a region that is not inside RAM, or the size is 0 or over 512, nothing is shown
  (and nothing faults). Only the TUI draws it (`vcomp tui`); under `run` the registers work but
  there is no screen. See `examples/fb_demo.asm`.
- **Disk.** Persistent storage in 512-byte sectors, backed by a host file (`--disk FILE`, see
  below). Only one register, because the rest of the window is taken: `DISK_CMD`.
- **Terminal mode.** When stdin is a terminal, the first keyboard access puts it in *cbreak*
  mode (via `stty`): keys arrive as they are pressed, with no Enter and no terminal echo (echo
  from the guest if you want it). The terminal is restored when the machine exits. Signals are
  off in this mode, so **Ctrl-C** arrives as a key; the keyboard reader catches it, restores
  the terminal and exits with status 130, so runaway programs can still be stopped. Programs that
  never touch the keyboard leave the terminal alone, and a pipe or `--input` file is read as is.
- Under `--debug` or `--break` stdin belongs to the debugger, so the guest keyboard is empty
  unless you pass `--input FILE`.

## Disk
Start `vcomp` with `--disk FILE` to attach an image; the guest sees `size / 512` sectors (a
trailing partial sector is ignored) and every write goes straight to the file, so the data
outlives the run. A missing file is created, zero-filled, when `--disk-size SIZE` is also given
(`64K`, `10M`, ...; rounded up to whole sectors); an existing file is never resized, and a
`--disk-size` that disagrees with it is an error. `vcomp tui` takes the same two
options, and its `r` (reset) keeps what the disk holds.

Commands are a **block of six 64-bit words in RAM**. Fill it in, then store its address to
`DISK_CMD` with `st64`. The command finishes before the store does (there is no busy state and
no interrupt), and the result is written back into the block:

| Offset | Name | |
|---|---|---|
| +0 | `DISK_D_OP` | in: `DISK_INFO` (0), `DISK_READ` (1) or `DISK_WRITE` (2) |
| +8 | `DISK_D_SECTOR` | in: first sector |
| +16 | `DISK_D_ADDR` | in: RAM address of the buffer, `count * 512` bytes |
| +24 | `DISK_D_COUNT` | in: number of sectors. 0 does nothing (sector and address are ignored) |
| +32 | `DISK_D_STATUS` | out: `DISK_OK` (0) or an error below |
| +40 | `DISK_D_CAPACITY` | out: disk size in sectors, 0 with no disk (set by every command) |

| Status | Name | Meaning |
|---|---|---|
| 0 | `DISK_OK` | done |
| 1 | `DISK_E_NODISK` | no disk attached |
| 2 | `DISK_E_RANGE` | the sectors are not all on the disk |
| 3 | `DISK_E_RAM` | the buffer is not all inside RAM |
| 4 | `DISK_E_OP` | unknown operation |
| 5 | `DISK_E_IO` | the host failed to read or write the image |

- A failed command changes neither the disk nor RAM. The buffer is plain RAM: it may be the vector
  table or the program itself, so a loader can read code from the disk and `jr` to it.
- A block that is not entirely inside RAM is a memory fault (vector 2), like any bad access.
- Loading `DISK_CMD` returns the last status (0 before the first command). It is part of the
  machine state, so snapshots keep it.
- **The disk itself is not in a snapshot.** It is outside the machine, like a real drive: restoring
  a snapshot leaves the disk as it is now, not as it was when the snapshot was taken (this is
  also why a snapshot stays small whatever the disk size). Attach the same image when restoring.
- `examples/lib/disk.asm` has `disk_read`, `disk_write` and `disk_capacity` routines that build the
  block for you; `examples/disk_demo.asm` is a boot counter kept on the disk.
- Embedding: `Cpu::attach_disk(Box<dyn vcomp::disk::Storage>)`; `FileDisk` is the file-backed one.

## Sound
Four channels, each a ring of 2048 notes, mixed to mono 16-bit samples at 44.1 kHz. A note is 4 bytes:
a 16-bit **tone** and a 16-bit **duration**.

```
tone:      bits 15-14 instrument        00 triangle   01 square   10 sawtooth   11 noise
           bits 13-12 reserved (keep them 0)
           bits 11-0  frequency in Hz   0 is a rest (silence); for noise it is how fast the noise changes
duration:  samples at 44100 a second (at most 65535, which is 1.49 s; queue a tone twice for longer);
           a note of duration 0 is skipped
```

The guest sends a **buffer of up to 32 KiB in RAM, split into four 8 KiB sections**: section `c` holds
the notes for channel `c` (up to 2048 of them). The device appends them to the channels' rings, then
plays each ring in order, one note after another, with the four channels sounding at once. Each channel
can use any instrument from note to note. A channel's phase carries over from one note to the next, so
a long tone written as several notes is seamless. Each channel is mixed at 3/16 of full scale, so four
at their peaks cannot clip.

Like the disk, it is one register and a command block in RAM: fill in the block, then store its address
to `AUDIO_CMD` (`0xF8`). The command runs at once and the results are written back into the block;
loading `AUDIO_CMD` gives the last status.

| Offset | Field | |
|---|---|---|
| +0 | `AUDIO_D_OP` | in: `AUDIO_INFO` (0, just report), `AUDIO_PLAY` (1), `AUDIO_STOP` (2) |
| +8 | `AUDIO_D_STATUS` | out: `AUDIO_OK` or an error (below) |
| +16 | `AUDIO_D_ADDR` | in (`PLAY`): RAM address of the buffer; section `c` is at `ADDR + 8192 * c` |
| +24 | `AUDIO_D_COUNT` | in (`PLAY`): four words, the number of notes to queue from sections 0 to 3 |
| +56 | `AUDIO_D_FREE` | out: four words, free note slots in each ring |
| +88 | `AUDIO_D_BUSY` | out: bit `c` is set while channel `c` is sounding or has notes queued |

The block is 96 bytes (`AUDIO_BLOCK_SIZE`). Errors: `AUDIO_E_OP` (1, unknown operation), `AUDIO_E_COUNT` (2,
more than 2048 notes in a section), `AUDIO_E_RAM` (3, a section with notes is not all inside RAM; a section
with a count of 0 can be anywhere), `AUDIO_E_FULL` (4, a ring has too little room). **`PLAY` is all or
nothing**: if any ring is too full, nothing is queued, and a failed command changes nothing. `STOP` silences
everything and empties the rings. A block that is not entirely inside RAM is a memory fault.

**Keeping a ring fed.** The notes leave a ring as they play, so a program longer than 2048 notes per channel
checks `AUDIO_D_FREE` (an `AUDIO_INFO` command refreshes it) and queues the next piece when there is room;
`AUDIO_D_BUSY` tells it when everything has finished.

**Time.** The device has no thread: the CPU lets it catch up every 1024 steps, while it sleeps in `wfi`,
and before every sound command. By default time is the host's clock (44100 samples per real second); the
notes the guest queues are consumed at that rate whether or not anything is listening, so a program sees the
same free space with or without `--audio`. If the host stalls (the debugger paused it) the device does not
race to catch up. For tests there is a deterministic clock, `Cpu::set_audio_clock(Clock::Steps(n))`: one
sample for every `n` instructions.

**Output.** Nothing is heard unless you ask for it:
- `--audio` plays through the host's player: the first of `paplay`, `pw-cat`, `aplay` or `ffplay` that is installed.
  It starts about 60 ms ahead of the clock so the player does not run dry.
- `--wav FILE` writes a 16-bit mono 44.1 kHz WAV file. The file starts at the first note (not at power-on) and
  silence fills the gaps after that.
- Both can be given. They work with `vcomp run` and `vcomp tui`. **When the program ends, the notes still queued
  are played out**, so a program can queue a song and exit (with `--wav` that is instant; with `--audio` it
  takes as long as the song). A halted TUI machine keeps playing the same way.
- Sound is not part of a snapshot: restoring one stops it.

**Writing sound programs.** `examples/lib/notes.asm` (include it at the top) names the instruments (`TRI SQR SAW NSE`),
durations at 150 beats a minute (`S E Q DQ H DH`: 100 ms, 200 ms, 400 ms, ...) and pitches (`C3` ... `C6`, `REST`),
and has a `note pitch, instrument, samples` macro that writes one note, and `notes_count rd, first, end` that counts
them. `examples/lib/audio.asm` (include it after the main code) has `audio_play` (`r1` = buffer, `r2`..`r5` = the
four counts), `audio_stop`, `audio_busy` and `audio_wait`. Sections must sit 8 KiB apart, which `.align 8192` does:

```
        .include "lib/notes.asm"
        li      r1, song
        notes_count r2, melody, melody_end
        li      r3, 0                   ; nothing on channels 1 to 3
        li      r4, 0
        li      r5, 0
        call    audio_play              ; r1 = AUDIO_OK
        halt
        .include "lib/audio.asm"
        .data
        .align  8192
song:
melody: note    C4, SQR, Q
        note    E4, SQR, Q
        note    G4, SQR, H
melody_end:
```

`examples/audio_demo.asm` is a four-channel tune (Ode to Joy on the square wave, a triangle bass, a sawtooth
arpeggio and noise drums). From Forth, `examples/forth/music.fs` has `NOTE ( ch hz instrument samples -- )`,
`REST`, `PLAY`, `STOP`, `BUSY` and `WAIT`, and a `DEMO`:
`vcomp fs put demo.img examples/forth/music.fs`, then `include music.fs` and `demo` (run with `--audio`).
The tests are in `tests/audio.rs`.

## File system
A small file system (VCFS version 2) on the disk, so programs and data have names and directories instead
of sector numbers. The host reads and writes it with `vcomp fs` (`src/fs.rs`), a guest program with
`examples/lib/fs.asm`, and the monitor and the Forth use that library. The two implementations are
separate code that follow one format, and `tests/fs.rs` makes them build the same disks byte for byte
(with a fixed clock). The design and the reasons for it are in `docs/vcfs2.md`; this is the summary.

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
- A version 1 disk is recognised and left alone; `vcomp fs upgrade OLD NEW` copies it into a new image.
- Disks are not in snapshots, and neither are files.

**From the host.**
```
vcomp fs mkfs demo.img --size 64K          # format (--size makes the image)
vcomp fs put demo.img examples/user_hello.asm            # a .asm is assembled for 0x8000, named user_hello, made executable
vcomp fs mkdir demo.img /docs
vcomp fs put demo.img notes.txt /docs                    # into a directory; anything else is stored as it is
vcomp fs ls -l -R demo.img                               # flags (d x r), size, modified, name
vcomp fs get demo.img /docs/notes.txt back.txt           # (OUT of - is stdout)
vcomp fs mv demo.img /docs/notes.txt /notes.txt          # also: rm, rmdir, append, chmod +x|-x|+w|-w, touch, df
vcomp fs check demo.img [--fix]                          # exit 1 if anything is wrong
```

**From the monitor** (`vcomp run examples/monitor.asm --disk demo.img`). Paths are as above, relative to
a working directory that starts at `/`.

| Command | |
|---|---|
| `ls [-l] [PATH]` | the entries of a directory (the working directory by default) or one file; `-l` adds flags, size and date |
| `cat PATH` | show a file as text (unprintable bytes are dots) |
| `save PATH ADDR LEN` | store `LEN` bytes of RAM as a file, replacing one of that name (it keeps its created time and flags) |
| `append PATH ADDR LEN` | add `LEN` bytes of RAM to the end of a file |
| `rm PATH`, `rmdir PATH`, `mkdir PATH` | delete a file, delete an empty directory, make a directory |
| `mv FROM TO` | rename or move a file or directory (into `TO` if that is a directory) |
| `chmod PATH +x\|-x\|+w\|-w` | executable or not; writable or read-only |
| `cd [PATH]`, `pwd` | change (to `/` with no path) or show the working directory |
| `df` | free sectors |
| `fsck` | check the whole file system and report what is wrong (it repairs nothing: use the host's `check --fix`) |
| `clock [SECONDS]` | fix the time that files get (0 goes back to the machine's clock); for making identical disks |
| `mkfs` | format the disk. **Erases every file** |
| `run PATH` | load an **executable** file at `0x8000` and call it (`run SECTOR [N]` still works) |

```
> ls -l
d--          - 2026-12-25 19:51 docs/
-x-         46 2026-12-25 19:50 user_hello
> run user_hello
hello from the disk!
> cd docs
> pwd
/docs
```
`run` refuses a file that is not executable (`chmod PATH +x` first) and a directory. A name wins over a
number that looks like it: if a file is called `abc`, `run abc` runs it, and `run 0xabc` is the sector.
Every command mounts again first, so a disk changed from the host while the monitor waits is never
seen through a stale copy, and a working directory that has been deleted or moved away is noticed
(the monitor says so and goes back to `/`). `fsck` puts its bitmap (one bit per sector) at `0x8000`.

**From a program.** Include `lib/macros.asm`, `lib/disk.asm` and `lib/fs.asm`, then `call fs_mount`
before the others. Each routine takes its arguments in `r1`... and returns a status in `r1` (`FSE_OK` is
0; see the `FSE_*` constants at the top of `lib/fs.asm`), keeps `r10`-`r13` when it succeeds, and never
prints, so the caller decides what to say. Paths may be relative: `fs_cwd` holds the working directory's
first sector (0 is the root), and the caller keeps it. `fs_fixed_time`, if not 0, replaces the clock.

| Routine | In | Does |
|---|---|---|
| `fs_mount` | | read and check the superblock |
| `fs_mkfs` | | format, using the whole disk |
| `fs_stat` / `fs_open` | `r1` path | the entry into `FS_ENT` (`0x7800`): name at +0, first sector +32, flags +36, size +40, mtime +48, ctime +56. `fs_open` insists on a file |
| `fs_load` | `r1` address | the file `fs_open` found, into RAM (whole sectors, so up to 511 bytes past the end) |
| `fs_ls_start`, `fs_ls_next` | | list the directory `fs_stat` found: `fs_ls_next` gives the next entry's address in `r2`, or 0 |
| `fs_create` | `r1` path, `r2` address, `r3` size, `r4` flags to add (`FSF_EXEC`) | create or replace a file |
| `fs_append` | `r1` path, `r2` address, `r3` size | add to a file |
| `fs_remove`, `fs_rmdir`, `fs_mkdir` | `r1` path | |
| `fs_rename` | `r1` from, `r2` to | rename or move |
| `fs_chmod` | `r1` path, `r2` flags to set, `r3` to clear | |
| `fs_chdir` | `r1` path | set `fs_cwd` |
| `fs_pwd` | `r1` directory sector (0 = root) | `r2` = its path as a string at `FS_PATH`; fails if the directory is no longer where its `..` chain says |
| `fs_df` | | `r2` = free sectors |
| `fs_fsck` | `r1` report routine, `r2` bitmap address, `r3` end of usable RAM | in `lib/fsck.asm`; see there |

The library keeps its buffers at `0x7000` to `0x7bff`, below where `run` loads programs.

## Monitor
`examples/monitor.asm` is a command line written in vcomp assembly, about 15 KB: look at memory, poke
bytes, move sectors to and from the disk, keep files on it (see "File system"), and run programs. It is the first program that
uses the keyboard, console, PIT, faults and disk together.

```
vcomp run examples/monitor.asm --disk demo.img --disk-size 64K     # or: vcomp tui ... --run
```

Numbers are hex (a `0x` prefix is optional); `#` makes one decimal, so `d #20480` and `d 5000` are
the same address.

| Command | |
|---|---|
| `dump ADDR [LEN]` (`d`) | hex and text, 16 bytes a row, `LEN` defaults to 0x80. Device registers show as `--`: reading them has side effects |
| `poke ADDR BYTE...` (`p`) | store up to 14 bytes at consecutive addresses |
| `read SECTOR ADDR [N]` (`r`) | disk to RAM, `N` sectors (default 1) |
| `write SECTOR ADDR [N]` (`w`) | RAM to disk |
| `run SECTOR [N]` | load `N` sectors at `0x8000` and call it |
| `run PATH` | the same for an executable file; the file commands (`ls`, `cat`, `save`, `mkdir`, `cd`, ...) are under "File system" |
| `go ADDR` (`g`) | call the code at `ADDR` |
| `info` (`i`) | RAM size, disk size, where programs load |
| `help` (`?`), `quit [CODE]` (`q`) | |

- A line is at most 120 characters and 16 words; backspace works. The monitor echoes what you type
  (a terminal in cbreak mode does not), so a piped session reads as a transcript.
- **Faults and mistakes do not stop it.** The monitor installs handlers for illegal instructions,
  memory faults and division by zero. Each prints what happened and where (`*** memory fault at
  pc 0x399, arg 0xffffff00`), throws the stack away and returns to the prompt, and so does a bad
  command or a failed disk operation. That includes faults inside programs started with `go` or `run`.
- **Writing programs for `run`.** The monitor itself lives at `0x100`, so programs it loads start
  with `.org 0x8000`. End with `ret` to come back to the prompt, or `halt` / `SYS_EXIT` to end the machine.
  Registers are not preserved. `vcomp asm --strip` writes the program without the zero padding that
  `.org` leaves in front of it, so the file is exactly what belongs in a sector:
  ```
  vcomp asm examples/user_hello.asm --strip -o hello.bin     # "... to be loaded at 0x8000"
  truncate -s 64K demo.img
  dd if=hello.bin of=demo.img bs=512 seek=1 conv=notrunc     # into sector 1
  vcomp run examples/monitor.asm --disk demo.img
  > run 1
  hello from the disk!
  ```
  A program longer than one sector needs its sector count: `run 1 2`. With the file system you skip
  the sector arithmetic: `vcomp fs put demo.img examples/user_hello.asm`, then `run user_hello`. You can
  also build programs from inside the monitor with `poke`, keep them with `save` and make them runnable with `chmod PATH +x`.
- **How it waits for keys.** `wfi` sleeps until the next interrupt, and the monitor keeps the PIT
  ticking every 10 ms, checking the keyboard on each wake-up. An idle monitor uses almost no CPU, and
  there is no window between "no key yet" and "go to sleep" where a key could be missed (the
  keyboard interrupt has that window, because its handler may run just before the `wfi`).
- It uses registers `r1`-`r9` in helper routines and `r10`-`r13` in command handlers, and the
  `console.asm`, `disk.asm`, `fs.asm` and `macros.asm` libraries from `examples/lib`.

## Forth
`examples/forth.asm` is a compiling Forth written in vcomp assembly (about 17 KB, 150 words). You type
at it like the monitor, and it turns each `: name ... ;` into real vcomp machine code, not a list of
addresses to interpret:

```
vcomp run examples/forth.asm                      # type at it; bye (or end of input) quits
vcomp run examples/forth.asm --disk demo.img      # adds INCLUDE name, for source kept on the disk
```
```
: sq dup * ;                 \ compiles   push lr ; call dup ; call * ; pop lr ; ret
7 sq .                       \ 49
: fact dup 1 > if dup 1- recurse * then ;
20 fact .                    \ 2432902008176640000
: squares 10 1 do i dup * . loop ;
create tbl 5 cells allot                 \ CREATE ... DOES> make new defining words
: const create , does> @ ;   42 const answer   answer .
```

After a line the Forth prints ` ok` (or ` compiled` when a definition is still open), echoing what you
typed so that a piped session reads as a transcript. Numbers take `-`, a base prefix (`$ff`, `#10`,
`%101`) or a character literal (`'A'`), otherwise they are read in `BASE`. Names are not case sensitive.

**Words.** The kernel (assembly) has the stack words (`DUP DROP SWAP OVER ROT -ROT ?DUP PICK DEPTH >R R> R@`),
arithmetic and logic (`+ - * / MOD /MOD NEGATE AND OR XOR INVERT LSHIFT RSHIFT 1+ 1- 2* 2/`), comparisons
(`= <> < > <= >= U< U> 0= 0<`, true is -1), memory (`@ ! C@ C! +! MOVE FILL COUNT HERE ALLOT , C,`),
the compiler (`: ; IMMEDIATE POSTPONE LITERAL ' ['] EXECUTE COMPILE, [ ] RECURSE EXIT CREATE DOES> >BODY STATE
LATEST`), control flow (`IF ELSE THEN BEGIN UNTIL AGAIN WHILE REPEAT DO ?DO LOOP +LOOP LEAVE UNLOOP I J`),
strings and comments (`." S" CHAR [CHAR] ( \`), I/O (`EMIT CR TYPE KEY ACCEPT . U. .R U.R`), and `WORDS EVALUATE
INCLUDE BYE ABORT TIMEMS`. `examples/forth/prelude.fs` is Forth source the kernel embeds with `.incbin` and compiles
when it starts, so it is made of the same machine code as your own words: `NIP TUCK 2DUP 2DROP 2SWAP 2OVER ABS
MIN MAX WITHIN */ 2@ 2! ERASE VARIABLE CONSTANT HEX DECIMAL SPACE SPACES .S ? CASE OF ENDOF ENDCASE DUMP`.

**`INCLUDE path`** reads a file from the disk (see "File system") and interprets it; files can include
files. `vcomp fs put demo.img examples/forth/primes.fs`, then `include primes.fs` and `60 primes`.
`examples/forth/fizzbuzz.fs` and `primes.fs` are small programs to load that way.

**How it works.**
- *Subroutine threading.* `call` leaves its return address in `lr`, so a definition starts with `push lr` and
  ends with `pop lr ; ret`, and each word in it is one `call rel32`. Literals are `li r1, n` plus a two-instruction
  push; a few primitives could be inlined, but none are.
- *Stacks.* The data stack is `r13` (growing down, `r13` points at the top, nothing is cached in registers); the
  return stack is the hardware `sp`. `>R`, `R>` and the two cells a `DO` loop keeps live there. A guard value
  just below the bottom of the data stack is checked after every word typed at the prompt, so
  `1 +` is a `stack underflow` even though the stack looks empty afterwards.
- *Control flow* compiles native `beq`/`bne`/`jmp` with their offsets patched when the structure closes. The items kept
  on the data stack carry a tag, so `BEGIN 1 THEN` is `control structure mismatch` instead of a patch into finished code.
  `DO` keeps the limit and the index biased by `0x8000000000000000`, so `LOOP` ends exactly when the sum overflows, which
  makes loops around the largest and smallest numbers work.
- *Dictionary.* Entries are `link, xt, flags|length, name`. The built-ins are a table in `.data` linked at boot;
  your words are built upward from `0x8000`. Lookup is a linear walk, newest first.
- *Memory map.* kernel and prelude at `0x100` (they must stay below `0x7000`), file system buffers `0x7000`-`0x7bff`,
  dictionary from `0x8000`, then going down from the top of RAM: return stack (16 KB), data stack (16 KB), a 32 KB
  buffer holding the file `INCLUDE` is reading.
- *Mistakes do not stop it.* An unknown word prints `name ?`, a half-made definition is thrown away along with
  the space it took, and the stacks are reset. The monitor's fault handlers are here too: a memory fault or a divide by
  zero is reported with the address and you are back at the prompt.
- *Waiting for keys* works like the monitor's: `wfi` between PIT ticks, so an idle Forth uses almost no CPU.

Speed on the emulator: a million iterations of `DO I DROP LOOP` take about 0.4 s and `25 fib` about 0.2 s.
Not here (yet): double-cell numbers, `FIND`/`WORD` and the parsing words beyond `PARSE-NAME`, floating point,
`VALUE`/`TO`, `BLOCK`. The tests are in `tests/forth.rs`.

## Assembly syntax
`label:`, `; comment`, `.equ NAME, v`, `.org` (a program that starts with `.org` is meant to be loaded there by
something else: `vcomp asm --strip` and `Assembled::origin`), `.align`, `.space n[, fill]`,
`.byte .half .word .quad` (1/2/4/8 bytes), `.ascii`, `.string` (adds NUL). Expressions allow
numbers, `'c'` chars, symbols, `+` and `-`.

**Sections.** `.text` (the default) and `.data` switch where following lines go. The image is every
`.text` line in order followed by every `.data` line in order, however the source interleaves
them, so code always starts at `0x100` and strings and variables can sit next to the code that
uses them in the source. `.org` addresses refer to this combined layout. The TUI disassembles only
the `.text` part, so data never shows up as junk instructions.

**Includes.** `.include "file.asm"` pastes in another file, found relative to the file that
includes it. Labels are global, so the usual rule applies: a label defined twice is an error. The
including file's section is restored when the included file ends, and a file that includes itself
(even indirectly) is an error. Errors in an included file name that file and line. Because the
program starts at its first `.text` line, include code libraries *after* the main code (or begin
with a `jmp`); see `examples/include_demo.asm` and `examples/lib/console.asm`. `.include` needs a
real file, so it works with `vcomp run/asm/tui` and `asm::assemble_file`, not `asm::assemble`.
`.incbin "file"` puts the bytes of a text file (found the same way) into the current section, with
no terminator: a program can carry its own source, as `examples/forth.asm` does with its prelude.

## Macros
`.macro name params` ... `.endm` defines text that is pasted in wherever `name` is used as an
instruction. Macros are expanded while the source is read, so they cost nothing at run time and the
machine never sees them. `examples/lib/macros.asm` has a set of general ones (`inc`, `dec`, `push2`,
`enter`/`leave`, `beqi`, `bdiv`, `print "text"`, `exit`, ...) and `examples/macro_demo.asm` uses them.

```
        .macro  beqi r, imm, target     ; branch if register r equals a constant
        cmpi    \r, \imm
        beq     \target
        .endm

        beqi    r10, 15, done           ; becomes: cmpi r10, 15  /  beq done
```

| In a body | Becomes |
|---|---|
| `\name` | the argument for parameter `name` |
| `\@` | a number that is different for every expansion, so `loop\@:` is a fresh label each time (labels are global) |
| `\()` | nothing: `\r\()2` is the argument followed by `2`, not the parameter `r2` |
| any other `\x`, including `\\` | itself, so `"\n"` in a string still works |

- **Parameters and defaults.** `.macro say ch=65, port=CON_OUT`. A missing or empty argument takes the
  default; with no default it is an error, as is passing more arguments than parameters. Arguments are
  split like operands, so `"a, b"` and `[r1 + 8]` are single arguments.
- **Rules.** A macro must be defined before it is used. Names are letters, digits and `_`, are
  case-insensitive like instruction names, and cannot be an instruction or register name or be defined
  twice. Macros are global, so one defined in an included file is available afterwards. Definitions
  cannot be nested, but a macro may use other macros, to a depth of 32 (a macro that uses itself is an
  error, not a hang).
- **Sections.** The section in force is restored when an expansion ends, so a macro can put a string
  in `.data` and carry on in `.text` (that is how `print` works).
- **Catch.** Substitution is textual and also happens inside strings: with a parameter called `n`,
  `"\n"` in the body means that parameter. Name parameters something longer.
- **Errors** point at the line of the call and say which macro and body line they came from:
  `line 5: expected a register, got 'bogus' (in macro 'm', body line 1)`. Errors found later, such as
  an undefined symbol, say `(in macro 'm')`.

## Debugger (`--debug`, or when a `--break` is hit)
`step [n]`, `continue`, `break LOC`, `delete LOC`, `bl`, `regs`, `x ADDR [n]`,
`dis [ADDR] [n]`, `trace on|off`, `save FILE`, `load FILE`, `quit`. Locations are addresses or labels.
The debugger and trace write to stderr; guest output goes to stdout.

## TUI (`vcomp tui`)
`vcomp tui <prog> [--ram SIZE] [--break LOC]... [--max-steps N] [--run]` opens a full-screen view:
the guest console, registers (changed ones highlighted), a disassembly that follows `pc`
(`●` marks breakpoints, `▶` the current instruction) and a hex view of memory. It starts paused
at the entry point; `--run` starts it running. The CPU runs on its own thread, so a guest asleep
in `wfi` or stuck in a loop never freezes the interface.

`Tab` switches the keyboard between the **guest console** (every key goes to the guest's
keyboard device; Enter sends `\n`, Backspace `0x7f`) and the **debugger**:

| Key | Action |
|---|---|
| `s` / `S` | step 1 / step 10 |
| `c`, `p` | continue, pause |
| `b` | toggle a breakpoint at `pc` |
| `r` | reset the machine (keeps breakpoints) |
| `Up` `Down` `PgUp` `PgDn` `Home` | scroll the memory view |
| `f` | cycle the lower-right pane: memory, screen, then the screen on the whole window |
| `:` | command line: `break LOC`, `delete LOC`, `x ADDR`, `step [n]`, `continue`, `reset`, `save [FILE]`, `load [FILE]`, `quit` |
| `q` | quit |

`F5` run, `F6` pause, `F8` screen view, `F10` step and `F9` reset work from either pane, and
`Ctrl-C` always quits. Keys, not signals, drive the console, so the guest never sees `Ctrl-C`. A guest asleep in
`wfi` does not hold the interface up: pause, step, reset, save and load all work while it sleeps.
(Stepping *onto* a `wfi` that has nothing to wake it will wait for a key, a PIT tick or your next
command.)

**Screen.** When the guest enables the framebuffer the TUI switches the lower-right pane to it
(`f` / `F8` cycle back). Each character cell shows two pixels, the upper as the foreground of a
`▀` and the lower as its background, so a 64x48 frame fits in 64 columns by 24 rows and pixels are
close to square. A frame bigger than the pane is shown at a whole-number reduction. It needs a
terminal with 24-bit colour (most modern ones).

## Snapshots
A snapshot is the whole machine: registers, `pc`, flags, step count, PIT, device registers
(including the framebuffer's and the disk's last status) and all of RAM, stored compactly (runs of zero bytes cost almost
nothing, so a mostly-empty 1 MiB machine is a few hundred bytes). Pending keyboard input and what
the console has already printed are not included.

- `vcomp run prog --max-steps N --save FILE` writes one when the run ends; `--restore FILE` starts
  from one (the program file is still needed, for its labels and breakpoints). The snapshot fixes
  the RAM size, so `--ram` may be left out; if it is given it must match.
- In the debugger: `save FILE` and `load FILE`. In the TUI: `:save [FILE]` and `:load [FILE]`, which
  default to the program's name with a `.vcs` extension. Loading leaves the machine paused.
- A restored machine behaves exactly as the original would have from that point: the test suite
  checks that the two halves of a run make the same output as the whole.
- The format starts with the magic `VCSNAP\0` and a version byte (now 2: the disk's last status was
  added at the end). Version 1 files still load; files from a newer version or that are damaged
  are refused and change nothing. The contents of an attached disk are not stored (see Disk), and neither
  is the sound device: restoring a snapshot stops whatever was playing (see Sound).

The TUI is the default `tui` cargo feature (it pulls in `ratatui`). `cargo build
--no-default-features` gives the original dependency-free emulator.
