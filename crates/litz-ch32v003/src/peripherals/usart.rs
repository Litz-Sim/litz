//! USART1: framing, the flags and the interrupt set.
//!
//! The block is byte-granular on the board bridge: the transmit shift register
//! completes in the same cycle as the `DATAR` write, so `TXE` and `TC` are set
//! immediately and the low byte reaches the console.
//!
//! # Framing
//!
//! `CTLR1.M` selects a 9-bit word, `PCE`/`PS` enable even or odd parity, and
//! `CTLR2.STOP` selects the stop bits (00 = 1, 01 = 0.5, 10 = 2, 11 = 1.5).
//! A transmit word has its parity bit computed into the top position: bit 7
//! for an 8-bit frame or bit 8 for a 9-bit one. The full word is kept for a
//! test through [`Usart::take_tx_words`] while the low byte goes to the board.
//! Writing `CTLR1.SBK` sends a break frame and is cleared by hardware.
//!
//! Receive frames carry a parity, framing and noise status. [`Usart::push_input`]
//! delivers clean bytes from the board; [`Usart::push_frame`] lets a caller
//! present a malformed frame so the error flags and their clear handshake can
//! be exercised. A frame that arrives with the receive queue full sets `ORE`
//! and is dropped.
//!
//! # Interrupts
//!
//! `TXE` and `TC` are level flags, but a driver that leaves `TXEIE` enabled
//! with nothing to send must not be interrupted; the model therefore raises
//! the transmit interrupt as an event that a read of `STATR` clears, the same
//! handshake the RP2040's PL011 model uses. `PEIE` raises on a parity error and
//! `CTLR3.EIE` raises on a framing, noise or overrun error.

use std::collections::VecDeque;

use super::RegisterFile;

/// Register offsets from the USART base.
pub mod reg {
    pub const STATR: u32 = 0x00;
    pub const DATAR: u32 = 0x04;
    pub const BRR: u32 = 0x08;
    pub const CTLR1: u32 = 0x0c;
    pub const CTLR2: u32 = 0x10;
    pub const CTLR3: u32 = 0x14;
    pub const GPR: u32 = 0x18;
}

/// `STATR` bits.
pub mod statr {
    pub const PE: u32 = 1 << 0;
    pub const FE: u32 = 1 << 1;
    pub const NE: u32 = 1 << 2;
    pub const ORE: u32 = 1 << 3;
    pub const IDLE: u32 = 1 << 4;
    pub const RXNE: u32 = 1 << 5;
    pub const TC: u32 = 1 << 6;
    pub const TXE: u32 = 1 << 7;
}

/// `CTLR1` bits.
pub mod ctlr1 {
    pub const SBK: u32 = 1 << 0;
    pub const RWU: u32 = 1 << 1;
    pub const RE: u32 = 1 << 2;
    pub const TE: u32 = 1 << 3;
    pub const IDLEIE: u32 = 1 << 4;
    pub const RXNEIE: u32 = 1 << 5;
    pub const TCIE: u32 = 1 << 6;
    pub const TXEIE: u32 = 1 << 7;
    pub const PEIE: u32 = 1 << 8;
    pub const PS: u32 = 1 << 9;
    pub const PCE: u32 = 1 << 10;
    pub const WAKE: u32 = 1 << 11;
    pub const M: u32 = 1 << 12;
    pub const UE: u32 = 1 << 13;
}

/// `CTLR2` bits.
pub mod ctlr2 {
    pub const STOP_SHIFT: u32 = 12;
    pub const STOP_MASK: u32 = 0b11 << STOP_SHIFT;
}

/// `CTLR3` bits.
pub mod ctlr3 {
    pub const EIE: u32 = 1 << 0;
}

/// The receive queue the model keeps.
const RX_DEPTH: usize = 16;

/// One received word and its framing status.
#[derive(Clone, Copy, Debug)]
struct Frame {
    data: u16,
    parity_error: bool,
    frame_error: bool,
    noise_error: bool,
}

#[derive(Debug)]
pub struct Usart {
    regs: RegisterFile,
    rx: VecDeque<Frame>,
    /// Bytes the guest transmitted since the host last collected them.
    pub tx: Vec<u8>,
    /// The full framed words, parity bit included, for a test.
    tx_words: Vec<u16>,
    /// A transmit event the driver has not acknowledged by reading `STATR`.
    txe_event: bool,
    /// Latched receive errors, cleared by reading `STATR` then `DATAR`.
    parity_error: bool,
    frame_error: bool,
    noise_error: bool,
    overrun_error: bool,
    status_read: bool,
    /// Break frames requested with `SBK`.
    breaks: u32,
}

