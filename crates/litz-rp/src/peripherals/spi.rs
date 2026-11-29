//! The PL022 SPI master: 4- to 16-bit frames, four clock modes and an 8-entry
//! receive FIFO.
//!
//! `SSPDR` writes enter the 8-entry transmit FIFO. The shifter takes the
//! oldest word and clocks it out one bit per `CPSDVSR × (1 + SCR)` peripheral
//! clocks, so `SSPSR.BSY` is high for the frame's duration, `TFE`/`TNF` report
//! the queue behind it, and a second `SSPDR` write queued behind the first
//! leaves on the next frame rather than the same instant. The answer enters
//! the receive FIFO when the last bit has been clocked.
//!
//! # Chip select
//!
//! On the RP2040 the PL022 is a plain master: the chip selects are GPIOs the
//! function-select mux routes to the block, not a field of a peripheral
//! register (there is no `SSPCR1` bit naming a select). The model therefore
//! always reports select 0 to the board, which is what a driver that raises
//! CS0 through SIO/IO_BANK0 does.
//!
//! # Loopback
//!
//! With `SSPCR1.LBM` set the block feeds the transmitted word straight back
//! into the receive FIFO instead of driving the pins, which is the loopback
//! mode the PL022 defines. The board is not called while loopback is on.

use std::collections::VecDeque;

use super::RegisterFile;

/// `(chip select, bytes out) -> bytes in`.
pub type SpiTransfer = Box<dyn FnMut(u8, &[u8]) -> Vec<u8>>;

/// Register offsets from the SPI base.
pub mod reg {
    pub const CR0: u32 = 0x00;
    pub const CR1: u32 = 0x04;
    pub const DR: u32 = 0x08;
    pub const SR: u32 = 0x0c;
    pub const CPSR: u32 = 0x10;
    pub const IMSC: u32 = 0x14;
    pub const RIS: u32 = 0x18;
    pub const MIS: u32 = 0x1c;
    pub const ICR: u32 = 0x20;
    pub const DMACR: u32 = 0x24;
}

/// `SSPCR0` bits.
pub mod cr0 {
    /// Data size select, minus one: 3 for 4 bits, 15 for 16 bits.
    pub const DSS_MASK: u32 = 0x0f;
    /// Frame format, `[5:4]`: `00` SPI, `01` TI synchronous serial,
    /// `10` Microwire, `11` reserved.
    pub const FRF_MASK: u32 = 0b11 << 4;
    pub const SPO: u32 = 1 << 6;
    pub const SPH: u32 = 1 << 7;
    /// Serial clock rate, bits `[15:8]`.
    pub const SCR_SHIFT: u32 = 8;
    pub const SCR_MASK: u32 = 0xff << SCR_SHIFT;
    pub const VALID: u32 = 0xffff;
}

/// `SSPCR1` bits.
pub mod cr1 {
    pub const LBM: u32 = 1 << 0;
    pub const SSE: u32 = 1 << 1;
    pub const MS: u32 = 1 << 2;
    pub const SOD: u32 = 1 << 3;
    pub const VALID: u32 = 0x0f;
}

/// `SSPSR` bits.
pub mod sr {
    pub const TFE: u32 = 1 << 0;
    pub const TNF: u32 = 1 << 1;
    pub const RNE: u32 = 1 << 2;
    pub const RFF: u32 = 1 << 3;
    pub const BSY: u32 = 1 << 4;
}

/// Interrupt bits shared by `SSPIMSC`, `SSPRIS` and `SSPMIS`.
pub mod irq {
    pub const ROR: u32 = 1 << 0;
    pub const RT: u32 = 1 << 1;
    pub const RX: u32 = 1 << 2;
    pub const TX: u32 = 1 << 3;
    pub const VALID: u32 = 0x0f;
}

/// The PL022 in the RP2040 has 8-entry transmit and receive FIFOs.
pub const FIFO_DEPTH: usize = 8;

/// The smallest divisor `CPSDVSR` accepts; the block requires an even value of
/// at least two.
const MIN_DIVISOR: u32 = 2;

/// The word the shifter is clocking out.
#[derive(Clone, Copy, Debug)]
struct Shifting {
    value: u16,
    /// Bits still to clock out.
    bits_left: u32,
}

