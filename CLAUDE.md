# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## What this is

Pebble: a 64-bit RISC-V emulator (RV64IMAC + Zicsr/Zifencei, M/S/U modes, Sv39) that runs bare-metal programs and boots Linux through OpenSBI. The CPU is checked instruction-by-instruction against QEMU. [README.md](README.md) is long and authoritative on the memory map, device registers, CLI options, the terminal UI's keys, and the VCFS disk format; read the relevant section rather than re-deriving it.

## Commands

```bash
cargo build --release          # binary: target/release/pebble
cargo test                     # everything; needs only Rust
cargo test --test rv_basic     # one integration-test file (tests/rv_basic.rs)
cargo test --test devices uart # one test (name filter) in one file
```

- `[profile.test]` is `opt-level = 3` and `[profile.dev]` is `opt-level = 1`, because the conformance tests run tens of millions of guest instructions. Don't lower them.
- Tests that need external tools **skip silently** when they are missing: QEMU (`qemu-system-riscv64`) for `rv_diff`/`rv_system`, `dtc` for the device-tree test, OpenSBI firmware for the SBI/Linux boots in `tests/boot.rs`, `libasound` for `tests/alsa.rs`, util-linux `script` for the pty test in `tests/tui.rs`. A green run on a machine without them proves less.
- `PEBBLE_DIFF_N=600` / `PEBBLE_DIFF_SEED=n` widen or replay the random QEMU differential test. `PEBBLE_BLESS=1 cargo test --test rv_system` rewrites `tests/riscv/expected/*.out`. `PEBBLE_LINUX=<dir>` (holding `Image`, `initramfs.cpio`, optionally `rootfs.cpio`) enables the real Linux boot tests.
- Guest test programs are **committed as binaries** (`tests/riscv/bin/*.elf`, `tests/sbi/bin/payload.elf`) so tests don't need a toolchain. After editing a `.c`/`.S` there, rebuild with `tests/riscv/build.sh` or `tests/sbi/build.sh` (needs clang + lld), and commit the new ELF and, if the output legitimately changed, the blessed `expected/*.out`. `cexh` only checks a digest in git.
- Linux kernel + BusyBox root fs (not in the repo): `linux/build.sh /path/to/linux-src OUT_DIR` (LLVM only, downloads musl/BusyBox/CoreMark with hash checks), then `pebble boot OUT/Image --initrd OUT/rootfs.cpio`.

## Architecture

Single crate, a library (`pebble`, `src/lib.rs`) plus the `pebble` binary (`src/main.rs`: subcommands `run`, `boot`, `tui`, `disasm`, `dtb`, `fs`). **The only dependency is `ratatui`, and only `src/tui/` may use it**; the emulator core is std-only. Keep it that way (including the ALSA output, which `dlopen`s `libasound` at runtime rather than linking it).

**Emulator core**
- `cpu.rs`: hart, CSRs, traps, Sv39 walker with a software TLB (flushed on `satp`/`sfence.vma`). Compressed instructions are expanded to 32-bit by `rvc.rs` after fetch. PMP registers are stored but not enforced; no F/D.
- `bus.rs`: physical memory plus the devices on it (RAM, CLINT, PLIC, UART, the Pebble device window). Owns the timebase: host wall-clock, or deterministic `Timebase::Steps(n)` where `wfi` jumps the clock to the next deadline.
- `platform.rs`: **the single source of truth for the memory map, register offsets and DMA command-block layouts.** The map mirrors QEMU's `virt` for the test device/CLINT/PLIC/UART/RAM so OpenSBI and kernels work unmodified; the "Pebble devices" (keyboard, disk, framebuffer, two sound paths, PIT) are a legacy-register window at `DEV_BASE` and are *not* in the device tree.
- `uart.rs` (16550), `disk.rs` (sector storage), `virtio.rs` (virtio-mmio block device on the same storage, for Linux), `audio.rs` + `alsa.rs` (mixer/stream and live playback thread), `term.rs` (host terminal cbreak mode).
- `boot.rs` + `fdt.rs` + `elf.rs`: the `pebble boot` loader. Lays out OpenSBI, kernel (`0x8020_0000`), initrd, a generated device tree near the top of RAM, and the `fw_dynamic_info` block. Firmware is not in the repo (found via `--firmware`, `$PEBBLE_FIRMWARE`, or QEMU/distro install paths).
- `disasm.rs`: used by the CLI, the TUI disassembly pane and trace output.

**Terminal UI (`src/tui/`)**
- The machine runs on its **own worker thread** (`machine.rs`); the UI sends `Cmd`s and reads published `Snapshot`s. Guest console output comes through a shared byte buffer, and guest keystrokes go straight into the keyboard channel, never through the worker (which may be blocked in `wfi`). Don't route key input through the worker.
- `console.rs` is a VT100/xterm terminal emulator that renders the guest UART output (this is what makes `vi`/`top` work in the Linux guest). `app.rs` is state + all key/mouse handling, `ui.rs` is drawing, `theme.rs` the colour themes and custom `theme` file, `settings.rs`/`picker.rs`/`input.rs` the dialogs and line editing. Settings persist in `~/.config/pebble/config` (or `$PEBBLE_CONFIG`).
- `tests/tui.rs` drives the app headlessly with synthetic key/mouse events into a test buffer; extend it when changing input handling or layout.

**File systems**: `fs.rs` is VCFS v2 (FAT-style chains, 64-byte dir entries, every change is one committing sector write; design in [docs/vcfs2.md](docs/vcfs2.md)), exposed by `pebble fs`. `fs1.rs` is the v1 format, kept only for `fs upgrade` and tests.

**Snapshots** (`--save`/`--restore`): format starts `VCSNAP\0` with a version (currently 5); old versions are rejected. Changing what device/CPU state exists means bumping that version. Disk contents, pending input and sound queues are deliberately not included.

## Conventions worth knowing

- Deliberate differences from QEMU (fewer optional bits in `medeleg`/`mideleg`/`mie`/`mip`/counteren masks, `marchid`, no hypervisor, `mtimecmp` resets to "never") are skipped in the QEMU-comparison transcripts. A new CPU/CSR behaviour should match QEMU unless it's added to that list in the README.
- A trap to a handler at address 0 (unset `mtvec`/`stvec`) stops the run and reports the cause, by design.
- `legacy/` is the original machine (its own ISA, assembler, monitor, Forth, TUI) kept for reference. **It is not part of the Cargo build and not tested**; don't edit it to fix current behaviour. The project was previously named `vcomp` and some comments/docs (including `docs/vcfs2.md`, which refers to `examples/lib/fs.asm` meaning `legacy/examples/lib/fs.asm`) still use old names.