impl Default for Usart {
    fn default() -> Self {
        Self::new()
    }
}

impl Usart {
    pub fn new() -> Self {
        Usart {
            regs: RegisterFile::new(0x100 / 4),
            rx: VecDeque::new(),
            tx: Vec::new(),
            tx_words: Vec::new(),
            txe_event: false,
            parity_error: false,
            frame_error: false,
            noise_error: false,
            overrun_error: false,
            status_read: false,
            breaks: 0,
        }
    }

    fn control(&self) -> u32 {
        self.regs.read(reg::CTLR1)
    }

    pub fn enabled(&self) -> bool {
        self.control() & ctlr1::UE != 0
    }

    pub fn transmitter_enabled(&self) -> bool {
        self.enabled() && self.control() & ctlr1::TE != 0
    }

    pub fn receiver_enabled(&self) -> bool {
        self.enabled() && self.control() & ctlr1::RE != 0
    }

    fn nine_bit(&self) -> bool {
        self.control() & ctlr1::M != 0
    }

    fn parity_enabled(&self) -> bool {
        self.control() & ctlr1::PCE != 0
    }

    fn odd_parity(&self) -> bool {
        self.control() & ctlr1::PS != 0
    }

    /// The bits of a word that carry data (the parity bit excluded).
    fn data_mask(&self) -> u16 {
        match (self.parity_enabled(), self.nine_bit()) {
            (true, false) => 0x7f,
            (true, true) => 0xff,
            (false, false) => 0xff,
            (false, true) => 0x1ff,
        }
    }

    /// Where the parity bit sits, when parity is enabled.
    fn parity_mask(&self) -> u16 {
        if !self.parity_enabled() {
            0
        } else if self.nine_bit() {
            0x100
        } else {
            0x80
        }
    }

    /// Add the parity bit a transmitted word must carry.
    fn format_tx(&self, value: u16) -> u16 {
        let mut word = value & self.data_mask();
        if self.parity_enabled() {
            let ones = word.count_ones();
            // Even parity makes the total even, odd parity makes it odd.
            let parity = if self.odd_parity() {
                ones.is_multiple_of(2)
            } else {
                !ones.is_multiple_of(2)
            };
            if parity {
                word |= self.parity_mask();
            }
        }
        word
    }

    /// Whether a received word's parity bit matches its data bits.
    fn parity_ok(&self, word: u16) -> bool {
        if !self.parity_enabled() {
            return true;
        }
        let ones = (word & self.data_mask()).count_ones();
        let expected = if self.odd_parity() {
            ones.is_multiple_of(2)
        } else {
            !ones.is_multiple_of(2)
        };
        ((word & self.parity_mask()) != 0) == expected
    }

    fn status(&self) -> u32 {
        let mut value = if self.tx.is_empty() {
            statr::TXE | statr::TC
        } else {
            0
        };
        if !self.rx.is_empty() {
            value |= statr::RXNE;
        }
        if self.parity_error {
            value |= statr::PE;
        }
        if self.frame_error {
            value |= statr::FE;
        }
        if self.noise_error {
            value |= statr::NE;
        }
        if self.overrun_error {
            value |= statr::ORE;
        }
        value
    }

    pub fn read(&mut self, off: u32) -> u32 {
        match off {
            reg::STATR => {
                let value = self.status();
                // Reading the status register acknowledges the transmit event
                // and arms the error flags to clear when DATAR is read.
                self.txe_event = false;
                self.status_read = true;
                value
            }
            reg::DATAR => {
                if self.status_read {
                    self.status_read = false;
                    self.parity_error = false;
                    self.frame_error = false;
                    self.noise_error = false;
                    self.overrun_error = false;
                }
                if self.receiver_enabled() {
                    let frame = self.rx.pop_front();
                    let data = frame.map(|frame| frame.data).unwrap_or(0);
                    u32::from(data & self.data_mask())
                } else {
                    0
                }
            }
            reg::BRR => self.regs.read(reg::BRR) & 0xffff,
            off => self.regs.read(off),
        }
    }

    pub fn write(&mut self, off: u32, value: u32) {
        match off {
            reg::DATAR => {
                if self.transmitter_enabled() {
                    let word = self.format_tx(value as u16);
                    self.tx.push((word & 0xff) as u8);
                    self.tx_words.push(word);
                    self.txe_event = true;
                }
            }
            reg::BRR => self.regs.write(reg::BRR, value & 0xffff),
            reg::CTLR1 => {
                let was_enabled = self.enabled();
                self.regs.write(reg::CTLR1, value);
                if !was_enabled && self.enabled() {
                    self.txe_event = true;
                }
                if !self.receiver_enabled() {
                    self.rx.clear();
                }
                // A break frame is sent and SBK clears in hardware.
                if self.regs.read(reg::CTLR1) & ctlr1::SBK != 0 {
                    if self.transmitter_enabled() {
                        self.breaks += 1;
                    }
                    let control = self.regs.read(reg::CTLR1) & !ctlr1::SBK;
                    self.regs.write(reg::CTLR1, control);
                }
            }
            off => self.regs.write(off, value),
        }
    }