pub struct Spi {
    regs: RegisterFile,
    /// The board's transfer, installed by the chip adapter.
    transfer: Option<SpiTransfer>,
    /// Words the guest wrote, waiting for the shifter.
    tx: VecDeque<u16>,
    /// The frame on the wire, if the block is busy.
    shifting: Option<Shifting>,
    /// Fractional bit clocks: system cycles × `clk_peri`.
    bit_acc: u64,
    /// Received words waiting for the guest, one per frame.
    rx: VecDeque<u16>,
    /// Sticky receive-overrun bit, cleared by `SSPICR.RORIC`.
    overrun: bool,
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
            .field("tx", &self.tx.len())
            .field("rx", &self.rx.len())
            .finish()
    }
}

impl Spi {
    pub fn new() -> Self {
        Spi {
            regs: RegisterFile::new(0x100 / 4),
            transfer: None,
            tx: VecDeque::new(),
            shifting: None,
            bit_acc: 0,
            rx: VecDeque::new(),
            overrun: false,
        }
    }

    pub fn set_transfer(&mut self, transfer: SpiTransfer) {
        self.transfer = Some(transfer);
    }

    /// Hand the installed callback back so a machine reset can reinstall it.
    pub fn take_transfer(&mut self) -> Option<SpiTransfer> {
        self.transfer.take()
    }

    fn enabled(&self) -> bool {
        self.regs.read(reg::CR1) & cr1::SSE != 0
    }

    fn loopback(&self) -> bool {
        self.regs.read(reg::CR1) & cr1::LBM != 0
    }

    /// Frame width in bits, 4 through 16.
    ///
    /// `DSS` is the width minus one; the datasheet marks 0 through 2 as
    /// unsupported, so a firmware that has not programmed a format yet still
    /// gets the minimum 4-bit frame rather than a one-bit one.
    fn data_bits(&self) -> u32 {
        ((self.regs.read(reg::CR0) & cr0::DSS_MASK) + 1).clamp(4, 16)
    }

    fn imsc(&self) -> u32 {
        self.regs.read(reg::IMSC) & irq::VALID
    }

    /// Peripheral clocks one bit occupies: `CPSDVSR × (1 + SCR)`.
    fn clocks_per_bit(&self) -> u32 {
        let divisor = (self.regs.read(reg::CPSR) & 0xff).max(MIN_DIVISOR);
        let rate = (self.regs.read(reg::CR0) & cr0::SCR_MASK) >> cr0::SCR_SHIFT;
        divisor * (1 + rate)
    }

    /// `SSPRIS`: the receive-overrun bit is sticky; the others follow the
    /// FIFOs and the shifter.
    fn ris(&self) -> u32 {
        let mut value = 0;
        if self.overrun {
            value |= irq::ROR;
        }
        if !self.rx.is_empty() {
            value |= irq::RX;
        }
        // The transmit interrupt is the FIFO's half-empty condition.
        if self.tx.len() < FIFO_DEPTH / 2 {
            value |= irq::TX;
        }
        value
    }

    /// Put the oldest queued word on the wire.
    fn start_next(&mut self) {
        if self.shifting.is_some() || !self.enabled() {
            return;
        }
        if let Some(value) = self.tx.pop_front() {
            self.shifting = Some(Shifting {
                value,
                bits_left: self.data_bits(),
            });
            self.bit_acc = 0;
        }
    }

    /// Clock out one bit. Returns `true` when that bit ended the frame.
    fn shift_bit(&mut self) -> bool {
        let Some(mut shifting) = self.shifting else {
            return false;
        };
        shifting.bits_left -= 1;
        if shifting.bits_left == 0 {
            self.shifting = None;
            self.complete_frame(shifting.value);
            true
        } else {
            self.shifting = Some(shifting);
            false
        }
    }

    /// Hand the finished frame to the board and queue the answer.
    fn complete_frame(&mut self, value: u16) {
        let bits = self.data_bits();
        let words = if bits <= 8 { 1 } else { 2 };
        let tx: Vec<u8> = if words == 1 {
            vec![value as u8]
        } else {
            // SPI shifts the most significant bit of the frame first, so a
            // 9- to 16-bit frame is two bytes, high byte first.
            vec![(value >> 8) as u8, value as u8]
        };
        let rx = if self.loopback() {
            tx.clone()
        } else if let Some(transfer) = self.transfer.as_mut() {
            transfer(0, &tx)
        } else {
            // Nothing on MISO: the line floats high.
            vec![0xff; words]
        };
        let frame = if words == 1 {
            u16::from(rx.first().copied().unwrap_or(0xff))
        } else {
            (u16::from(rx.first().copied().unwrap_or(0xff)) << 8)
                | u16::from(rx.get(1).copied().unwrap_or(0xff))
        };
        // Receive data is right-justified and only `DSS` bits are meaningful.
        let received = frame & ((1u32 << bits) - 1) as u16;
        if self.rx.len() < FIFO_DEPTH {
            self.rx.push_back(received);
        } else {
            // The overrun interrupt keeps the oldest word and reports the
            // frame that could not be stored.
            self.overrun = true;
        }
    }

