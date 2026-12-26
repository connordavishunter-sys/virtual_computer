#!/bin/sh
# Build the user space for Pebble's Linux: BusyBox, CoreMark and mhz in a root file system, with LLVM only.
#   linux/userland.sh LINUX_SOURCE_DIR [OUT_DIR]
# There is no RISC-V C library or cross compiler to install: this builds musl with clang, adds the Linux
# headers from LINUX_SOURCE_DIR and the soft-float helpers from LLVM's compiler-rt, then BusyBox and CoreMark
# against them (rv64imac, static). It downloads the sources (checked against the hashes below) into OUT/dl.
# Result: OUT/rootfs.cpio. Run it with: pebble boot OUT/Image --initrd OUT/rootfs.cpio
# (build.sh runs this after it builds the kernel.)
set -e
src=$(realpath "${1:?usage: userland.sh LINUX_SOURCE_DIR [OUT_DIR]}")
here=$(cd "$(dirname "$0")" && pwd)
out=$(realpath -m "${2:-$here/out}")
dl=$out/dl
work=$out/userland
sys=$work/sysroot
rt=$work/rt
jobs=$(nproc)
mkdir -p "$dl" "$work"

MUSL=musl-1.2.5
MUSL_SHA=a9a118bbe84d8764da0ea0d28b3ab3fae8477fc7e4085d90102b8596fc7c75e4
BUSYBOX=busybox-1.37.0
BUSYBOX_SHA=3311dff32e746499f4df0d5df04d7eb396382d7e108bb9250e7b519b837043a4
COREMARK=coremark-1.01
COREMARK_SHA=99c5a6d63af85a281b4e4d6ccb522c446653c435dfec9455ad73ef9e71f28bde
LLVM_VERSION=$(clang --version | sed -n 's/.*clang version \([0-9][0-9.]*\).*/\1/p' | head -n 1)

fetch() { # fetch FILE SHA256 URL...
    f=$dl/$1 sum=$2
    shift 2
    if [ -f "$f" ] && echo "$sum  $f" | sha256sum -c - > /dev/null 2>&1; then return; fi
    for u in "$@"; do
        echo "downloading $u"
        if curl -fsSL --connect-timeout 15 --max-time 600 -o "$f.part" "$u" && echo "$sum  $f.part" | sha256sum -c - > /dev/null 2>&1; then
            mv "$f.part" "$f"
            return
        fi
        rm -f "$f.part"
    done
    echo "userland.sh: could not download $(basename "$f") with sha256 $sum" >&2
    exit 1
}
unpack() { # unpack ARCHIVE DIR: a fresh copy
    rm -rf "$work/$2"
    tar -C "$work" -xf "$dl/$1"
}
stamp() { [ -f "$work/.$1" ]; }
done_() { touch "$work/.$1"; }

export MUSL_SYS=$sys MUSL_RT=$rt
cc=$here/musl-clang

# ---- musl: the C library
if ! stamp musl; then
    fetch $MUSL.tar.gz $MUSL_SHA https://musl.libc.org/releases/$MUSL.tar.gz https://distfiles.alpinelinux.org/distfiles/v3.21/$MUSL.tar.gz
    unpack $MUSL.tar.gz $MUSL
    (
        cd "$work/$MUSL"
        CC="clang --target=riscv64-linux-musl -march=rv64imac -mabi=lp64 -mno-relax" AR=llvm-ar RANLIB=llvm-ranlib \
            ./configure --target=riscv64 --prefix="$sys" --disable-shared CFLAGS="-O2" > configure.log
        make -j"$jobs" > make.log
        make install > /dev/null
    )
    done_ musl
fi

# ---- the kernel's user-space headers go next to musl's (BusyBox includes <linux/...>)
if ! stamp headers; then
    make -C "$src" O="$work/kh" ARCH=riscv LLVM=1 headers_install INSTALL_HDR_PATH="$sys" > "$work/headers.log"
    done_ headers
fi

