# VCFS v2: design

Status: **built on the host**: `src/fs.rs`, `pebble fs` (tests: `tests/vcfs2.rs`, `tests/vcfs2_cli.rs`). The guest
library `examples/lib/fs.asm`, the monitor and the Forth's `INCLUDE` were built for the machine's first instruction set and now live in
`legacy/` (with `legacy/tests/fs.rs`), waiting to be ported to RISC-V; where this document says `examples/...`, read `legacy/examples/...`. The legacy
version 1 library stays as `src/fs1.rs`, only so that `upgrade` and the tests can read and make version 1 disks.
Revision 3: 32-bit FAT, on-disk `..`, `run` requires the executable flag, 31-character names (64-byte entries).

## Goals

| Want | How v2 gets it |
|---|---|
| Subdirectories | A directory is a file whose data is a list of entries; its first entry is `..`. The root grows like any other. |
| Growable files | Files are chains of sectors (FAT style), so they can append and fragment. |
| Crash safety | Every change is *commit by one sector write*. A crash can leak sectors or leave a stale `..`, but never corrupt a file; `fsck` repairs both. |
| Timestamps, metadata | 32-bit creation and modification times, flags (directory, executable, read-only). |

Non-goals: per-user permissions, links, journaling.

It must still be **small enough to write in the original machine's assembly** (the monitor's library), and the host
(`src/fs.rs`) and guest (`examples/lib/fs.asm`) must still build the same image byte for byte.

## Layout

Little-endian, 512-byte sectors. A *cluster* is one sector, and a cluster number is just the absolute
sector number, so there is no offset arithmetic.

```text
sector 0           superblock
sectors 1..=F      FAT: one u32 per sector of the disk (128 per FAT sector), F = ceil(total / 128)
sector F+1         root directory (first sector; it grows by chaining)
sectors F+2 ..     data
```

**Superblock** (sector 0):

