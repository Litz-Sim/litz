//! SPI1: the STM32F0-shaped master.
//!
//! A write to `DATAR` with `SPE` and `MSTR` set hands one frame to the board's
//! `spi0` controller and queues the answer, so a firmware polling `RXNE` or
//! `BSY` sees the transfer finish. Frames are 8 or 16 bits (`DFF`), MSB first
//! unless `LSBFIRST` is set, in which case each byte is presented bit-reversed
//! so bit 0 of the data is the first bit on the wire and a 16-bit frame sends
//! its low byte first.
//!
//! With `CRCEN` set the controller accumulates a CRC over every transmitted
//! and received frame with the polynomial in `CRCPR` (CRC-16, MSB first, a
//! zero seed). `TXCRCR` and `RXCRCR` expose the two running values. Setting
//! `CRCNEXT` makes the next `DATAR` write send the transmit CRC instead of
//! data; the answer is compared against the receive CRC and `STATR.CRCERR`
//! latches a mismatch. `NSS` is software-controlled on this part, so the
//! model always presents chip select 0; a device wired to another select needs
//! the board's own select pin, which the SPI block cannot see.
//!
//! As with USART, `TXE` is a level but its interrupt is an event a `STATR`
//! read acknowledges, so an idle driver that leaves `TXEIE` set does not
//! interrupt on every instruction.

use std::collections::VecDeque;

use super::RegisterFile;

/// `(chip select, bytes out) -> bytes in`.
pub type SpiTransfer = Box<dyn FnMut(u8, &[u8]) -> Vec<u8>>;

pub mod reg {
    pub const CTLR1: u32 = 0x00;
    pub const CTLR2: u32 = 0x04;
    pub const STATR: u32 = 0x08;
    pub const DATAR: u32 = 0x0c;
    pub const CRCPR: u32 = 0x10;
    pub const RXCRCR: u32 = 0x14;
    pub const TXCRCR: u32 = 0x18;
    pub const I2SCFGR: u32 = 0x1c;
    pub const I2SPR: u32 = 0x20;
}

/// `CTLR1` bits.
pub mod ctlr1 {
    pub const CPHA: u32 = 1 << 0;
    pub const CPOL: u32 = 1 << 1;
    pub const MSTR: u32 = 1 << 2;
    pub const BR_SHIFT: u32 = 3;
    pub const SPE: u32 = 1 << 6;
    pub const LSBFIRST: u32 = 1 << 7;
    pub const SSI: u32 = 1 << 8;
    pub const SSM: u32 = 1 << 9;
    pub const RXONLY: u32 = 1 << 10;
    pub const DFF: u32 = 1 << 11;
    pub const CRCNEXT: u32 = 1 << 12;
    pub const CRCEN: u32 = 1 << 13;
}

/// `CTLR2` bits.
pub mod ctlr2 {
    pub const RXDMAEN: u32 = 1 << 0;
    pub const TXDMAEN: u32 = 1 << 1;
    pub const SSOE: u32 = 1 << 2;
    pub const ERRIE: u32 = 1 << 5;
    pub const RXNEIE: u32 = 1 << 6;
    pub const TXEIE: u32 = 1 << 7;
}

/// `STATR` bits.
pub mod statr {
    pub const RXNE: u32 = 1 << 0;
    pub const TXE: u32 = 1 << 1;
    pub const BSY: u32 = 1 << 3;
    pub const CRCERR: u32 = 1 << 4;
    pub const OVR: u32 = 1 << 6;
}

const FIFO_DEPTH: usize = 8;

pub struct Spi {
    regs: RegisterFile,
    transfer: Option<SpiTransfer>,
    rx: VecDeque<u16>,
    overrun: bool,
    txe_event: bool,
    tx_crc: u16,
    rx_crc: u16,
    crc_error: bool,
}

impl Default for Spi {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for Spi {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Spi")
            .field("transfer", &self.transfer.is_some())
            .field("rx", &self.rx.len())
            .finish()
    }
}

