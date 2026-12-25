#!/bin/sh
# Build every test program in this directory into bin/NAME.elf, which runs on pebble and on QEMU's
# virt machine alike. Needs clang and lld. The results are committed, so the tests run
# without them.
set -e
cd "$(dirname "$0")"
mkdir -p bin
CFLAGS="--target=riscv64 -march=rv64ima -mabi=lp64 -mcmodel=medany -ffreestanding -fno-pic -O1 -nostdlib -static -fuse-ld=lld -Wl,-T,link.ld -Wl,--no-relax -Wall -Wno-unused-function -Wno-unused-label"
for src in [a-z]*.c; do
    case "$src" in rt.c) continue ;; esac
    name="${src%.c}"
    clang $CFLAGS "$src" rt.c rt.S -o "bin/$name.elf"
done
