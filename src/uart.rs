//! A 16550-style UART (what Linux and OpenSBI call `ns16550a`): the machine's serial console.
//!
//! It sits at [`UART_BASE`] with the usual eight byte-wide registers, like QEMU's `virt` machine,
//! so firmware and kernels find the console where they look for it. Writing the transmit register
//! prints a byte on the console; the keyboard's input arrives at the receive register. There is no
//! baud rate to wait for, so the transmitter is always ready and a byte is out the moment it is
//! written, and the FIFOs are one byte deep (the keyboard thread is the real queue).
//!
//! | Offset | Read | Write |
//! |---|---|---|
//! | 0 | receive byte (`DLL` when `LCR.DLAB`) | transmit byte |
//! | 1 | interrupt enable (`DLM` when `DLAB`) | same |
//! | 2 | interrupt identification | FIFO control |
//! | 3 | line control | same |
//! | 4 | modem control | same |
//! | 5 | line status | (ignored) |
//! | 6 | modem status | (ignored) |
//! | 7 | scratch | same |

use crate::bus::Keyboard;
use std::io::{self, Write};

/// Interrupt enable: a received byte is waiting.
pub const IER_RX: u8 = 1;
/// Interrupt enable: the transmitter is ready for a byte.
pub const IER_TX: u8 = 2;
/// Line control: the divisor latch (registers 0 and 1 become the baud divisor).
pub const LCR_DLAB: u8 = 0x80;
/// Line status: a received byte is waiting.
pub const LSR_DR: u8 = 0x01;
/// Line status: the transmit holding register is empty.
pub const LSR_THRE: u8 = 0x20;
/// Line status: the transmitter is idle.
pub const LSR_TEMT: u8 = 0x40;

/// What a reset leaves in the modem status: carrier detect, data set ready and clear to send.
const MSR_IDLE: u8 = 0xB0;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Uart {
    pub ier: u8,
    pub fcr: u8,
    pub lcr: u8,
    pub mcr: u8,
    pub scr: u8,
    pub dll: u8,
    pub dlm: u8,
    /// The transmitter-ready interrupt is waiting to be acknowledged.
    pub tx_pending: bool,
}

impl Uart {
    fn dlab(&self) -> bool {
        self.lcr & LCR_DLAB != 0
    }

    /// Read register `reg` (0 to 7). Reading the receive register takes the next key.
    pub fn read(&mut self, reg: u64, kbd: &mut Keyboard, out: &mut dyn Write) -> u8 {
        match reg & 7 {
            0 if self.dlab() => self.dll,
            0 => kbd.take_byte().unwrap_or(0),
            1 if self.dlab() => self.dlm,
            1 => self.ier,
            2 => self.iir(kbd),
            3 => self.lcr,
            4 => self.mcr,
            5 => {
                kbd.poll();
                let mut s = LSR_THRE | LSR_TEMT;
                if kbd.has_byte() {
                    s |= LSR_DR;
                } else {
                    // nothing waiting: show any pending prompt, and let the input thread run
                    let _ = out.flush();
                    std::thread::yield_now();
                }
                s
            }
            6 => MSR_IDLE,
            _ => self.scr,
        }
    }

    /// Write register `reg` (0 to 7). Writing the transmit register prints the byte.
    pub fn write(&mut self, reg: u64, v: u8, kbd: &mut Keyboard, out: &mut dyn Write) -> io::Result<()> {
        match reg & 7 {
            0 if self.dlab() => self.dll = v,
            0 => {
                let r = out.write_all(&[v]);
                // sent at once: the transmitter is ready for the next byte again
                self.tx_pending = true;
                return r;
            }
            1 if self.dlab() => self.dlm = v,
            1 => {
                let v = v & 0x0F;
                if v & IER_TX != 0 && self.ier & IER_TX == 0 {
                    self.tx_pending = true; // enabling it with the transmitter idle raises it
                }
                if v & IER_TX == 0 {
                    self.tx_pending = false;
                }
                self.ier = v;
                if v & IER_RX != 0 {
                    kbd.poll(); // start reading input
                }
            }
            2 => {
                self.fcr = v & 0x01;
                if v & 0x02 != 0 {
                    let _ = kbd.take_byte(); // clear the receive FIFO
                }
            }
            3 => self.lcr = v,
            4 => self.mcr = v & 0x1F,
            7 => self.scr = v,
            _ => {}
        }
        Ok(())
    }

    /// The interrupt identification register. Reading it acknowledges a transmitter interrupt.
    fn iir(&mut self, kbd: &mut Keyboard) -> u8 {
        kbd.poll();
        let fifo = if self.fcr & 1 != 0 { 0xC0 } else { 0 };
        if self.ier & IER_RX != 0 && kbd.has_byte() {
            return fifo | 0x04;
        }
        if self.ier & IER_TX != 0 && self.tx_pending {
            self.tx_pending = false;
            return fifo | 0x02;
        }
        fifo | 0x01
    }

    /// Is the interrupt line high? (As the keyboard was last polled.)
    pub fn irq_line(&self, kbd: &Keyboard) -> bool {
        (self.ier & IER_RX != 0 && kbd.has_byte()) || (self.ier & IER_TX != 0 && self.tx_pending)
    }

    /// Does the guest want to hear about received bytes (so input must be read ahead)?
    pub fn wants_input(&self) -> bool {
        self.ier & IER_RX != 0
    }

    /// The registers as numbers, for a snapshot.
    pub fn to_words(&self) -> [u64; 8] {
        [self.ier, self.fcr, self.lcr, self.mcr, self.scr, self.dll, self.dlm, self.tx_pending as u8].map(|b| b as u64)
    }

    pub fn from_words(w: [u64; 8]) -> Uart {
        Uart { ier: w[0] as u8, fcr: w[1] as u8, lcr: w[2] as u8, mcr: w[3] as u8, scr: w[4] as u8, dll: w[5] as u8, dlm: w[6] as u8, tx_pending: w[7] != 0 }
    }
}