impl Spi {
    pub fn new() -> Self {
        Spi {
            regs: RegisterFile::new(0x100 / 4),
            transfer: None,
            rx: VecDeque::new(),
            overrun: false,
            txe_event: false,
            tx_crc: 0,
            rx_crc: 0,
            crc_error: false,
        }
    }

    pub fn set_transfer(&mut self, transfer: SpiTransfer) {
        self.transfer = Some(transfer);
    }

    pub fn take_transfer(&mut self) -> Option<SpiTransfer> {
        self.transfer.take()
    }

    fn enabled(&self) -> bool {
        self.regs.read(reg::CTLR1) & ctlr1::SPE != 0
    }

    fn master(&self) -> bool {
        self.regs.read(reg::CTLR1) & ctlr1::MSTR != 0
    }

    fn wide(&self) -> bool {
        self.regs.read(reg::CTLR1) & ctlr1::DFF != 0
    }

    /// The clock rate as a divisor of the APB2 clock (`BR` field).
    pub fn clock_divisor(&self) -> u32 {
        2u32 << ((self.regs.read(reg::CTLR1) >> ctlr1::BR_SHIFT) & 7)
    }

    fn transfer_word(&mut self, value: u16) {
        if !self.enabled() || !self.master() {
            return;
        }
        let wide = self.wide();
        let lsb_first = self.regs.read(reg::CTLR1) & ctlr1::LSBFIRST != 0;
        let control = self.regs.read(reg::CTLR1);
        let crc_enabled = control & ctlr1::CRCEN != 0;
        let send_crc = control & ctlr1::CRCNEXT != 0;
        let payload = if send_crc { self.tx_crc } else { value };

        let tx = frame_bytes(payload, wide, lsb_first);
        let answer = match self.transfer.as_mut() {
            Some(callback) => callback(0, &tx),
            None => vec![0xff; tx.len()],
        };
        let frame = words_from_bytes(&answer, wide, lsb_first);

        if crc_enabled {
            if send_crc {
                // The slave's CRC frame must match the CRC of what we have
                // received so far.
                if frame != self.rx_crc {
                    self.crc_error = true;
                }
            } else {
                let polynomial = self.regs.read(reg::CRCPR) as u16;
                self.tx_crc = crc_step(self.tx_crc, payload, wide, polynomial);
                self.rx_crc = crc_step(self.rx_crc, frame, wide, polynomial);
            }
        }
        if send_crc {
            // CRCNEXT is a one-shot command.
            self.regs.write(reg::CTLR1, control & !ctlr1::CRCNEXT);
        }

        if self.rx.len() >= FIFO_DEPTH {
            self.overrun = true;
        } else {
            self.rx.push_back(frame);
        }
        self.txe_event = true;
    }

    fn status(&self) -> u32 {
        let mut value = statr::TXE;
        if !self.rx.is_empty() {
            value |= statr::RXNE;
        }
        if self.overrun {
            value |= statr::OVR;
        }
        if self.crc_error {
            value |= statr::CRCERR;
        }
        // BSY is clear: a frame completes on the data-register write.
        value
    }

    pub fn read(&mut self, off: u32) -> u32 {
        match off {
            reg::DATAR => {
                let word = self.rx.pop_front().unwrap_or(0);
                self.regs.write(reg::DATAR, u32::from(word));
                u32::from(word)
            }
            reg::STATR => {
                let value = self.status();
                self.txe_event = false;
                value
            }
            reg::RXCRCR => u32::from(self.rx_crc),
            reg::TXCRCR => u32::from(self.tx_crc),
            off => self.regs.read(off),
        }
    }

