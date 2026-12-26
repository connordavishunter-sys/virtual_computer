//! Device trees: a writer for the flattened format (what `dtc` produces and kernels read), and the
//! description of Pebble's machine that firmware and Linux are given.
//!
//! The machine is described the way QEMU's `virt` machine describes itself, which is what
//! OpenSBI's generic platform and the RISC-V kernel already know how to read: one hart with its
//! interrupt controller, the CLINT and PLIC, an `ns16550a` serial port, a `sifive,test0` device
//! for power-off, and the RAM. Pebble's own devices (disk, display, sound) are not described:
//! nothing in a kernel drives them yet.

use crate::platform::*;

const MAGIC: u32 = 0xd00d_feed;
const BEGIN_NODE: u32 = 1;
const END_NODE: u32 = 2;
const PROP: u32 = 3;
const END: u32 = 9;

/// A device tree being written. Nodes nest with [`Fdt::begin`] and [`Fdt::end`]; the root node is
/// begun with the empty name.
#[derive(Default)]
pub struct Fdt {
    structure: Vec<u8>,
    strings: Vec<u8>,
    depth: usize,
}

fn pad4(v: &mut Vec<u8>) {
    while v.len() % 4 != 0 {
        v.push(0);
    }
}

impl Fdt {
    pub fn new() -> Fdt {
        Fdt::default()
    }

    fn word(&mut self, w: u32) {
        self.structure.extend_from_slice(&w.to_be_bytes());
    }

    /// Open a node. `name` is `"soc"` or `"serial@10000000"`.
    pub fn begin(&mut self, name: &str) {
        self.word(BEGIN_NODE);
        self.structure.extend_from_slice(name.as_bytes());
        self.structure.push(0);
        pad4(&mut self.structure);
        self.depth += 1;
    }

    pub fn end(&mut self) {
        assert!(self.depth > 0, "end() without begin()");
        self.word(END_NODE);
        self.depth -= 1;
    }

    /// The offset of `name` in the strings block, adding it if it is new.
    fn string(&mut self, name: &str) -> u32 {
        let want = [name.as_bytes(), &[0]].concat();
        let mut i = 0;
        while i < self.strings.len() {
            let end = i + self.strings[i..].iter().position(|&b| b == 0).unwrap() + 1;
            if self.strings[i..end] == want[..] {
                return i as u32;
            }
            i = end;
        }
        self.strings.extend_from_slice(&want);
        i as u32
    }

    pub fn prop(&mut self, name: &str, data: &[u8]) {
        let off = self.string(name);
        self.word(PROP);
        self.word(data.len() as u32);
        self.word(off);
        self.structure.extend_from_slice(data);
        pad4(&mut self.structure);
    }

    /// A property with no value (`interrupt-controller;`).
    pub fn flag(&mut self, name: &str) {
        self.prop(name, &[]);
    }

    pub fn u32(&mut self, name: &str, v: u32) {
        self.prop(name, &v.to_be_bytes());
    }

    pub fn u64(&mut self, name: &str, v: u64) {
        self.prop(name, &v.to_be_bytes());
    }

    /// A list of 32-bit cells.
    pub fn cells(&mut self, name: &str, cells: &[u32]) {
        let data: Vec<u8> = cells.iter().flat_map(|c| c.to_be_bytes()).collect();
        self.prop(name, &data);
    }

    pub fn str(&mut self, name: &str, v: &str) {
        self.strs(name, &[v]);
    }

    /// A list of strings (`compatible = "a", "b";`).
    pub fn strs(&mut self, name: &str, v: &[&str]) {
        let mut data = Vec::new();
        for s in v {
            data.extend_from_slice(s.as_bytes());
            data.push(0);
        }
        self.prop(name, &data);
    }

    /// A `reg` for a device on a bus with two address and two size cells.
    pub fn reg64(&mut self, name: &str, addr: u64, size: u64) {
        self.cells(name, &[(addr >> 32) as u32, addr as u32, (size >> 32) as u32, size as u32]);
    }

    /// The finished blob, for the boot hart `boot_cpu`.
    pub fn finish(mut self, boot_cpu: u32) -> Vec<u8> {
        assert_eq!(self.depth, 0, "a node was left open");
        self.word(END);
        const HEADER: usize = 40;
        const RSVMAP: usize = 16; // one empty entry ends the list
        let (off_struct, off_strings) = (HEADER + RSVMAP, HEADER + RSVMAP + self.structure.len());
        let total = off_strings + self.strings.len();
        let mut b = Vec::with_capacity(total);
        for w in [MAGIC, total as u32, off_struct as u32, off_strings as u32, HEADER as u32, 17, 16, boot_cpu, self.strings.len() as u32, self.structure.len() as u32] {
            b.extend_from_slice(&w.to_be_bytes());
        }
        b.extend_from_slice(&[0; RSVMAP]);
        b.extend_from_slice(&self.structure);
        b.extend_from_slice(&self.strings);
        b
    }
}

/// What the machine's device tree depends on.
#[derive(Clone, Debug, Default)]
pub struct DtbConfig {
    /// Bytes of RAM, from `RAM_BASE`.
    pub ram: u64,
    /// The kernel's command line.
    pub bootargs: String,
    /// Where the initial RAM disk is: `(start, end)`.
    pub initrd: Option<(u64, u64)>,
}