    pub fn read(&mut self, off: u32) -> u32 {
        match off {
            reg::DR => u32::from(self.rx.pop_front().unwrap_or(0)),
            reg::SR => {
                let mut value = 0;
                if self.tx.is_empty() && self.shifting.is_none() {
                    value |= sr::TFE;
                }
                if self.tx.len() < FIFO_DEPTH {
                    value |= sr::TNF;
                }
                if !self.rx.is_empty() {
                    value |= sr::RNE;
                }
                if self.rx.len() >= FIFO_DEPTH {
                    value |= sr::RFF;
                }
                if self.shifting.is_some() {
                    value |= sr::BSY;
                }
                value
            }
            reg::RIS => self.ris(),
            reg::MIS => self.ris() & self.imsc(),
            // The clear registers read as zero.
            reg::ICR => 0,
            off => self.regs.read(off),
        }
    }

    pub fn write(&mut self, off: u32, value: u32) {
        match off {
            reg::CR0 => self.regs.write(reg::CR0, value & cr0::VALID),
            reg::CR1 => {
                self.regs.write(reg::CR1, value & cr1::VALID);
                // Enabling the block picks up a word that was written while
                // it was off.
                self.start_next();
            }
            reg::DR => {
                if self.enabled() && self.tx.len() < FIFO_DEPTH {
                    self.tx.push_back(value as u16);
                    self.start_next();
                }
            }
            reg::CPSR => self.regs.write(reg::CPSR, value & 0xff),
            reg::IMSC => self.regs.write(reg::IMSC, value & irq::VALID),
            // RORIC clears the overrun, RTIC the (unmodelled) timeout.
            reg::ICR => {
                if value & 1 != 0 {
                    self.overrun = false;
                }
            }
            reg::DMACR => self.regs.write(reg::DMACR, value & 0x03),
            // Status registers ignore writes.
            reg::SR | reg::RIS | reg::MIS => {}
            off => self.regs.write(off, value),
        }
    }

    /// Advance the shifter by `cycles` of the system clock.
    pub fn tick(&mut self, cycles: u64, sys_hz: u32, peri_hz: u32) {
        if self.shifting.is_none() {
            self.start_next();
        }
        let per_bit = u64::from(sys_hz.max(1)).saturating_mul(u64::from(self.clocks_per_bit()));
        let peri = u64::from(peri_hz.max(1));
        self.bit_acc = self.bit_acc.saturating_add(cycles.saturating_mul(peri));
        while self.shifting.is_some() && self.bit_acc >= per_bit {
            self.bit_acc -= per_bit;
            if self.shift_bit() {
                // The next queued word starts from the leftover cycles, so a
                // back-to-back pair keeps one clock rate.
                self.start_next();
            }
        }
    }

    pub fn irq(&self) -> bool {
        self.ris() & self.imsc() != 0
    }

