//! The machine's memory map and its devices' registers.
//!
//! The CPU is RISC-V (RV64IMAC, machine, supervisor and user modes, Sv39 paging). The memory map
//! follows QEMU's `virt` machine where there is a counterpart, so standard firmware and kernels
//! find what they expect:
//!
//! ```text
//! 0x0010_0000  TEST      power-off (QEMU's sifive_test): the device OpenSBI shuts the machine down with
//! 0x0200_0000  CLINT     software interrupt, timer (mtime, mtimecmp)
//! 0x0c00_0000  PLIC      external interrupts: 1 = PIT, 2 = keyboard, 3 = sound stream, 8 = virtio, 10 = UART
//! 0x1000_0000  UART      16550 serial console (the keyboard's input arrives here too)
//! 0x1000_1000  VIRTIO    virtio-mmio block device (the `--disk` image, for Linux)
//! 0x1100_0000  DEV       the pebble devices below (keyboard, PIT, disk, sound, display)
//! 0x8000_0000  RAM
//! ```
//!
//! # The pebble devices
//!
//! They are the original devices with the registers they always had, now in a window at
//! [`DEV_BASE`]. Each register is an 8-byte slot: access it at the start of the slot with any
//! width (1, 2, 4 or 8 bytes). Anything else inside the window is an access fault. Reading a
//! write-only register gives 0; writing a read-only or unused one is ignored. Addresses given to
//! the disk, sound and display are physical addresses.

// ---- Memory map ----

/// Where RAM starts. The reset `pc` is here.
pub const RAM_BASE: u64 = 0x8000_0000;

pub const CLINT_BASE: u64 = 0x0200_0000;
pub const CLINT_SIZE: u64 = 0x1_0000;
/// Software-interrupt pending bit of hart 0 (bit 0).
pub const CLINT_MSIP: u64 = 0x0000;
/// Timer compare: the timer interrupt is pending while `mtime >= mtimecmp`.
pub const CLINT_MTIMECMP: u64 = 0x4000;
/// The free-running timer, `TIMEBASE_HZ` ticks a second.
pub const CLINT_MTIME: u64 = 0xBFF8;
/// Ticks of `mtime` per second.
pub const TIMEBASE_HZ: u64 = 10_000_000;

pub const PLIC_BASE: u64 = 0x0C00_0000;
pub const PLIC_SIZE: u64 = 0x0400_0000;
/// PLIC source numbers.
pub const IRQ_PIT: u32 = 1;
pub const IRQ_KBD: u32 = 2;
/// Raised while the sound stream is at or below its low-water mark (see `PCM_CTRL`).
pub const IRQ_PCM: u32 = 3;

/// Where the machine is powered off: see [`TEST_PASS`].
pub const TEST_BASE: u64 = 0x10_0000;
pub const TEST_SIZE: u64 = 0x1000;
/// Write this (32 bits) to `TEST_BASE` to stop the machine with exit code 0.
pub const TEST_PASS: u64 = 0x5555;
/// Write this in the low half to stop with a failure; the high half is the exit code (at least 1).
pub const TEST_FAIL: u64 = 0x3333;
/// A request to reboot. It is accepted and ignored: Pebble does not reboot.
pub const TEST_RESET: u64 = 0x7777;

/// The serial console, a 16550 UART (see `uart.rs`): eight byte-wide registers.
pub const UART_BASE: u64 = 0x1000_0000;
pub const UART_SIZE: u64 = 0x100;
/// PLIC source of the UART.
pub const IRQ_UART: u32 = 10;

/// A virtio-mmio block device (see `virtio.rs`): the disk attached with `--disk`, as the kernel
/// sees it. The address is QEMU's first virtio slot.
pub const VIRTIO_BASE: u64 = 0x1000_1000;
pub const VIRTIO_SIZE: u64 = 0x1000;
/// PLIC source of the virtio block device.
pub const IRQ_VIRTIO: u32 = 8;

pub const DEV_BASE: u64 = 0x1100_0000;
pub const DEV_SIZE: u64 = 0x200;

// ---- Devices (offsets from DEV_BASE) ----