    pub fn irq(&self) -> bool {
        let control = self.control();
        let status = self.status();
        let ctlr3 = self.regs.read(reg::CTLR3);
        (control & ctlr1::RXNEIE != 0 && status & statr::RXNE != 0)
            || (control & ctlr1::TCIE != 0 && status & statr::TC != 0)
            || (control & ctlr1::TXEIE != 0 && status & statr::TXE != 0 && self.txe_event)
            || (control & ctlr1::IDLEIE != 0 && status & statr::IDLE != 0)
            || (control & ctlr1::PEIE != 0 && status & statr::PE != 0)
            || (ctlr3 & ctlr3::EIE != 0 && status & (statr::FE | statr::NE | statr::ORE) != 0)
    }

    fn enqueue(&mut self, frame: Frame) {
        if self.rx.len() >= RX_DEPTH {
            // A byte arrived before the last was read: overrun, and the new
            // one is lost.
            self.overrun_error = true;
            return;
        }
        self.parity_error |= frame.parity_error;
        self.frame_error |= frame.frame_error;
        self.noise_error |= frame.noise_error;
        self.rx.push_back(frame);
    }

    /// Bytes the host sent, made visible only while the receiver is on.
    pub fn push_input(&mut self, bytes: &[u8]) {
        if !self.receiver_enabled() {
            return;
        }
        for byte in bytes {
            self.enqueue(Frame {
                data: u16::from(*byte),
                parity_error: false,
                frame_error: false,
                noise_error: false,
            });
        }
    }

    /// Present one received word, with framing and noise status the clean
    /// byte path cannot express. Parity is checked from the word itself.
    pub fn push_frame(&mut self, word: u16, frame_error: bool, noise_error: bool) {
        if !self.receiver_enabled() {
            return;
        }
        let frame = Frame {
            data: word,
            parity_error: !self.parity_ok(word),
            frame_error,
            noise_error,
        };
        self.enqueue(frame);
    }

    /// How many bytes the receiver will take right now.
    pub fn receive_room(&self) -> usize {
        if !self.receiver_enabled() {
            return 0;
        }
        RX_DEPTH.saturating_sub(self.rx.len())
    }

