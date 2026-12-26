# Pebble: a 64-bit RISC-V virtual computer

Pebble emulates a RISC-V computer: **RV64IMAC** with Zicsr and Zifencei, machine, supervisor and user
modes, **Sv39** paging, and the standard CLINT and PLIC, a **16550 UART** for the console and a
device tree, so that **OpenSBI** can boot a kernel on it. Around that sit Pebble's own small devices
(keyboard, disk, framebuffer, sound, timer), which kept their registers from the first version of the
project and moved to a window in the address space.

It is meant to be small enough to read and exact enough to run real software: the CPU is checked
against QEMU instruction by instruction (see "Testing").

```
cargo build --release
./target/release/pebble                                   # the terminal interface: menus, mouse, debugger
./target/release/pebble tui prog.elf --run                # the same, with a program loaded and running
./target/release/pebble run examples/riscv/hello.elf      # (build it first, see "Writing programs")
./target/release/pebble run prog.elf --trace              # every instruction and trap, to stderr
./target/release/pebble boot kernel.elf --initrd rootfs.cpio --append "console=ttyS0"   # OpenSBI, then the kernel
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
| `0x0010_0000` | power-off device (`TEST_BASE`, the same as QEMU's `virt` test device): see below |
| `0x0200_0000` | CLINT: `msip` +0, `mtimecmp` +0x4000, `mtime` +0xBFF8 |
| `0x0C00_0000` | PLIC: source 1 = PIT, source 2 = keyboard, source 3 = sound stream, source 8 = virtio block, source 10 = UART. Contexts 0 (M) and 1 (S). Priority at 0, pending at 0x1000, enable at 0x2000 + 0x80 per context, threshold/claim at 0x200000 + 0x1000 per context |
| `0x1000_0000` | the 16550 UART (`UART_BASE`, 0x100 bytes): see below |
| `0x1000_1000` | the virtio-mmio block device (`VIRTIO_BASE`, 0x1000 bytes): see below |
| `0x1100_0000` | the Pebble device window (`DEV_BASE`, 0x200 bytes) |
| `0x8000_0000` | RAM |

The same layout as QEMU's `virt` machine for the power-off device, CLINT, PLIC, UART, the first virtio slot and RAM, so software
written for it (OpenSBI, a kernel) finds them where it expects.

### The serial console (16550 UART)

The console is an `ns16550a` at `0x1000_0000` with byte-wide registers, `reg-shift` 0, interrupt 10 on the PLIC.
Anything written to the transmit register is printed; received bytes come from the keyboard stream, the same one
`KBD_STATUS` and `KBD_DATA` read (use one or the other).

| Reg | Read | Write |
|---|---|---|
| 0 | RBR: the next received byte (0 if none); with DLAB, DLL | THR: print the byte; with DLAB, DLL |
| 1 | IER (4 bits); with DLAB, DLM | the same: bit 0 = received data, bit 1 = transmitter empty |
| 2 | IIR: `0x04` data to read, `0x02` transmitter empty (reading clears it), else `0x01`; `0xC0` added once FIFOs are on | FCR: bit 0 FIFOs on, bit 1 drops the waiting byte |
| 3, 4, 7 | LCR (bit 7 = DLAB), MCR, scratch | the same |
| 5 | LSR: `0x60`, plus bit 0 when a byte is waiting | |
| 6 | MSR: `0xB0` (carrier, DSR and CTS present) | |

The baud rate is not modelled (bytes are sent at once), and a transmit is never busy, so a driver never waits. Only
byte accesses are allowed. The terminal interface shows the UART's output in its console pane and sends keys to it.

### Power off

A 32-bit write to `0x10_0000` stops the machine, as on QEMU's `virt`: `0x5555` is success (exit status 0),
`0x3333` is failure (status 1, or the value in the upper 16 bits), and `0x7777` (reset) is ignored, since Pebble
does not reboot. A kernel finds it as `syscon-poweroff` in the device tree; OpenSBI uses it for the SBI
system-reset call. Bare-metal programs can still use `SYS_EXIT` below.

### The virtio block device

The disk attached with `--disk` (or File > Attach disk) is also a standard **virtio-mmio block device** at
`0x1000_1000`, on PLIC source 8, described in the device tree as `virtio_mmio@10001000`. A kernel with
`CONFIG_VIRTIO_MMIO` and `CONFIG_VIRTIO_BLK` (both in `linux/config.fragment`) finds it by itself and gets `/dev/vda`:
a root file system that survives the machine stopping, or a disk to mount.

It is the modern (version 2) transport with one split virtqueue of up to 256 descriptors. The features are
`VIRTIO_F_VERSION_1`, `SEG_MAX`, `BLK_SIZE` (512) and `FLUSH`; there are no indirect descriptors and no event index.
Requests (read, write, flush, get-id) are carried out as the guest writes the queue's notify register, before that
store finishes, so there is no busy state to wait for: the used ring is filled in, the interrupt line goes high, and
the guest acknowledges it through `InterruptACK`. Registers are 32-bit and aligned; the configuration space (capacity,
block size) reads at any width. A request the disk cannot satisfy (past the end, not a whole number of sectors, an
unknown type) completes with `IOERR` or `UNSUPP` and changes nothing. A chain the device cannot follow (a loop, a buffer
outside RAM, an indirect descriptor) sets `DEVICE_NEEDS_RESET` and raises a configuration-change interrupt. With no disk
attached the device id reads 0, which a kernel takes to mean there is nothing there.

It is the same disk as `DISK_CMD`: the two see the same bytes, and a guest should use one or the other. The device's
registers and queue are part of a snapshot (the disk contents still are not).

```
mke2fs -t ext2 -d rootdir disk.img 64M                 # an ext2 image from a directory, no root needed
pebble boot Image --disk disk.img --append "console=ttyS0 root=/dev/vda rw"
```

### The device window

Each register is an 8-byte slot at `DEV_BASE + offset`, accessed at its start with width 1, 2, 4 or 8.
An access inside the window that is not at a slot's start is an access fault; unassigned slots read as
zero. The offsets are the ones the first version of the project had at the bottom of memory. The
authoritative description, including the command-block layouts, is in [src/platform.rs](src/platform.rs).

| Offset | Register | |
|---|---|---|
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
- **Booting a kernel** (File > Settings, at the top): tick *Boot with OpenSBI*, then choose a **Kernel** (a Linux `Image`,
  an ELF file or a flat binary) and optionally an **Initramfs** (both have Browse buttons), the kernel's command line and
  an OpenSBI firmware file (empty finds it, see "Booting a kernel" below). OK starts it at once: OpenSBI's banner and the
  kernel's messages appear in the console pane and the keyboard goes to the kernel's console. A small RAM size is raised to
  128M when the box is ticked. Starting the interface with OpenSBI on and a kernel chosen boots it straight away; File >
  Open program runs a single program instead, File > Boot kernel returns to the kernel, and Machine > Reset starts the
  current one again. It runs paused unless *Run at once* is on (F5 runs).
- **Settings** (File > Settings): RAM size, whether the timer follows the host clock or counts instructions, the
  disk image (with a Browse button), the size of a new disk, sound (play through the host, its volume, and/or write
  a WAV file), whether a program starts running when loaded, and the snapshot file. They are checked before they are kept and are
  saved in `~/.config/pebble/config` (or `$PEBBLE_CONFIG`). Changing a disk or the volume takes effect at once; the
  other settings restart the machine.
- **The console is a terminal emulator** (`src/tui/console.rs`, VT100/xterm style): escape sequences move the cursor,
  clear and scroll parts of the screen, set colours (16, 256 and true colour) and attributes (bold, dim, italic,
  underline, reverse, strike), use scroll regions, the alternate screen and the line-drawing characters, and set the
  window title (shown on the pane's border). So `ls --color`, `top`, `less` and `vi` work. The screen is as big as the
  pane and rows keep what was written to them when the pane shrinks; a copy gets the text whole. Keys are sent the way
  xterm sends them: arrows in the guest's chosen mode, Ctrl/Alt/Shift with arrows and Delete, PgUp, PgDn, Insert,
  Shift-Tab, F11 and F12 (F1 to F10 are the interface's); a paste is bracketed when the guest asks for that. The guest's
  questions (where is the cursor, what are you) are answered, which is how BusyBox's `resize` and `vi` learn the size:
  **run `resize` in the guest after the pane changes size** (the kernel's idea of the window cannot be changed from
  outside; most programs fall back to 80 by 24 until then). Double-width characters and combining marks are not
  handled, and a line feed also returns the carriage, as the UART consoles of bare-metal programs expect.
- **The panes**: the *console* is the guest's keyboard and screen (the wheel scrolls back, the terminal's paste
  types into the guest); *registers* (changed ones are highlighted); *disassembly*, which follows the program counter
  until you scroll (click an address to set a breakpoint, `.` follows again); and *memory*, *display* or *CSRs*.
  Click a pane or press F2 to move the keyboard to it. With the console focused every key goes to the program, so
  only function keys, Alt-keys and Ctrl-Q are the interface's: F3 open, F4 attach disk, F5 run, F6 pause, F7 step,
  F8 step 10, F9 reset, F1 keys. With the disassembly or memory focused: `s` `S` `c` `p` `b` `g` `.` `f` and the arrows;
  `q` quits (after asking, while the machine is going; Ctrl-Q and File > Quit do not ask). Alt-Z (or `z`) zooms the
  focused pane to the whole screen. In a window under 84 columns the registers and the lower pane have no room: zoom
  to them with F2 and Alt-Z. Text fields (settings, file name, address) edit at a cursor: arrows, Home, End, Delete,
  Ctrl-W, Ctrl-U, Ctrl-K, and Ctrl-Left/Right by word. Status messages fade after a few seconds; errors are red.
- **Power**: Alt-P opens a command palette (type `mstp` for Machine > Step; it lists only what can be done now).
  Menus underline the letter that picks an item. In dialogs Tab goes on to the OK and Cancel buttons, and Enter
  presses the one that is lit. Drag over console text to select it (it is copied through the terminal, OSC 52;
  Alt-C or Edit > Copy selection copies it again); the selection stays on its text when you scroll, and dragging
  past the top or bottom edge scrolls. Double-click takes a word, triple-click a row. Drag the border under the
  console, the left edge of the right-hand column, or the bottom of the registers to resize them; double-click a
  border to reset it. Right-click an instruction (set or remove a breakpoint, run to it, show it in memory, copy
  its address), a breakpoint in the list, or the console (copy, clear) for a menu. Click an
  instruction in the disassembly and press `u` (Machine > Run to cursor) to run to it; View > Breakpoint list shows
  every breakpoint (click one to see it, click its × to remove it). Step counts above 10,000 are shortened (`1.2M`).
- **Looks**: the pane that has the keyboard has a heavy border as well as a colour. The disassembly colours mnemonics,
  registers, numbers and branch targets; memory and registers dim zeros and mark what the last step changed. A frame on
  the display is averaged down to fit the pane (or enlarged by whole times when it is small), and the title says by how
  much. The welcome screen lists the last programs opened (`1` to `9`, or click) and a button for the kernel in the
  settings (`b`). File > Settings > Colours picks `auto`, `dark`, `light`, `contrast` (bold, for hard-to-read screens),
  `mono` (no colour at all), `dusk` (24-bit colour with a muted palette and a dark menu bar, for dark terminals)
  or `custom`. `auto` is `mono` when `NO_COLOR` is set, `dusk` when `$COLORTERM` is `truecolor` or `24bit`, and `dark`
  otherwise. A choice shows at once behind
  the dialog, and Cancel puts the old colours back. `custom` reads the file `theme` next to the settings file:
  `name = style` lines, `#` for comments, and `base = dark` (or light, contrast, mono, dusk) to start from one of the
  built-in themes. A style is a colour (a name like `cyan` or `lightred`, a number 0-255 or `#rrggbb`), then
  optionally `on` and a background colour, then any of `bold dim italic underline reverse`, as in
  `border_focus = #ff8800 bold` or `bar = black on gray`. The names are `bar bar_lit bar_off dim err warn border
  border_focus title_focus dialog accent changed zero pc pc_fault label bp mnemonic reg imm target hint_label`
  and `paused running exited faulted` for the status pill. A mistake is reported with its line number, and the
  dark colours are used until it is fixed (press OK in the settings dialog to read the file again). The settings dialog is grouped, marks with ↻ what
  restarts the machine, and Tab skips the fields that do not apply.