/// Read: keyboard status, `KBD_READY` | `KBD_EOF`.
pub const KBD_STATUS: u64 = 0xB0;
/// Read: take the next key (0 if none is waiting; check `KBD_STATUS` first).
pub const KBD_DATA: u64 = 0xB8;
/// Write: stop the machine with the written value as the exit code.
pub const SYS_EXIT: u64 = 0xC0;
/// Read/write: keyboard control. Bit 0 `KBD_IRQ_EN` raises PLIC source `IRQ_KBD` while a key is
/// waiting or the input has closed.
pub const KBD_CTRL: u64 = 0xD0;
/// `KBD_CTRL` bit 0.
pub const KBD_IRQ_EN: u64 = 1;
/// `KBD_STATUS` bit 0: a key is waiting.
pub const KBD_READY: u64 = 1;
/// `KBD_STATUS` bit 1: input is closed and every key has been read.
pub const KBD_EOF: u64 = 2;

/// Read/write: the programmable interval timer's period in milliseconds; 0 turns it off. While it
/// runs, `PIT_STATUS` bit 0 is set once a period has passed (missed periods coalesce), and PLIC
/// source `IRQ_PIT` is raised.
pub const PIT_PERIOD: u64 = 0x100;
/// Read: bit 0 is set when a period has passed. Write: clear it.
pub const PIT_STATUS: u64 = 0x108;
/// Read: milliseconds since the machine started.
pub const TIME_MS: u64 = 0x110;
/// Read: bytes of RAM.
pub const RAM_SIZE: u64 = 0x118;

/// Read/write: physical address of the framebuffer's pixel data (see `FB_CTRL`).
pub const FB_BASE: u64 = 0xD8;
/// Read/write: framebuffer width in pixels (1..=`FB_MAX_DIM`).
pub const FB_WIDTH: u64 = 0xE0;
/// Read/write: framebuffer height in pixels (1..=`FB_MAX_DIM`).
pub const FB_HEIGHT: u64 = 0xE8;
/// Read/write: framebuffer control. Bit 0 `FB_ENABLE` turns the display on.
pub const FB_CTRL: u64 = 0xF0;
/// `FB_CTRL` bit 0: show the framebuffer. Pixels are 32-bit little-endian `0x00RRGGBB`, row by
/// row from the top left, with no padding between rows. The display reads RAM directly, so
/// the guest just stores pixels; there is no flip or vsync.
pub const FB_ENABLE: u64 = 1;
/// Largest framebuffer width or height.
pub const FB_MAX_DIM: u64 = 512;

// ---- Disk ----
//
// The disk is driven by one register and a command block in RAM. Fill in a block of six 64-bit
// words, then store its physical address to `DISK_CMD`. The command runs to completion before the
// store finishes (there is no interrupt or busy state), and the result is written back into the
// block. Loading `DISK_CMD` gives the status of the last command (0 before any).
//
//   +0  DISK_D_OP        in:  DISK_INFO, DISK_READ or DISK_WRITE
//   +8  DISK_D_SECTOR    in:  first sector
//   +16 DISK_D_ADDR      in:  address of the buffer (count * 512 bytes)
//   +24 DISK_D_COUNT     in:  number of sectors (0 does nothing: the sector and address are ignored)
//   +32 DISK_D_STATUS    out: DISK_OK or a DISK_E_* error
//   +40 DISK_D_CAPACITY  out: disk size in sectors (0 with no disk attached)
//
// A block that is not entirely inside RAM is an access fault. Every other problem is reported
// in the status, and a failed command changes neither the disk nor RAM.

/// Write: address of a command block; running it is the effect. Read: last status.
pub const DISK_CMD: u64 = 0xC8;
/// Bytes per sector.
pub const DISK_SECTOR_SIZE: u64 = 512;
/// Size of the command block in bytes.
pub const DISK_BLOCK_SIZE: u64 = 48;
pub const DISK_D_OP: u64 = 0;
pub const DISK_D_SECTOR: u64 = 8;
pub const DISK_D_ADDR: u64 = 16;
pub const DISK_D_COUNT: u64 = 24;
pub const DISK_D_STATUS: u64 = 32;
pub const DISK_D_CAPACITY: u64 = 40;
/// Operation: just report the capacity.
pub const DISK_INFO: u64 = 0;
/// Operation: copy sectors from the disk into RAM.
pub const DISK_READ: u64 = 1;
/// Operation: copy sectors from RAM onto the disk.
pub const DISK_WRITE: u64 = 2;
/// Status: done.
pub const DISK_OK: u64 = 0;
/// Status: no disk is attached (start `pebble` with `--disk`).
pub const DISK_E_NODISK: u64 = 1;
/// Status: the sectors are not all on the disk.
pub const DISK_E_RANGE: u64 = 2;
/// Status: the buffer is not all inside RAM.
pub const DISK_E_RAM: u64 = 3;
/// Status: unknown operation.
pub const DISK_E_OP: u64 = 4;
/// Status: the host failed to read or write the image.
pub const DISK_E_IO: u64 = 5;