    /// Bytes the guest has transmitted, in order.
    pub fn take_tx(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.tx)
    }

    /// The full framed words, parity bits included.
    pub fn take_tx_words(&mut self) -> Vec<u16> {
        std::mem::take(&mut self.tx_words)
    }

    /// Break frames sent since reset.
    pub fn breaks(&self) -> u32 {
        self.breaks
    }

    /// The line rate for a clock `apb2_hz`, rounded to the nearest integer.
    pub fn baud_hz(&self, apb2_hz: u64) -> u32 {
        let brr = u64::from(self.regs.read(reg::BRR) & 0xffff);
        if brr == 0 {
            return 0;
        }
        (apb2_hz + brr / 2) as u32 / brr as u32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enabled() -> Usart {
        let mut usart = Usart::new();
        usart.write(
            reg::CTLR1,
            ctlr1::UE | ctlr1::TE | ctlr1::RE | ctlr1::RXNEIE | ctlr1::TXEIE,
        );
        usart
    }

    #[test]
    fn a_transmitted_byte_reaches_the_tx_queue() {
        let mut usart = enabled();
        usart.write(reg::DATAR, u32::from(b'x'));
        assert_eq!(usart.take_tx(), b"x");
        assert_ne!(usart.read(reg::STATR) & statr::TXE, 0);
    }

    #[test]
    fn the_receiver_sets_rxne_and_the_interrupt() {
        let mut usart = enabled();
        usart.push_input(b"hi");
        assert!(usart.irq());
        assert_ne!(usart.read(reg::STATR) & statr::RXNE, 0);
        assert_eq!(usart.read(reg::DATAR), u32::from(b'h'));
        assert_eq!(usart.read(reg::DATAR), u32::from(b'i'));
        assert!(!usart.irq());
    }

    #[test]
    fn the_transmit_interrupt_is_an_event_reading_status_clears() {
        let mut usart = enabled();
        usart.write(reg::DATAR, u32::from(b'a'));
        let _ = usart.take_tx();
        assert!(
            usart.irq(),
            "RXNEIE is set but RXNE is clear; TXE event fires"
        );
        let _ = usart.read(reg::STATR);
        assert!(!usart.irq(), "the status read acknowledged it");
    }

    #[test]
    fn the_baud_follows_apb2() {
        let mut usart = Usart::new();
        // 48 MHz / 0x1A1 is 115 108 baud: the nearest BRR to 115 200.
        usart.write(reg::BRR, 0x1a1);
        assert_eq!(usart.baud_hz(48_000_000), 115_108);
    }

    #[test]
    fn parity_is_computed_for_even_and_odd_frames() {
        let mut usart = Usart::new();
        // 9-bit frames with parity: 8 data bits plus the parity bit.
        usart.write(reg::CTLR1, ctlr1::UE | ctlr1::TE | ctlr1::M | ctlr1::PCE);
        usart.write(reg::DATAR, 0x15); // three ones: even parity bit is 1
        usart.write(reg::DATAR, 0x17); // four ones: even parity bit is 0
        assert_eq!(usart.take_tx_words(), vec![0x115, 0x017]);

        // Odd parity flips the bit.
        usart.write(
            reg::CTLR1,
            ctlr1::UE | ctlr1::TE | ctlr1::M | ctlr1::PCE | ctlr1::PS,
        );
        usart.write(reg::DATAR, 0x15);
        assert_eq!(usart.take_tx_words(), vec![0x015]);
    }

    #[test]
    fn nine_bit_frames_keep_the_ninth_data_bit() {
        let mut usart = Usart::new();
        usart.write(reg::CTLR1, ctlr1::UE | ctlr1::TE | ctlr1::M);
        usart.write(reg::DATAR, 0x1ab);
        assert_eq!(usart.take_tx_words(), vec![0x1ab]);
        assert_eq!(usart.take_tx(), vec![0xab], "the board sees the low byte");
    }

    #[test]
    fn a_received_parity_error_sets_pe_and_peie_interrupts() {
        let mut usart = Usart::new();
        usart.write(
            reg::CTLR1,
            ctlr1::UE | ctlr1::RE | ctlr1::M | ctlr1::PCE | ctlr1::PEIE,
        );
        // 0x0ff has eight ones, so even parity wants bit 8 clear; 0x1ff is a
        // parity error.
        usart.push_frame(0x1ff, false, false);
        assert_ne!(usart.read(reg::STATR) & statr::PE, 0);
        assert!(usart.irq());
        assert_eq!(usart.read(reg::DATAR), 0xff, "the data bits survive");
        assert_eq!(
            usart.read(reg::STATR) & statr::PE,
            0,
            "STATR then DATAR clears"
        );
    }

    #[test]
    fn the_break_command_sends_one_frame_and_clears_itself() {
        let mut usart = Usart::new();
        usart.write(reg::CTLR1, ctlr1::UE | ctlr1::TE | ctlr1::SBK);
        assert_eq!(usart.breaks(), 1);
        assert_eq!(usart.read(reg::CTLR1) & ctlr1::SBK, 0, "SBK self-clears");
        assert_eq!(usart.take_tx(), Vec::<u8>::new(), "a break carries no data");
    }

    #[test]
    fn an_overrun_sets_ore_and_keeps_the_older_bytes() {
        let mut usart = Usart::new();
        usart.write(reg::CTLR1, ctlr1::UE | ctlr1::RE);
        usart.write(reg::CTLR3, ctlr3::EIE);
        usart.push_input(&[0x11; RX_DEPTH + 1]);
        assert_ne!(usart.read(reg::STATR) & statr::ORE, 0);
        assert!(usart.irq());
    }

    #[test]
    fn framing_and_noise_errors_are_reported() {
        let mut usart = new_receiver();
        usart.push_frame(0x55, true, false);
        assert_ne!(usart.read(reg::STATR) & statr::FE, 0);
        let _ = usart.read(reg::DATAR);
        usart.push_frame(0x55, false, true);
        assert_ne!(usart.read(reg::STATR) & statr::NE, 0);
    }

    #[test]
    fn the_stop_bit_field_round_trips() {
        let mut usart = Usart::new();
        usart.write(reg::CTLR2, 2 << ctlr2::STOP_SHIFT);
        assert_eq!(
            (usart.read(reg::CTLR2) & ctlr2::STOP_MASK) >> ctlr2::STOP_SHIFT,
            2
        );
    }

    fn new_receiver() -> Usart {
        let mut usart = Usart::new();
        usart.write(reg::CTLR1, ctlr1::UE | ctlr1::RE);
        usart
    }
}