    /// Whether the shifter is running, for a DMA trigger.
    pub fn busy(&self) -> bool {
        self.shifting.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    type TransferLog = Rc<RefCell<Vec<(u8, Vec<u8>)>>>;

    fn enabled() -> Spi {
        let mut spi = Spi::new();
        // DSS = 7: 8-bit frames, the width most drivers use.
        spi.write(reg::CR0, 7);
        spi.write(reg::CR1, cr1::SSE);
        spi
    }

    /// One bit per two system clocks: `clk_peri` equals `clk_sys` and
    /// `CPSDVSR` is the smallest legal value.
    fn tick(spi: &mut Spi, cycles: u64) {
        spi.tick(cycles, 1, 1);
    }

    #[test]
    fn a_data_write_transfers_and_the_answer_reads_back() {
        let mut spi = enabled();
        let seen: TransferLog = Rc::new(RefCell::new(Vec::new()));
        let sink = Rc::clone(&seen);
        spi.set_transfer(Box::new(move |chip_select, tx| {
            sink.borrow_mut().push((chip_select, tx.to_vec()));
            vec![0xa5]
        }));

        spi.write(reg::DR, 0x3c);
        assert!(seen.borrow().is_empty(), "the frame is still shifting");
        assert_ne!(spi.read(reg::SR) & sr::BSY, 0);
        assert_eq!(spi.read(reg::SR) & sr::TFE, 0, "a word is in the shifter");

        tick(&mut spi, 16);
        assert_eq!(*seen.borrow(), vec![(0, vec![0x3c])]);
        assert_eq!(spi.read(reg::DR), 0xa5);
        assert_eq!(spi.read(reg::SR) & sr::RNE, 0, "FIFO drained");
        assert_eq!(spi.read(reg::SR) & sr::BSY, 0, "the frame is done");
    }

    #[test]
    fn a_second_word_waits_for_the_first_frame() {
        let mut spi = enabled();
        let seen: TransferLog = Rc::new(RefCell::new(Vec::new()));
        let sink = Rc::clone(&seen);
        spi.set_transfer(Box::new(move |_, tx| {
            sink.borrow_mut().push((0, tx.to_vec()));
            vec![0]
        }));

        spi.write(reg::DR, 0x11);
        spi.write(reg::DR, 0x22);
        assert_eq!(spi.read(reg::SR) & sr::TNF, sr::TNF, "room for more");
        assert_eq!(spi.read(reg::SR) & sr::TFE, 0);

        tick(&mut spi, 16);
        assert_eq!(*seen.borrow(), vec![(0, vec![0x11])]);
        tick(&mut spi, 16);
        assert_eq!(*seen.borrow(), vec![(0, vec![0x11]), (0, vec![0x22])]);
        assert_ne!(spi.read(reg::SR) & sr::TFE, 0);
    }

    #[test]
    fn a_sixteen_bit_frame_uses_two_bytes() {
        let mut spi = enabled();
        let seen: Rc<RefCell<Vec<Vec<u8>>>> = Rc::new(RefCell::new(Vec::new()));
        let sink = Rc::clone(&seen);
        spi.set_transfer(Box::new(move |_, tx| {
            sink.borrow_mut().push(tx.to_vec());
            vec![0x12, 0x34]
        }));
        spi.write(reg::CR0, 15); // DSS = 15: 16 bits

        spi.write(reg::DR, 0xabcd);
        tick(&mut spi, 32);
        assert_eq!(*seen.borrow(), vec![vec![0xab, 0xcd]]);
        assert_eq!(spi.read(reg::DR), 0x1234);
    }

    #[test]
    fn the_divider_sets_the_frame_time() {
        let mut spi = enabled();
        spi.write(reg::DR, 0x01);
        // CPSDVSR 4 and SCR 1: eight clocks per bit, 64 for the frame.
        spi.write(reg::CPSR, 4);
        spi.write(reg::CR0, 7 | (1 << cr0::SCR_SHIFT));
        tick(&mut spi, 63);
        assert_ne!(spi.read(reg::SR) & sr::BSY, 0);
        tick(&mut spi, 1);
        assert_eq!(spi.read(reg::SR) & sr::BSY, 0);
        assert_ne!(spi.read(reg::SR) & sr::RNE, 0);
    }

    #[test]
    fn control_registers_read_back() {
        let mut spi = Spi::new();
        spi.write(reg::CPSR, 0x2a);
        assert_eq!(spi.read(reg::CPSR), 0x2a);

        let cr0 = (4 << cr0::SCR_SHIFT) | cr0::SPH | cr0::SPO | 7;
        spi.write(reg::CR0, cr0);
        assert_eq!(spi.read(reg::CR0), cr0);

        spi.write(reg::CR1, cr1::SSE | cr1::MS);
        assert_eq!(spi.read(reg::CR1), cr1::SSE | cr1::MS);
    }

    #[test]
    fn the_status_register_reports_an_empty_drained_block() {
        let mut spi = enabled();
        let status = spi.read(reg::SR);
        assert_ne!(status & sr::TFE, 0);
        assert_ne!(status & sr::TNF, 0);
        assert_eq!(status & sr::RNE, 0);
        assert_eq!(status & sr::BSY, 0, "nothing is shifting");
    }

    #[test]
    fn loopback_returns_the_transmitted_word() {
        let mut spi = Spi::new();
        spi.write(reg::CR0, 7);
        spi.write(reg::CR1, cr1::SSE | cr1::LBM);
        spi.write(reg::DR, 0x5a);
        tick(&mut spi, 16);
        assert_eq!(spi.read(reg::DR), 0x5a);
    }

    #[test]
    fn the_interrupt_mask_gates_the_line() {
        let mut spi = enabled();
        spi.set_transfer(Box::new(|_, _| vec![0x01]));
        spi.write(reg::DR, 0);
        tick(&mut spi, 16);
        assert!(!spi.irq());
        spi.write(reg::IMSC, irq::RX);
        assert!(spi.irq());
        assert_ne!(spi.read(reg::MIS) & irq::RX, 0);
        spi.read(reg::DR);
        assert!(!spi.irq());
    }
}