    pub fn write(&mut self, off: u32, value: u32) {
        match off {
            reg::CTLR1 => {
                let was = self.enabled();
                let crc_was = self.regs.read(reg::CTLR1) & ctlr1::CRCEN != 0;
                self.regs.write(reg::CTLR1, value);
                if !was && self.enabled() {
                    self.txe_event = true;
                }
                // Disabling the controller, or arming CRC, clears both
                // accumulators, which is the hardware's reset condition.
                if (was && !self.enabled()) || (!crc_was && value & ctlr1::CRCEN != 0) {
                    self.tx_crc = 0;
                    self.rx_crc = 0;
                    self.crc_error = false;
                }
            }
            reg::CTLR2 => self.regs.write(reg::CTLR2, value),
            reg::DATAR => self.transfer_word(value as u16),
            reg::STATR => {
                // CRCERR is cleared by writing a zero to it.
                if value & statr::CRCERR == 0 {
                    self.crc_error = false;
                }
            }
            reg::CRCPR | reg::I2SCFGR | reg::I2SPR => self.regs.write(off, value),
            // Receive-CRC is read-only.
            _ => {}
        }
    }

    pub fn irq(&self) -> bool {
        let control = self.regs.read(reg::CTLR2);
        let status = self.status();
        (control & ctlr2::RXNEIE != 0 && status & statr::RXNE != 0)
            || (control & ctlr2::TXEIE != 0 && self.txe_event)
            || (control & ctlr2::ERRIE != 0 && status & (statr::OVR | statr::CRCERR) != 0)
    }

    pub fn tick(&mut self, _cycles: u64) {}
}

/// The bytes a frame puts on the wire, in transmission order.
///
/// With `LSBFIRST` each byte is bit-reversed so the first bit shifted out is
/// bit 0 of the data; a 16-bit frame then sends its low byte first.
fn frame_bytes(value: u16, wide: bool, lsb_first: bool) -> Vec<u8> {
    if wide {
        let high = (value >> 8) as u8;
        let low = value as u8;
        if lsb_first {
            vec![low.reverse_bits(), high.reverse_bits()]
        } else {
            vec![high, low]
        }
    } else {
        let byte = value as u8;
        vec![if lsb_first { byte.reverse_bits() } else { byte }]
    }
}

/// Reassemble the data word from the bytes a slave returned.
fn words_from_bytes(bytes: &[u8], wide: bool, lsb_first: bool) -> u16 {
    let first = bytes.first().copied().unwrap_or(0xff);
    if wide {
        let second = bytes.get(1).copied().unwrap_or(0xff);
        if lsb_first {
            u16::from(first.reverse_bits()) | (u16::from(second.reverse_bits()) << 8)
        } else {
            (u16::from(first) << 8) | u16::from(second)
        }
    } else if lsb_first {
        u16::from(first.reverse_bits())
    } else {
        u16::from(first)
    }
}