- The machine runs on its own thread, so a program that spins or sleeps in `wfi` never freezes the interface.
  The code is in `src/tui/` (`app` state and input, `ui` drawing, `machine` the worker, `picker`, `settings`, `input` line editing, `theme` the colours).

## Command line

```
pebble                          the terminal interface (when stdin and stdout are terminals)
pebble tui [PROG] [options]     the same with a program loaded; --ram, --disk, --disk-size, --steps-timer,
                                --audio, --volume, --wav, --restore, and --run to start it at once
pebble run PROG [options]       PROG is an ELF executable or a flat binary loaded at 0x80000000
pebble boot KERNEL [options]    OpenSBI, then KERNEL in supervisor mode, with a device tree ("Booting a kernel")
pebble dtb FILE [--ram SIZE]    write the device tree the machine gives its firmware
pebble disasm PROG [--base A]   disassemble a flat binary
pebble fs ...                   the file system on a disk image (below)
```

`run` options: `--ram SIZE` (16M), `--trace`, `--input FILE`, `--disk FILE` with `--disk-size SIZE` to make
it, `--audio`, `--volume N`, `--wav FILE`, `--max-steps N`, `--steps-timer N`, `--dump` (registers at the end), `--stats` (instructions, seconds and MIPS at the end), `--save FILE`,
`--restore FILE`. Guest output goes to stdout, traces to stderr. The exit status is the guest's
`SYS_EXIT` value.