| Offset | Size | |
|---|---|---|
| +0 | u64 | magic: `"VCFS"`, 0, 0, 0, **2** (the version byte) |
| +8 | u64 | total sectors the file system uses (at most the disk's size, at most 0xFFFF_FFFD) |
| +16 | u64 | F, FAT sectors |
| +24 | u64 | first sector of the root directory (`F + 1`) |
| +32 | | zeros |

**FAT entry** (u32, indexed by sector number):

| Value | Meaning |
|---|---|
| `0x00000000` | free |
| `0xFFFFFFFE` | reserved: superblock, FAT sectors, padding past the end of the disk |
| `0xFFFFFFFF` | end of chain |
| other | the next sector of the chain |

The FAT costs 4 bytes per 512-byte sector: 0.8% of the disk (a 64 KiB disk uses 1 sector, a 1 GiB disk 16 384).

**Directory entry** (64 bytes, 8 per sector):

| Offset | Size | |
|---|---|---|
| +0 | `[u8; 32]` | name, NUL-padded, and always NUL-terminated (so a name is at most 31 characters). First byte 0 = free slot. 1 to 31 characters of `A-Z a-z 0-9 . _ -`, starting with a letter or `_` (v1's rule, with a longer limit) |
| +32 | u32 | first sector of the data (0 = empty file) |
| +36 | u8 | flags: `1` directory, `2` executable, `4` read-only |
| +37 | `[u8; 3]` | reserved, 0 |
| +40 | u64 | size in bytes (0 for a directory: its chain is the truth) |
| +48 | u64 | modified, Unix seconds |
| +56 | u64 | created, Unix seconds |

Sizes and times are 64-bit because the machine's registers are: one `ld64` reads each, and nothing
wraps in 2106. (A file cannot exceed the disk, so the real size limit is about 2 TiB.)

**Slot 0 of every directory's first sector is `..`**: name `..`, flags `1`, first sector = the parent
directory (the root's `..` is the root itself), times 0. It is not a file: listings, name lookups,
free-slot searches and the "is it empty" test all skip it. No valid name can be `..`.

A directory's times are set when it is made and **not** updated when entries come and go, so a
change never has to write up the tree.

Free space is whatever the FAT says is `0`; there is no stored free count to keep consistent.

## Paths

`/` separates names. A path starting with `/` begins at the root; otherwise at the working directory.
`.` means the current directory, and `..` follows the on-disk `..` entry (at the root it stays at the root).
A path is at most 256 characters (eight 31-character names and their slashes). There is no limit on
how deep directories nest, but every walk up or down the tree stops after 64 steps and calls the disk
damaged, which is what makes a looping `..` chain harmless. (A hard depth limit would need a subtree
search on every directory move.) The monitor's 120-character input line is the tighter limit for what
you can type; `pwd` can print up to 256.

The **working directory is a sector number** (the directory's first sector), so renaming an ancestor
does not disturb it. `pwd` and the prompt are found by walking up with `..` and looking each directory
up by sector in its parent. The monitor does that walk before every command; if it fails (the directory
was deleted, or the disk changed under it) the working directory goes back to `/` with a message, so
a stale sector number is never trusted.

## Allocation

**The lowest free sectors, in order.** A file of N sectors gets the N lowest free sectors, chained in
ascending order, so a fresh disk gives contiguous files and a fragmented one still works. A new
directory entry takes the first free slot (never slot 0); a full directory grows by one sector (lowest
free, zeroed). Same inputs give the same image on host and guest.

The search scans the FAT from the start each time, so on a very large, nearly full disk the guest is
slow at allocating. That is accepted; there is deliberately no "next free" hint to keep consistent.

## Operations and why they are crash-safe

A sector write is atomic (the machine can only stop between disk commands). So each operation
is ordered as **prepare, then one committing sector write, then clean up**:

| Operation | Prepare (invisible if we stop here) | Commit (one write) | Clean up |
|---|---|---|---|
| **save** (create or replace) | allocate and link the new chain, write its data, grow the directory if needed | the directory sector holding the entry | free the old chain |
| **append** | write the data, allocate and link extra sectors | the directory sector with the new size | |
| **rm** | | clear the entry | free the chain |
| **mkdir** | allocate a sector holding just its `..`, mark it end of chain | the directory entry | |
| **rmdir** | check it is empty | clear the entry | free its chain |
| **rename** (same directory) | | rewrite the name in place | |
| **move** a file (across directories) | | write the new entry | clear the old entry |
| **move** a directory | check the target is not inside it (walk up from the target with `..`) | write the new entry | clear the old entry, then rewrite the moved directory's `..` |
| **chmod**, **touch** | | rewrite the entry | |

After a stop at any point, the file is **entirely the old version or entirely the new one**. What can
be left over:

- **Leaked sectors** (FAT entries in use that nothing reaches): harmless, found by `fsck`.
- **Slack** (a chain longer than `ceil(size / 512)`, after an interrupted append): harmless. Reads use
  `size`, and append continues at sector `size / 512` of the chain, reusing the slack before it extends.
- **A half-done move** (two entries naming the same data): `fsck` keeps the first one in tree order
  and removes the other, and says so. The data is identical, so nothing is lost.
- **A stale `..`** (a moved directory whose `..` still names the old parent): `fsck` rewrites it. Until
  then `cd ..` from it goes to the old parent, which still exists, so nothing breaks.

## fsck

Walks the tree from the root, marking every chain it reaches in a bitmap (one bit per sector). Reports
(and with `--fix` repairs):

| Finding | Fix |
|---|---|
| a sector in use that nothing reaches (leak) | free it |
| a chain longer than its size needs | trim it |
| two entries naming the same sector | drop the later one |
| a directory whose `..` is not its real parent | rewrite it |
| a chain that loops, leaves the disk, or runs through a reserved sector | drop the entry (the damage is reported, not hidden) |
| a chain shorter than its size | drop the entry |
| bad name, duplicate name in one directory, bad flags, a missing `..` | drop the entry (or rewrite `..`) |

The first four are things a crash can do by itself; the rest mean the disk was damaged some other way.

The bitmap needs `total / 8` bytes. The host has no limit. The monitor's `fsck` places it at `0x8000` (so it
overwrites a loaded program), followed by a queue of directories to read, and says so and stops if the disk is too big for the RAM it has (a 64 KiB demo disk needs 16 bytes;
a 1 GiB disk needs 256 KiB).

**What was built differently from the plan:** the guest `fsck` (`examples/lib/fsck.asm`) finds exactly the problems the host
finds (`tests/fs.rs` damages a disk sixteen ways and compares the counts) but **repairs nothing**; `fix` is the host's
`pebble fs check --fix`. The monitor says so when it finds a problem. Repairing in assembly would roughly double the code
for something the host does better, and the host can always be reached with the disk image.

## What changes in the programs

**Host (`pebble fs`):** `mkfs`, `ls [-l] [-R] [PATH]`, `put`, `get`, `rm`, `mkdir`, `mv`, `chmod`,
`df`, `check`, `check --fix`, and `upgrade OLD.img NEW.img` (v1 to v2, to a **new** image; never in
place). `put` of a `.asm` file still assembles it for `0x8000` and now marks it executable.

**Monitor:** `ls [-l] [PATH]`, `cat`, `save PATH ADDR LEN`, `append PATH ADDR LEN`, `rm`, `rmdir`, `mkdir`, `cd`,
`pwd`, `mv`, `chmod PATH +x|-x|+w|-w`, `df`, `fsck`, `clock`, `mkfs`, and `run PATH`. (`fsck` only checks; see "fsck".)

- **`run NAME` refuses a file without the executable flag** ("not executable: chmod +x NAME"), and
  refuses a directory. `run SECTOR [N]` (a raw sector, no file system involved) is unchanged.
- `save` makes a plain file; `chmod +x` makes it runnable. Files made by `fs put` of a `.asm` are already executable.
- `ls` does not count free space (that reads the whole FAT); `df` does.
- A v1 disk is recognised and gets a message pointing at `fs upgrade`, not a confusing "damaged".

**Guest library (`lib/fs.asm`):** still one status in `r1`, never prints; a new status `FSE_NOEXEC`.
It no longer keeps the whole directory in RAM (v1's `FS_DIR` copy goes away); it keeps one superblock,
one FAT sector, one directory sector and one scratch sector in the existing `0x7000..0x7bff` window,
and gives the monitor a `fs_readdir` iterator instead. Time comes from the `time` instruction, unless
the variable `fs_fixed_time` is nonzero, so tests can make identical images (the monitor's `clock SECONDS` sets it).

## Tests

1. Port `tests/fs.rs`: the host and the guest build **byte-identical** disks from the same script of operations, with a fixed clock.
2. **Crash sweep:** wrap `Storage` in a type that fails after the Nth write. For every N through every operation above (including moving a directory), run `check`: no finding other than leaks, slack, a half-done move and a stale `..`, and the file read back is the old content or the new content, never a mixture.
3. `fsck --fix` after the sweep leaves a clean disk with the same files.
4. Moving a directory into itself or into its own subtree is refused; `cd ..` and `pwd` agree after moves and renames; the working directory falls back to `/` when it is deleted.
5. `run` refuses a plain file and a directory, and runs one after `chmod +x`.
6. A disk filled to the last sector, a directory growing across sectors, a file growing by append across many fragments, deep paths of 31-character names, a disk past 65 536 sectors (where a 16-bit FAT would have failed), a 31-character name accepted and a 32-character one refused, and every other name edge case from v1.

## Decisions I made (say if you disagree)

1. **Slack is legal** rather than forcing an atomic append, because it keeps append at two writes.
2. **v1 is recognised, never converted in place**; one-way `upgrade` to a new image.
3. **A directory's times are not updated** when its contents change (no write cascades up the tree).
4. **The working directory is a sector number, re-validated by walking up before each command**; stale means back to `/`.
5. **Names are 31 characters** in 64-byte entries (8 per sector). A directory therefore spills into a second sector after 7 files instead of 15, which costs one extra sector read when scanning, nothing more.
6. **A replacement needs room for both copies.** Since the new data is written before the old is freed, `save` over a file on a nearly full disk fails with "disk is full" where v1 could rewrite in place. The old file is left untouched.
7. **Depth is not limited**, only the walk length (64) and the path length (256); see "Paths".
8. **`chmod` is for files**: a directory's flags are only `F_DIR`. `rm` removes files, `rmdir` empty directories.

## Build order

1. ~~`src/fs.rs` v2 plus unit tests and the crash sweep (the reference implementation).~~ Done: `tests/vcfs2.rs`. The sweep cuts the power after every disk write of every operation (replace, create, create that grows the directory, append to four kinds of file, rm, rmdir, mkdir, rename, chmod, touch, moving a file or a directory, replacing on a nearly full disk) and checks that `fsck` finds only what a crash can leave, that each file reads as exactly old or exactly new, and that `fsck --fix` leaves a clean disk that takes new files. Breaking the write order on purpose makes it fail.
2. ~~`pebble fs` subcommands and `upgrade`.~~ Done: `tests/vcfs2_cli.rs`.
3. ~~`examples/lib/fs.asm`, then the byte-for-byte test against the host.~~ Done: `tests/fs.rs` (the same script of operations on both sides, with a fixed clock, gives identical disks; also a 40 000-sector disk with several FAT sectors, a full disk, moves into full directories).
4. ~~Monitor commands and `ls -l` date printing; the Forth's `INCLUDE`.~~ Done, with a guest `fsck` that reports but does not repair.
5. ~~README, and the examples and tests that `run NAME` a file.~~ Done. The monitor grew to about 15 KB, so the scratch addresses that `tests/monitor.rs` used (0x2000-0x4000) moved up to 0x5000-0x6000.
