#!/bin/sh
# Build a RISC-V Linux kernel Image for Pebble and a tiny initramfs, with LLVM (clang, ld.lld).
#   linux/build.sh LINUX_SOURCE_DIR [OUT_DIR]
# The kernel is built out of tree (the source is not touched). Results: OUT/Image, OUT/initramfs.cpio (a
# tiny /init, which is what the test suite boots) and OUT/rootfs.cpio (BusyBox, CoreMark and mhz: userland.sh).
# Run them with: pebble boot OUT/Image --initrd OUT/initramfs.cpio
#            or: pebble boot OUT/Image --initrd OUT/rootfs.cpio
set -e
src=$(realpath "${1:?usage: build.sh LINUX_SOURCE_DIR [OUT_DIR]}")
here=$(cd "$(dirname "$0")" && pwd)
out=$(realpath -m "${2:-$here/out}")
mkdir -p "$out/k"
mk() { make -C "$src" O="$out/k" ARCH=riscv LLVM=1 -j"$(nproc)" "$@"; }
[ -f "$out/k/.config" ] || {
    mk tinyconfig
    "$src/scripts/config" --file "$out/k/.config" $(sed -n 's/^CONFIG_\([A-Z0-9_]*\)=y$/-e \1/p; s/^CONFIG_\([A-Z0-9_]*\)=n$/-d \1/p' "$here/config.fragment")
    mk olddefconfig
}
mk Image usr/
clang --target=riscv64 -march=rv64imac -mabi=lp64 -mcmodel=medany -ffreestanding -fno-pic -O1 \
    -nostdlib -static -fuse-ld=lld -Wl,--no-relax -Wl,-e,_start "$here/init.c" -o "$out/init"
cat > "$out/initramfs.list" <<LIST
dir /dev 0755 0 0
nod /dev/console 0600 0 0 c 5 1
dir /proc 0555 0 0
file /init $out/init 0755 0 0
LIST
"$out/k/usr/gen_init_cpio" "$out/initramfs.list" > "$out/initramfs.cpio"
cp "$out/k/arch/riscv/boot/Image" "$out/Image"
ls -l "$out/Image" "$out/initramfs.cpio"
"$here/userland.sh" "$src" "$out"