/// One step of the SPI CRC: CRC-16, MSB first, seeded by the running value.
fn crc_step(mut crc: u16, data: u16, wide: bool, polynomial: u16) -> u16 {
    if wide {
        crc ^= data;
        for _ in 0..16 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ polynomial
            } else {
                crc << 1
            };
        }
    } else {
        crc ^= (data & 0xff) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ polynomial
            } else {
                crc << 1
            };
        }
    }
    crc
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    fn enabled() -> Spi {
        let mut spi = Spi::new();
        spi.write(reg::CTLR1, ctlr1::SPE | ctlr1::MSTR);
        spi
    }

    #[test]
    fn a_frame_round_trips_through_the_transfer() {
        let mut spi = enabled();
        let seen: Rc<RefCell<Vec<Vec<u8>>>> = Rc::new(RefCell::new(Vec::new()));
        let sink = Rc::clone(&seen);
        spi.set_transfer(Box::new(move |_, tx| {
            sink.borrow_mut().push(tx.to_vec());
            vec![0xa5]
        }));
        spi.write(reg::DATAR, 0x3c);
        assert_eq!(*seen.borrow(), vec![vec![0x3c]]);
        assert_eq!(spi.read(reg::DATAR), 0xa5);
        assert_eq!(spi.read(reg::STATR) & statr::RXNE, 0);
    }

    #[test]
    fn a_sixteen_bit_frame_uses_two_bytes() {
        let mut spi = Spi::new();
        spi.write(reg::CTLR1, ctlr1::SPE | ctlr1::MSTR | ctlr1::DFF);
        spi.set_transfer(Box::new(|_, _| vec![0x12, 0x34]));
        spi.write(reg::DATAR, 0xabcd);
        assert_eq!(spi.read(reg::DATAR), 0x1234);
    }

    #[test]
    fn the_transmit_interrupt_is_an_event() {
        let mut spi = enabled();
        spi.write(reg::CTLR2, ctlr2::TXEIE);
        spi.write(reg::DATAR, 0);
        assert!(spi.irq());
        let _ = spi.read(reg::STATR);
        assert!(!spi.irq());
    }

    #[test]
    fn lsb_first_bit_reverses_each_byte() {
        let mut spi = Spi::new();
        spi.write(reg::CTLR1, ctlr1::SPE | ctlr1::MSTR | ctlr1::LSBFIRST);
        let seen: Rc<RefCell<Vec<Vec<u8>>>> = Rc::new(RefCell::new(Vec::new()));
        let sink = Rc::clone(&seen);
        spi.set_transfer(Box::new(move |_, tx| {
            sink.borrow_mut().push(tx.to_vec());
            vec![0x80] // the slave sends 0x01, LSB first
        }));
        spi.write(reg::DATAR, 0x01);
        assert_eq!(*seen.borrow(), vec![vec![0x80]], "bit 0 goes out first");
        assert_eq!(spi.read(reg::DATAR), 0x01, "the answer is un-reversed");
    }

    #[test]
    fn lsb_first_sends_the_low_byte_of_a_sixteen_bit_frame_first() {
        let mut spi = Spi::new();
        spi.write(
            reg::CTLR1,
            ctlr1::SPE | ctlr1::MSTR | ctlr1::DFF | ctlr1::LSBFIRST,
        );
        let seen: Rc<RefCell<Vec<Vec<u8>>>> = Rc::new(RefCell::new(Vec::new()));
        let sink = Rc::clone(&seen);
        spi.set_transfer(Box::new(move |_, tx| {
            sink.borrow_mut().push(tx.to_vec());
            vec![0x7f, 0x7f]
        }));
        spi.write(reg::DATAR, 0x00f0);
        assert_eq!(*seen.borrow(), vec![vec![0x0f, 0x00]]);
        assert_eq!(spi.read(reg::DATAR), 0xfefe);
    }

    #[test]
    fn the_crc_path_accumulates_the_transmit_and_receive_streams() {
        let mut spi = Spi::new();
        spi.write(reg::CTLR1, ctlr1::SPE | ctlr1::MSTR | ctlr1::CRCEN);
        // CRC-16/XMODEM: polynomial 0x1021, zero seed.
        spi.write(reg::CRCPR, 0x1021);
        spi.set_transfer(Box::new(|_, tx| vec![tx[0]]));
        for byte in b"123456789" {
            spi.write(reg::DATAR, u32::from(*byte));
            let _ = spi.read(reg::DATAR);
        }
        // The canonical check value for "123456789" is 0x31C3.
        assert_eq!(spi.read(reg::TXCRCR), 0x31C3);
        assert_eq!(spi.read(reg::RXCRCR), 0x31C3, "the slave echoed each byte");
    }

    #[test]
    fn a_mismatched_received_crc_sets_the_error_flag() {
        let mut spi = Spi::new();
        spi.write(reg::CTLR1, ctlr1::SPE | ctlr1::MSTR | ctlr1::CRCEN);
        spi.write(reg::CRCPR, 0x1021);
        spi.set_transfer(Box::new(|_, _| vec![0xff]));
        spi.write(reg::DATAR, u32::from(b'a'));
        let _ = spi.read(reg::DATAR);
        // Ask for the CRC frame; the slave answers 0x00, not the right CRC.
        spi.write(
            reg::CTLR1,
            ctlr1::SPE | ctlr1::MSTR | ctlr1::CRCEN | ctlr1::CRCNEXT,
        );
        spi.write(reg::DATAR, 0);
        assert_ne!(spi.read(reg::STATR) & statr::CRCERR, 0);
        // Reading status before the clear does not drop it; a zero write does.
        spi.write(reg::STATR, 0);
        assert_eq!(spi.read(reg::STATR) & statr::CRCERR, 0);
    }
}