**Snapshots** hold the registers, CSRs, privilege mode, devices' registers and all of RAM, stored
compactly (runs of zeros cost almost nothing). Pending keyboard input, what the console already
printed, the contents of an attached disk and the sound device's queues and registers are not included. The format
starts with `VCSNAP\0` and a version (now 5, which added the virtio block device's registers and queue; 4 added the UART's); older snapshots are not read.

## Writing programs

There is no assembler of our own yet; use LLVM. With clang and lld installed:

```
cd examples/riscv
clang --target=riscv64 -march=rv64imac -mabi=lp64 -nostdlib -static -fuse-ld=lld -Wl,-T,link.ld hello.S -o hello.elf
../../target/release/pebble run hello.elf          # hello from RISC-V
```

`link.ld` places the program at `0x8000_0000`. A C program needs a few lines of startup code to set up
a stack (the machine starts with `sp` at the top of RAM) and a trap vector; `tests/riscv/rt.S`,
`rt.c` and `rt.h` are a complete example with UART output helpers, trap handlers and S/U-mode entry. To print,
write bytes to the UART at `0x1000_0000`; to stop, write `0x5555` to `0x10_0000` (or a value to `SYS_EXIT`).

## Booting a kernel

`pebble boot` starts the machine the way a kernel expects. **OpenSBI** (the `fw_dynamic` build for its generic
platform, which QEMU ships as `opensbi-riscv64-generic-fw_dynamic.bin`) runs in machine mode from the start of RAM,
reads the **device tree** Pebble generates, sets up the timer, interrupts and memory protection, offers the
supervisor binary interface (console, timer, system reset, hart states) and starts the kernel in supervisor mode.