# ---- compiler-rt's builtins: __multf3 and friends (musl's printf formats long double, which is 128 bits
#      here and has no hardware), and the other helpers a soft-float, no-libgcc target needs
if ! stamp builtins; then
    rm -rf "$work/llvm-project" "$rt"
    mkdir -p "$rt"
    echo "downloading compiler-rt $LLVM_VERSION (the builtins directory only)"
    git clone -q --depth 1 --filter=blob:none --sparse --branch "llvmorg-$LLVM_VERSION" \
        https://github.com/llvm/llvm-project.git "$work/llvm-project" 2> /dev/null
    git -C "$work/llvm-project" sparse-checkout set compiler-rt/lib/builtins 2> /dev/null
    b=$work/llvm-project/compiler-rt/lib/builtins
    for f in "$b"/*.c "$b"/riscv/*.c; do
        n=$(basename "$f" .c)
        case $n in
        # x87 long double, Apple and emulated-TLS code, and runtime pieces nothing here uses
        *xf* | *xc3 | atomic | atomic_flag_* | apple_versioning | emutls | eprintf | enable_execute_stack | \
            gcc_personality_v0 | clear_cache | cpu_model | trampoline_setup | os_version_check | *_vfp*) continue ;;
        esac
        "$cc" -O2 -ffreestanding -I"$b" -c "$f" -o "$rt/$n.o"
    done
    for f in "$b"/riscv/*.S; do "$cc" -c "$f" -o "$rt/$(basename "$f" .S).o"; done
    llvm-ar rcs "$rt/libclang_rt.builtins-riscv64.a" "$rt"/*.o
    rm -f "$rt"/*.o
    done_ builtins
fi

# ---- BusyBox
if ! stamp busybox; then
    fetch $BUSYBOX.tar.bz2 $BUSYBOX_SHA https://busybox.net/downloads/$BUSYBOX.tar.bz2
    unpack $BUSYBOX.tar.bz2 $BUSYBOX
    (
        cd "$work/$BUSYBOX"
        make defconfig > /dev/null
        # apply busybox.fragment: replace each CONFIG_NAME, "n" meaning "is not set"
        sed -e '/^#/d; /^$/d' "$here/busybox.fragment" | while IFS= read -r kv; do
            k=${kv%%=*} v=${kv#*=}
            sed -i "/^CONFIG_$k=/d; /^# CONFIG_$k is not set/d" .config
            if [ "$v" = n ]; then echo "# CONFIG_$k is not set" >> .config; else echo "CONFIG_$k=$v" >> .config; fi
        done
        yes "" | make oldconfig > /dev/null 2>&1
        # -O2 instead of its default -Oz: it is the faster code we want to measure
        sed -i 's/cc-option,-Oz,\$(call cc-option,-Os,/cc-option,-O2,$(call cc-option,-Os,/' Makefile.flags
        make -j"$jobs" CC="$cc" HOSTCC=cc AR=llvm-ar STRIP=llvm-strip > build.log 2>&1 || { tail -30 build.log >&2; exit 1; }
        make busybox.links > /dev/null
        llvm-strip -o busybox.stripped busybox
    )
    done_ busybox
fi

# ---- CoreMark (the Linux port, with a 64-bit pointer type and the monotonic clock)
if ! stamp coremark; then
    fetch $COREMARK.tar.gz $COREMARK_SHA https://github.com/eembc/coremark/archive/refs/tags/v1.01.tar.gz
    unpack $COREMARK.tar.gz $COREMARK
    (
        cd "$work/$COREMARK"
        cp -r linux pebble
        sed -i 's/typedef ee_u32 ee_ptr_int;/typedef unsigned long ee_ptr_int;/' pebble/core_portme.h
        sed -i 's/CLOCK_REALTIME/CLOCK_MONOTONIC/' pebble/core_portme.c
        flags="-O2 -DPERFORMANCE_RUN=1 -DMULTITHREAD=1"
        "$cc" $flags -Wno-format -DFLAGS_STR="\"$flags\"" -DCOMPILER_VERSION="\"clang $LLVM_VERSION\"" -I. -Ipebble \
            core_list_join.c core_main.c core_matrix.c core_state.c core_util.c pebble/core_portme.c -o coremark.exe
        llvm-strip coremark.exe
    )
    done_ coremark
fi

# ---- mhz
"$cc" -O2 -Wall "$here/mhz.c" -o "$work/mhz"
llvm-strip "$work/mhz"

# ---- the root file system: BusyBox and its applets, our programs, /etc
gic=$src/usr/gen_init_cpio.c # (the kernel keeps it in scripts/ since 7.4)
[ -f "$gic" ] || gic=$src/scripts/gen_init_cpio.c
cc -O2 -o "$work/gen_init_cpio" "$gic"
bb=$work/$BUSYBOX
list=$out/rootfs.list
{
    for d in /bin /sbin /usr /usr/bin /usr/sbin /etc /etc/init.d /dev /proc /sys /tmp /run /root; do echo "dir $d 0755 0 0"; done
    echo "nod /dev/console 0600 0 0 c 5 1"
    echo "nod /dev/null 0666 0 0 c 1 3"
    echo "file /bin/busybox $bb/busybox.stripped 0755 0 0"
    while read -r l; do [ "$l" = /linuxrc ] || echo "slink $l /bin/busybox 0777 0 0"; done < "$bb/busybox.links"
    echo "slink /init /bin/busybox 0777 0 0"
    echo "file /bin/mhz $work/mhz 0755 0 0"
    echo "file /bin/coremark.exe $work/$COREMARK/coremark.exe 0755 0 0"
    echo "file /bin/bench $here/rootfs/bench 0755 0 0"
    echo "file /etc/inittab $here/rootfs/inittab 0644 0 0"
    echo "file /etc/init.d/rcS $here/rootfs/rcS 0755 0 0"
    echo "file /etc/profile $here/rootfs/profile 0644 0 0"
    echo "file /etc/motd $here/rootfs/motd 0644 0 0"
    echo "file /etc/passwd $here/rootfs/passwd 0644 0 0"
    echo "file /etc/group $here/rootfs/group 0644 0 0"
} > "$list"
"$work/gen_init_cpio" "$list" > "$out/rootfs.cpio"
ls -l "$out/rootfs.cpio"