/// Interrupt controller phandles.
const INTC: u32 = 1;
const PLIC: u32 = 2;
const TEST: u32 = 3;

/// The device tree of the machine, as a blob.
pub fn machine_dtb(c: &DtbConfig) -> Vec<u8> {
    let mut f = Fdt::new();
    f.begin("");
    f.u32("#address-cells", 2);
    f.u32("#size-cells", 2);
    f.str("model", "pebble,virt");
    f.strs("compatible", &["pebble,virt", "riscv-virtio"]);

    f.begin("chosen");
    f.str("bootargs", &c.bootargs);
    f.str("stdout-path", &format!("/soc/serial@{UART_BASE:x}"));
    if let Some((start, end)) = c.initrd {
        f.u64("linux,initrd-start", start);
        f.u64("linux,initrd-end", end);
    }
    f.end();

    f.begin(&format!("memory@{RAM_BASE:x}"));
    f.str("device_type", "memory");
    f.reg64("reg", RAM_BASE, c.ram);
    f.end();

    f.begin("cpus");
    f.u32("#address-cells", 1);
    f.u32("#size-cells", 0);
    f.u32("timebase-frequency", TIMEBASE_HZ as u32);
    f.begin("cpu@0");
    f.str("device_type", "cpu");
    f.u32("reg", 0);
    f.str("status", "okay");
    f.str("compatible", "riscv");
    f.str("riscv,isa", "rv64imac_zicsr_zifencei");
    f.str("riscv,isa-base", "rv64i");
    f.strs("riscv,isa-extensions", &["i", "m", "a", "c", "zicsr", "zifencei"]);
    f.str("mmu-type", "riscv,sv39");
    f.begin("interrupt-controller");
    f.u32("#interrupt-cells", 1);
    f.flag("interrupt-controller");
    f.str("compatible", "riscv,cpu-intc");
    f.u32("phandle", INTC);
    f.end();
    f.end();
    f.end();

    f.begin("soc");
    f.u32("#address-cells", 2);
    f.u32("#size-cells", 2);
    f.str("compatible", "simple-bus");
    f.flag("ranges");

    f.begin(&format!("test@{TEST_BASE:x}"));
    f.strs("compatible", &["sifive,test1", "sifive,test0", "syscon"]);
    f.reg64("reg", TEST_BASE, TEST_SIZE);
    f.u32("phandle", TEST);
    f.end();

    f.begin(&format!("clint@{CLINT_BASE:x}"));
    f.strs("compatible", &["sifive,clint0", "riscv,clint0"]);
    f.cells("interrupts-extended", &[INTC, 3, INTC, 7]); // machine software, machine timer
    f.reg64("reg", CLINT_BASE, CLINT_SIZE);
    f.end();

    f.begin(&format!("plic@{PLIC_BASE:x}"));
    f.strs("compatible", &["sifive,plic-1.0.0", "riscv,plic0"]);
    f.u32("#interrupt-cells", 1);
    f.u32("#address-cells", 0);
    f.flag("interrupt-controller");
    f.cells("interrupts-extended", &[INTC, 11, INTC, 9]); // context 0: machine external, context 1: supervisor external
    f.reg64("reg", PLIC_BASE, 0x60_0000);
    f.u32("riscv,ndev", 31);
    f.u32("phandle", PLIC);
    f.end();

    f.begin(&format!("serial@{UART_BASE:x}"));
    f.str("compatible", "ns16550a");
    f.reg64("reg", UART_BASE, UART_SIZE);
    f.u32("clock-frequency", 3_686_400);
    f.u32("interrupt-parent", PLIC);
    f.u32("interrupts", IRQ_UART);
    f.end();

    f.begin(&format!("virtio_mmio@{VIRTIO_BASE:x}"));
    f.str("compatible", "virtio,mmio");
    f.reg64("reg", VIRTIO_BASE, VIRTIO_SIZE);
    f.u32("interrupt-parent", PLIC);
    f.u32("interrupts", IRQ_VIRTIO);
    f.end();

    f.end(); // soc

    // power off by writing the "pass" code to the test device (rebooting is not possible)
    f.begin("poweroff");
    f.str("compatible", "syscon-poweroff");
    f.u32("regmap", TEST);
    f.u32("offset", 0);
    f.u32("value", TEST_PASS as u32);
    f.end();
    f.end(); // root
    f.finish(0)
}

/// A minimal reader, enough to check a blob and to find what is in it (for tests and `pebble dtb`).
pub fn check(blob: &[u8]) -> Result<(), String> {
    let word = |o: usize| -> Result<u32, String> {
        blob.get(o..o + 4).map(|b| u32::from_be_bytes(b.try_into().unwrap())).ok_or_else(|| "the device tree is truncated".to_string())
    };
    if word(0)? != MAGIC {
        return Err("not a device tree (bad magic)".to_string());
    }
    if word(4)? as usize != blob.len() {
        return Err("the device tree's size field disagrees with its length".to_string());
    }
    Ok(())
}