```
pebble boot KERNEL [--initrd FILE] [--append "args"] [--firmware FILE] [--ram SIZE] [--disk FILE] [--audio] ...
```

- **KERNEL** is a RISC-V Linux `Image` (placed at its `text_offset`, normally `0x8020_0000`), an ELF file (placed
  where its segments say, entered at its entry point), or any flat binary (at `0x8020_0000`).
- **Firmware** is found at `--firmware FILE`, `$PEBBLE_FIRMWARE`, or the places QEMU and distributions install it
  (`/usr/share/qemu/opensbi-riscv64-generic-fw_dynamic.bin`, `/usr/share/opensbi/...`). It is not part of this repository.
- `--ram` defaults to 128M; `--append` is the kernel command line (default `console=ttyS0 earlycon`); the other
  options are `run`'s. The console is the UART on stdin and stdout.
- The loader puts the kernel at `0x8020_0000`, the initial RAM disk halfway up RAM, the device tree 2 MiB-aligned
  near the top (with room after it, because OpenSBI adds to it), and OpenSBI's `fw_dynamic_info` block (next
  address, next mode S) at the top. It starts the CPU at `0x8000_0000` with `a0` = 0, `a1` = the tree, `a2` = the
  info block.
- `pebble dtb out.dtb` writes the tree; `dtc -I dtb -O dts out.dtb` shows it. It describes the memory, one hart
  (`rv64imac_zicsr_zifencei`, Sv39, 10 MHz timebase), the CLINT, the PLIC, the `ns16550a`, the power-off device and
  the command line and initrd under `/chosen`, and the virtio block device (below). Pebble's own devices (the
  disk command register, display, sound) are not in it: no kernel has a driver for them.

