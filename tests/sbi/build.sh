#!/bin/sh
# Build payload.elf: a supervisor-mode program that OpenSBI starts. It runs on pebble and on
# QEMU's virt machine alike. Needs clang and lld. The result is committed, so the tests run
# without them.
set -e
cd "$(dirname "$0")"
mkdir -p bin
clang --target=riscv64 -march=rv64imac -mabi=lp64 -mcmodel=medany -ffreestanding -fno-pic -O1 \
    -nostdlib -static -fuse-ld=lld -Wl,-T,link.ld -Wl,--no-relax -Wall payload.c -o bin/payload.elf