// ---- Sound ----
//
// Four channels, each a ring of 2048 notes (8 KiB), mixed to mono 16-bit samples at 44.1 kHz. Like
// the disk it is driven by one register and a command block in RAM: fill in the block, then store
// its physical address to `AUDIO_CMD`. The command runs at once; the result is written back into
// the block. Loading `AUDIO_CMD` gives the status of the last command (0 before any).
//
// A note is 4 bytes, little-endian: a 16-bit tone, then a 16-bit duration in samples (1/44100 s;
// 0 is skipped). The low 12 bits of the tone are the frequency in Hz (0 is a rest); bits 12-13
// are reserved (keep them 0); the top two bits pick the instrument.
//
// `AUDIO_PLAY` takes a buffer of up to 32 KiB split into four 8 KiB sections, one per channel,
// and appends each section's first `count` notes to that channel's ring. The device plays each
// ring in order, one note after another, and the channels in parallel. It is all or nothing: if
// any ring lacks room, nothing is queued and the status is `AUDIO_E_FULL`.
//
//   +0   AUDIO_D_OP     in:  AUDIO_INFO, AUDIO_PLAY or AUDIO_STOP
//   +8   AUDIO_D_STATUS out: AUDIO_OK or an AUDIO_E_* error
//   +16  AUDIO_D_ADDR   in:  address of the buffer (AUDIO_PLAY)
//   +24  AUDIO_D_COUNT  in:  4 words: notes to queue from section 0, 1, 2, 3 (AUDIO_PLAY)
//   +56  AUDIO_D_FREE   out: 4 words: free note slots in each ring
//   +88  AUDIO_D_BUSY   out: bit c is set while channel c is sounding or has notes queued
//
// A block that is not entirely inside RAM is an access fault. Every other problem is reported in
// the status, and a failed command queues nothing.

/// Write: address of a command block; running it is the effect. Read: last status.
pub const AUDIO_CMD: u64 = 0xF8;
/// Samples per second.
pub const AUDIO_SAMPLE_RATE: u64 = 44_100;
pub const AUDIO_CHANNELS: u64 = 4;
/// Bytes per note.
pub const AUDIO_NOTE_SIZE: u64 = 4;
/// Bytes per channel section of the buffer, and per ring.
pub const AUDIO_SECTION_SIZE: u64 = 8192;
/// Notes a ring holds.
pub const AUDIO_RING_NOTES: u64 = 2048;
/// Bytes in a whole buffer: four sections.
pub const AUDIO_BUFFER_SIZE: u64 = 32768;
/// Size of the command block in bytes.
pub const AUDIO_BLOCK_SIZE: u64 = 96;
pub const AUDIO_D_OP: u64 = 0;
pub const AUDIO_D_STATUS: u64 = 8;
pub const AUDIO_D_ADDR: u64 = 16;
pub const AUDIO_D_COUNT: u64 = 24;
pub const AUDIO_D_FREE: u64 = 56;
pub const AUDIO_D_BUSY: u64 = 88;
/// Operation: just report the free space and which channels are busy.
pub const AUDIO_INFO: u64 = 0;
/// Operation: queue notes.
pub const AUDIO_PLAY: u64 = 1;
/// Operation: silence everything and empty all four rings.
pub const AUDIO_STOP: u64 = 2;
/// Status: done.
pub const AUDIO_OK: u64 = 0;
/// Status: unknown operation.
pub const AUDIO_E_OP: u64 = 1;
/// Status: a section holds more than 2048 notes.
pub const AUDIO_E_COUNT: u64 = 2;
/// Status: a section is not all inside RAM.
pub const AUDIO_E_RAM: u64 = 3;
/// Status: a ring has too little room for its notes.
pub const AUDIO_E_FULL: u64 = 4;
/// Tone bits 0-11: the frequency in Hz.
pub const AUDIO_FREQ_MASK: u64 = 0x0FFF;
/// `AUDIO_D_BUSY` bit 4 (above the four channels): streamed samples are waiting to be played.
pub const AUDIO_BUSY_PCM: u64 = 1 << 4;
/// Tone bits 14-15: the instrument.
pub const AUDIO_TRIANGLE: u64 = 0x0000;
pub const AUDIO_SQUARE: u64 = 0x4000;
pub const AUDIO_SAW: u64 = 0x8000;
pub const AUDIO_NOISE: u64 = 0xC000;

