//! A USART: the byte-oriented serial port.
//!
//! # Time on the wire
//!
//! A byte occupies a frame: one start bit, the data bits `UCSZ` selects, an
//! optional parity bit and one or two stop bits. One bit lasts
//! `(U2X ? 8 : 16) * (UBRR + 1)` CPU clocks, the datasheet's baud divider, so
//! a frame is that many clocks times its bit count. The transmitter has the
//! data register and a shift register: writing `UDR` when the register is
//! empty moves the byte into the shifter at once, `UDRE` says whether the
//! register is free, and `TXC` rises when the last frame has left and nothing
//! is waiting. A received byte spends the same frame time in the receiver
//! before it reaches the receive queue, where `RXC` reports it.
//!
//! # The console
//!
//! The host pushes bytes with [`crate::machine::Machine::write_console`] and
//! drains what firmware wrote with [`crate::machine::Machine::take_console`].
//! A byte written to `UDR` reaches the console buffer when its frame has been
//! clocked out, not when firmware wrote the register, so a test that reads the
//! console must let the frame time pass.

use std::collections::VecDeque;

/// `UCSR0A` bit positions.
pub const RXC0: u8 = 0x80;
pub const TXC0: u8 = 0x40;
pub const UDRE0: u8 = 0x20;

/// USART state: the control registers, the shift registers and the console
/// buffer.
#[derive(Default)]
pub struct Usart0 {
    /// Shadow of the writable bits of `UCSR0A` (framing-error bits and the
    /// like), plus the transmit-complete flag.
    shadow_a: u8,
    pub ucsr_b: u8,
    pub ucsr_c: u8,
    pub ubrr_l: u8,
    pub ubrr_h: u8,
    /// The byte in the transmit data register, waiting for the shifter.
    tx_buffer: Option<u8>,
    /// The frame being clocked out and the clocks it still needs.
    tx_shift: Option<(u8, u32)>,
    /// The frame being clocked in and the clocks it still needs.
    rx_shift: Option<(u8, u32)>,
    /// Bytes the host has queued but the receiver has not started yet.
    rx_waiting: VecDeque<u8>,
    receive: VecDeque<u8>,
    transmit: Vec<u8>,
}

const RECEIVE_CAPACITY: usize = 4096;

impl Usart0 {
    /// CPU clocks one bit lasts: `(U2X ? 8 : 16) * (UBRR + 1)`.
    fn bit_cycles(&self) -> u32 {
        let divider = if self.shadow_a & 0x02 != 0 { 8 } else { 16 };
        let ubrr = (u32::from(self.ubrr_h) << 8) | u32::from(self.ubrr_l);
        divider * (ubrr + 1)
    }

    /// Bits in one frame: start, data, parity and stop.
    fn frame_bits(&self) -> u32 {
        let data = match (self.ucsr_c >> 1) & 0x03 {
            0 => 5,
            1 => 6,
            2 => 7,
            _ => 8,
        };
        let parity = if self.ucsr_c & 0x30 != 0 { 1 } else { 0 };
        let stop = if self.ucsr_c & 0x08 != 0 { 2 } else { 1 };
        1 + data + parity + stop
    }

    /// CPU clocks one frame occupies.
    fn frame_cycles(&self) -> u32 {
        self.bit_cycles().saturating_mul(self.frame_bits()).max(1)
    }

    /// `UCSR0A`: `RXC0` follows the receive queue, `UDRE0` says the data
    /// register is free and `TXC0` is the stored transmit-complete flag.
    pub(crate) fn status(&self) -> u8 {
        let rx = if self.receive.is_empty() { 0 } else { RXC0 };
        let udre = if self.tx_buffer.is_none() { UDRE0 } else { 0 };
        (self.shadow_a & 0x5f) | rx | udre
    }

    /// Write `UCSR0A`. Bits 4:0 are storage; writing a one to `TXC0` clears
    /// it, as the datasheet specifies.
    pub(crate) fn write_status(&mut self, value: u8) {
        // TXC0 is write-one-to-clear; the low five bits are storage.
        let txc = self.shadow_a & TXC0 & !value;
        self.shadow_a = txc | (value & 0x1f);
    }