### Linux

Linux 7.3 boots to a user-space program on Pebble: OpenSBI starts the kernel, which finds the CPU, timer, PLIC and
UART in the device tree, mounts its initramfs, runs `/init`, takes console input through the UART's interrupt, and
powers the machine off through the SBI. The kernel and root file system are not in this repository. [linux/](linux/)
builds them with LLVM (clang, ld.lld, nothing else), from a Linux source tree you have:

```
linux/build.sh /path/to/linux-7.3.5 /tmp/pebble-linux      # a few minutes: Image (2.7 MB), initramfs.cpio and rootfs.cpio
pebble boot /tmp/pebble-linux/Image --initrd /tmp/pebble-linux/initramfs.cpio
```

`linux/config.fragment` is what is added to `make tinyconfig` (64-bit RISC-V, no FPU or SMP, the 16550 console,
an initramfs, the virtio block driver with ext2/3/4, `#!` scripts, the syscon power-off), and `linux/init.c` is the tiny `/init` in `initramfs.cpio`: it uses
system calls only, no C library. It prints what the kernel reports (`/proc/cpuinfo`, `/proc/meminfo`, `/proc/interrupts`),
times a 20 ms sleep, echoes lines typed on the console until you type `exit`, and powers off. It boots in under a second.

**A disk.** With the virtio block driver in the kernel, `--disk FILE` gives Linux a `/dev/vda`, and the root file system
can live on it instead of in an initramfs (see "The virtio block device" above for making an ext2 image). A kernel built
before the driver was added in `linux/config.fragment` needs rebuilding (run `linux/build.sh` again into a fresh output
directory) before it can see the disk.

**BusyBox, CoreMark and a clock speed.** `build.sh` also makes `rootfs.cpio`, a real root file system, with
[linux/userland.sh](linux/userland.sh) (you can run that on its own: `linux/userland.sh LINUX_SOURCE_DIR OUT_DIR`).
It needs no cross compiler and no C library from your distribution. It downloads musl, BusyBox, CoreMark and LLVM's
compiler-rt builtins (checked against hashes in the script, kept in `OUT/dl`) and builds them with clang and lld for
`rv64imac`, static and soft-float: musl first, with the kernel's headers from the source tree you gave, then everything
else against it (`linux/musl-clang` is the compiler wrapper). The whole thing takes a couple of minutes.

```
pebble boot /tmp/pebble-linux/Image --initrd /tmp/pebble-linux/rootfs.cpio       # a shell, on the console
pebble boot /tmp/pebble-linux/Image --initrd /tmp/pebble-linux/rootfs.cpio --append "console=ttyS0 bench" --stats
```

The first gives an `ash` prompt over BusyBox 1.37 (about 400 applets: `ls`, `ps`, `free`, `awk`, `sed`, `vi`, ...), started by
BusyBox's own `init` from `/etc/inittab`. In it:

| | |
|---|---|
| `mhz` | **an approximate clock speed**: loops with a known number of instructions per pass (ALU, loads and stores, multiplies), timed against the kernel's clock, reported as millions of instructions per second, which is MHz for a core that does one instruction per cycle (Pebble has no cycles). The first line is the answer. `mhz -t MS -n ROUNDS` runs longer and takes the best. With `--steps-timer N` the clock is the instruction count, so `mhz` reports the speed that setting gives the machine instead of the host's. |
| `coremark.exe` | [CoreMark](https://www.eembc.org/coremark/) 1.0, built with clang `-O2`. `coremark.exe 0x0 0x0 0x66 0` picks its own iteration count and runs 10 to 20 seconds (a valid score); a number instead of the last `0` fixes the count. The checksums it prints (`crclist 0xe714`, `crcmatrix 0x1fd7`, `crcstate 0x8e3a`) are the right ones only if the CPU computed everything correctly. |
| `bench` | `mhz`, then CoreMark. `bench quick` runs 1000 iterations (a few seconds; CoreMark calls that an invalid run, the number is still comparable). |

Booting with `bench` (or `bench=quick`) on the kernel command line runs it at start-up and powers the machine off, and
`--stats` makes `pebble run` or `boot` print the instructions executed, the time and the MIPS at the end (idle time
counts, so it is the whole run's average, not the peak). On the development machine (a 20-thread desktop, release build) that gives:

```
approx. clock speed: 67 MHz (if one instruction takes one cycle)
  alu            75.8 MIPS
  load/store     50.8 MIPS
  mul/div        73.8 MIPS
CoreMark 1.0 : 199.84 / clang 23.1.7 -O2 -DPERFORMANCE_RUN=1 -DMULTITHREAD=1 / Heap       (3.0 CoreMark/MHz)
```

The two agree: 3 CoreMark per MHz is ordinary for a small in-order RISC-V core, so the 67 MHz that `mhz` reports and the
200 CoreMark are the same measurement from two sides. Both are the emulator's speed on that host; nothing here is a model of
how fast a real chip would run.

`tests/sbi/payload.c` is a small supervisor-mode program that shows what a kernel gets: it calls the SBI (version,
extension probing, the debug console, a timer interrupt, shutdown), turns Sv39 paging on and takes page faults.
Pebble and QEMU print the same thing for it. Build it with `tests/sbi/build.sh` and run
`pebble boot tests/sbi/bin/payload.elf`.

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
  transcript. It must match the checked-in `expected/*.out` and QEMU's output (the same binary runs on both: the
  UART and the power-off device are where QEMU has them). The binaries are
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

`tests/virtio.rs` drives the virtio block device from the host the way a kernel's driver does (the handshake, reads, writes, scattered buffers, every error path, the interrupt through the PLIC, a snapshot in the middle).
`tests/boot.rs` covers the UART (every register, both interrupts through the PLIC, snapshots), the power-off device,
the device tree (decompiled with `dtc` when it is installed), the boot loader, and real boots: OpenSBI starting
`tests/sbi/bin/payload.elf` and its transcript (skipped when no OpenSBI firmware is installed), and Linux, when
`PEBBLE_LINUX` names a directory holding `Image` and `initramfs.cpio` (from `linux/build.sh`): the test checks the
kernel's messages, a line typed on the console and the power-off; and, when `rootfs.cpio` is there too, BusyBox: a shell
session that runs `awk`, `mhz` and CoreMark and checks CoreMark's checksums, and (if the kernel was built with
`CONFIG_VIRTIO_BLK`; it skips otherwise) the disk: the guest reads a sector the host wrote, writes one back, and the host checks
the image afterwards.

The rest: `tests/rv_basic.rs` (instruction edge cases, the disassembler, the CLI), `tests/devices.rs`
(UART output, keyboard, disk, sound, timer, PIT/PLIC interrupts, snapshots, ELF loading), `tests/audio.rs`
(the synthesizer, the mixer and the sound stream), `tests/alsa.rs` (the live output, on ALSA's silent `null` device, skipped without
`libasound`), `tests/vcfs2.rs` and `tests/vcfs2_cli.rs` (the file system).

## What is not here yet

The project used to be a different machine with its own instruction set. That machine, its assembler,
debugger and TUI (the new terminal interface above replaces its debugger), a monitor, a compiling Forth and a guest file-system library, all written in its
assembly, are kept in [legacy/](legacy/) (with their old README and tests) and are **not built**. The
devices kept their registers so that these can be ported. Next steps, roughly in order:

1. Describing the display and sound in the device tree, with drivers for them (the disk now has one: it is a
   virtio-mmio block device, see above).
2. A virtio-net device, so that the Linux guest can reach a network.
3. A RISC-V assembler and the monitor and Forth ported to it; the guest file-system library.
4. Boot mode in the terminal interface (today it is `pebble boot` on the command line).