// ---- Sound stream ----
//
// For sound that is computed as it plays (a synthesizer, a mixer, a music player) rather than
// described as notes. The guest hands the device raw samples, 16-bit signed little-endian, mono,
// at the same 44.1 kHz; the device plays them in order, at that rate, mixed with whatever the
// note channels are doing (the sum is clipped). The stream is a first-in first-out queue of
// `PCM_CAPACITY` samples (about 370 ms): the guest keeps it topped up, and the length of what it
// keeps queued is its latency. Like the notes it is driven by one register and a command block:
//
//   +0   PCM_D_OP        in:  PCM_INFO, PCM_WRITE or PCM_STOP
//   +8   PCM_D_STATUS    out: PCM_OK or a PCM_E_* error
//   +16  PCM_D_ADDR      in:  address of the samples (PCM_WRITE)
//   +24  PCM_D_COUNT     in:  how many samples to write (PCM_WRITE)
//   +32  PCM_D_WRITTEN   out: how many were taken: the smaller of the count and the free room
//   +40  PCM_D_FREE      out: free room, in samples
//   +48  PCM_D_QUEUED    out: samples waiting to be played
//   +56  PCM_D_UNDERRUNS out: how many times the stream ran dry while playing (since reset)
//
// `PCM_WRITE` takes what fits and says how much that was, so a guest can write whatever it has and
// keep the rest for next time. Samples taken are not given back. `PCM_STOP` throws away what has
// not been played. `PCM_D_QUEUED` reaching 0 means everything has been played. An underrun is
// counted when the device wants a sample and the queue is empty after it had been playing, so a
// stream that ends is counted a moment after it runs out (or not at all if the machine stops
// first). Playing needs the clock to run: on the wall clock the queue empties in real time; with
// `--steps-timer` it empties as instructions are executed. With live sound the queue is drained a
// little ahead of real time (about 40 ms) because that much is already handed to the sound card.
//
// `PCM_CTRL` bit 0 (`PCM_IRQ_EN`) raises PLIC source `IRQ_PCM` while the queue holds `PCM_WATER`
// samples or fewer: refill it (or write enough to put it above the mark) and the line drops. A
// guest sleeping in `wfi` is woken in time. Neither register, nor the queue, is part of a snapshot.

/// Write: address of a command block; running it is the effect. Read: last status.
pub const PCM_CMD: u64 = 0x120;
/// Read/write: bit 0 `PCM_IRQ_EN`.
pub const PCM_CTRL: u64 = 0x128;
/// `PCM_CTRL` bit 0.
pub const PCM_IRQ_EN: u64 = 1;
/// Read/write: the low-water mark, in samples (at most `PCM_CAPACITY`).
pub const PCM_WATER: u64 = 0x130;
/// Samples the stream can hold.
pub const PCM_CAPACITY: u64 = 16384;
/// Bytes in a command block.
pub const PCM_BLOCK_SIZE: u64 = 64;
pub const PCM_D_OP: u64 = 0;
pub const PCM_D_STATUS: u64 = 8;
pub const PCM_D_ADDR: u64 = 16;
pub const PCM_D_COUNT: u64 = 24;
pub const PCM_D_WRITTEN: u64 = 32;
pub const PCM_D_FREE: u64 = 40;
pub const PCM_D_QUEUED: u64 = 48;
pub const PCM_D_UNDERRUNS: u64 = 56;
/// Operation: only report the state.
pub const PCM_INFO: u64 = 0;
/// Operation: queue samples.
pub const PCM_WRITE: u64 = 1;
/// Operation: throw away the samples not yet played.
pub const PCM_STOP: u64 = 2;
/// Status: done.
pub const PCM_OK: u64 = 0;
/// Status: unknown operation.
pub const PCM_E_OP: u64 = 1;
/// Status: the count is larger than the queue could ever hold.
pub const PCM_E_COUNT: u64 = 2;
/// Status: the samples are not all inside RAM.
pub const PCM_E_RAM: u64 = 3;