    /// A byte started arriving on the pin. It reaches the receive queue after
    /// its frame time, and a burst of host bytes arrives back to back.
    pub(crate) fn receive_byte(&mut self, value: u8) {
        if self.rx_shift.is_none() {
            self.rx_shift = Some((value, self.frame_cycles()));
        } else if self.rx_waiting.len() + self.receive.len() < RECEIVE_CAPACITY {
            self.rx_waiting.push_back(value);
        }
    }

    pub(crate) fn read_data(&mut self) -> u8 {
        self.receive.pop_front().unwrap_or(0)
    }

    pub(crate) fn write_data(&mut self, value: u8) {
        if self.tx_buffer.is_none() && self.tx_shift.is_none() {
            // The transmitter is idle: the byte goes straight to the shifter.
            self.tx_shift = Some((value, self.frame_cycles()));
        } else if self.tx_buffer.is_none() {
            self.tx_buffer = Some(value);
        } else {
            // The data register is full; hardware would overwrite it and
            // report a data overrun. Keep the newest byte.
            self.tx_buffer = Some(value);
        }
    }

    /// Clock the transmitter and receiver by `cycles` CPU clocks.
    pub(crate) fn advance(&mut self, cycles: u64) {
        let mut left = cycles;
        loop {
            let Some((byte, remaining)) = self.tx_shift else {
                break;
            };
            if left >= u64::from(remaining) {
                left -= u64::from(remaining);
                self.transmit.push(byte);
                match self.tx_buffer.take() {
                    Some(next) => self.tx_shift = Some((next, self.frame_cycles())),
                    None => {
                        self.tx_shift = None;
                        self.shadow_a |= TXC0;
                    }
                }
            } else {
                self.tx_shift = Some((byte, remaining - left as u32));
                break;
            }
        }
        let mut left = cycles;
        loop {
            let Some((byte, remaining)) = self.rx_shift else {
                break;
            };
            if left >= u64::from(remaining) {
                left -= u64::from(remaining);
                self.receive.push_back(byte);
                self.rx_shift = self
                    .rx_waiting
                    .pop_front()
                    .map(|next| (next, self.frame_cycles()));
            } else {
                self.rx_shift = Some((byte, remaining - left as u32));
                break;
            }
        }
    }

    /// Bytes the firmware has written, drained.
    pub fn take(&mut self) -> Vec<u8> {
        core::mem::take(&mut self.transmit)
    }

    /// Bytes waiting for the firmware, without consuming them.
    pub fn pending(&self) -> usize {
        self.receive.len()
    }

    /// `RXC0`: a received byte is waiting.
    pub fn rxc(&self) -> bool {
        !self.receive.is_empty()
    }

    /// `TXC0`: the last written byte completed.
    pub fn txc(&self) -> bool {
        self.shadow_a & TXC0 != 0
    }

    /// `UDRE0`: the transmit data register is empty.
    pub fn udre(&self) -> bool {
        self.tx_buffer.is_none()
    }

    /// Receive-complete interrupt enabled (`RXCIE0`).
    pub fn rx_interrupt_enabled(&self) -> bool {
        self.ucsr_b & 0x80 != 0
    }

    /// Data-register-empty interrupt enabled (`UDRIE0`).
    pub fn udre_interrupt_enabled(&self) -> bool {
        self.ucsr_b & 0x20 != 0
    }

    /// Transmit-complete interrupt enabled (`TXCIE0`).
    pub fn tx_interrupt_enabled(&self) -> bool {
        self.ucsr_b & 0x40 != 0
    }

    pub(crate) fn acknowledge_tx(&mut self) {
        self.shadow_a &= !TXC0;
    }

    /// Whether a byte could still complete while the core sleeps.
    pub(crate) fn can_wake(&self) -> bool {
        (self.rx_interrupt_enabled() && (self.rx_shift.is_some() || self.rxc()))
            || (self.udre_interrupt_enabled() && self.udre())
            || (self.tx_interrupt_enabled() && (self.tx_shift.is_some() || self.txc()))
    }
}
