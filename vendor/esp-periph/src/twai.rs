//! SJA1000-style TWAI (CAN 2.0A/B) controller shared by the ESP32 family.
//!
//! The register map is the same on the classic ESP32, C3, C6 and S3
//! (`components/soc/{esp32,esp32c3,esp32c6,esp32s3}/register/soc/twai_struct.h`): every
//! register is a byte in the low bits of a 32-bit word. The model adds a deterministic CAN FD
//! payload window and error-confinement counters on top, both extensions documented on
//! [`Twai`] and [`TwaiFrame`].
use crate::device::{Device, WriteEffect};
use crate::regram::RegRam;
use std::collections::VecDeque;

/// Maximum number of data bytes in a CAN 2.0A/B frame.
pub const CAN_MAX_DATA: usize = 8;
/// Encoded size of a classic frame on the board callback wire: flags, id, length, 8 data
/// bytes, little-endian, fixed.
pub const CAN_FRAME_BYTES: usize = 14;

/// TWAI register offsets, confirmed against ESP-IDF v5.5
/// `components/soc/esp32s3/register/soc/twai_struct.h` (the classic ESP32 header has the
/// same map). Every register is a byte in the low bits of a 32-bit word: MODE 0x00,
/// CMD 0x04, STATUS 0x08, INT_RAW 0x0c, INT_ENA 0x10, BUS_TIMING_0 0x18,
/// BUS_TIMING_1 0x1c, ALC 0x2c, ECC 0x30, EWL 0x34, RX_ERR 0x38, TX_ERR 0x3c, the
/// 13-byte TX/RX buffer at 0x40..0x70, RX_MESSAGE_COUNTER 0x74 and CLOCK_DIVIDER 0x7c.
/// BUS_TIMING_0 is 16 bits (13-bit BRP + 2-bit SJW); the other byte registers are 8 bits.
///
/// (The offsets in the task brief for ALC/ECC/RX_ERR/TX_ERR — 0x14/0x20/0x24/0x28 — do
/// not match either chip's header; ALC is at 0x2c and the counters at 0x38/0x3c.)
pub const TWAI_STATUS_RBS: u32 = 1 << 0; // receive buffer status: a frame is visible
pub const TWAI_STATUS_DOS: u32 = 1 << 1; // data overrun
pub const TWAI_STATUS_TBS: u32 = 1 << 2; // transmit buffer status: 1 = free
pub const TWAI_STATUS_TCS: u32 = 1 << 3; // transmission complete
pub const TWAI_STATUS_RS: u32 = 1 << 4; // receive status
pub const TWAI_STATUS_TS: u32 = 1 << 5; // transmit status
pub const TWAI_STATUS_ES: u32 = 1 << 6; // error status
pub const TWAI_STATUS_BS: u32 = 1 << 7; // bus status (bus-off)

pub const TWAI_INT_RI: u32 = 1 << 0; // receive interrupt
pub const TWAI_INT_TI: u32 = 1 << 1; // transmit interrupt
pub const TWAI_INT_EI: u32 = 1 << 2;
pub const TWAI_INT_DOI: u32 = 1 << 3;
pub const TWAI_INT_EPI: u32 = 1 << 5;
pub const TWAI_INT_ALI: u32 = 1 << 6;
pub const TWAI_INT_BEI: u32 = 1 << 7;

pub const TWAI_CMD_TR: u32 = 1 << 0; // transmission request
pub const TWAI_CMD_AT: u32 = 1 << 1; // abort / single-shot modifier
pub const TWAI_CMD_RRB: u32 = 1 << 2; // release receive buffer
pub const TWAI_CMD_CDO: u32 = 1 << 3; // clear data overrun
pub const TWAI_CMD_SRR: u32 = 1 << 4; // self reception request

pub const TWAI_MODE_RM: u32 = 1 << 0; // reset mode
pub const TWAI_MODE_LOM: u32 = 1 << 1; // listen only
pub const TWAI_MODE_STM: u32 = 1 << 2; // self test / loopback
pub const TWAI_MODE_AFM: u32 = 1 << 3; // single acceptance filter

/// Emulated CAN FD payload window: one byte per 32-bit register at 0x80 + 4*i. The classic
/// S3 buffer is thirteen bytes, so the model puts an FD payload here and keeps 0x78 as its
/// control byte. Both registers are otherwise unmodelled (`RegRam`), so firmware written
/// against the classic map is unaffected.
pub const TWAI_FD_DATA_BASE: u32 = 0x80;
/// Emulated FD control: bit 0 = FD frame, bit 1 = bit-rate switch (BRS).
pub const TWAI_FD_CTRL: u32 = 0x78;
/// Maximum CAN FD payload bytes.
pub const TWAI_FD_MAX_DATA: usize = 64;

/// Error-counter thresholds (ISO 11898-1). The registers are the classic 8-bit counters but
/// the model keeps them wide so a test can cross 256 with repeated arbitration losses.
pub const TWAI_ERROR_PASSIVE: u32 = 128;
pub const TWAI_BUS_OFF: u32 = 256;

/// The kind of frame in a [`TwaiFrame`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TwaiFrameKind {
    Classic,
    Fd { bit_rate_switch: bool },
    Remote,
    Error,
}

/// A frame as the TWAI controller sees it, including CAN FD payloads. The board callback
/// wire type (`esp_soc::board::CanFrame`) stays classic; [`TwaiFrame::encode_wire`] extends
/// it with a documented tail only when the frame is FD or an error frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TwaiFrame {
    pub kind: TwaiFrameKind,
    pub id: u32,
    pub extended: bool,
    pub len: u8,
    pub data: [u8; TWAI_FD_MAX_DATA],
}

impl TwaiFrame {
    pub fn classic(id: u32, extended: bool, remote: bool, len: u8, data: &[u8]) -> Self {
        let kind = if remote {
            TwaiFrameKind::Remote
        } else {
            TwaiFrameKind::Classic
        };
        let mut frame = TwaiFrame {
            kind,
            id,
            extended,
            len,
            data: [0; TWAI_FD_MAX_DATA],
        };
        let n = (frame.len as usize).min(data.len()).min(TWAI_FD_MAX_DATA);
        frame.data[..n].copy_from_slice(&data[..n]);
        frame.normalized()
    }

    pub fn fd(id: u32, extended: bool, bit_rate_switch: bool, data: &[u8]) -> Self {
        let mut frame = TwaiFrame {
            kind: TwaiFrameKind::Fd { bit_rate_switch },
            id,
            extended,
            len: data.len().min(TWAI_FD_MAX_DATA) as u8,
            data: [0; TWAI_FD_MAX_DATA],
        };
        let n = frame.len as usize;
        frame.data[..n].copy_from_slice(&data[..n]);
        frame.normalized()
    }

    pub fn error() -> Self {
        TwaiFrame {
            kind: TwaiFrameKind::Error,
            id: 0,
            extended: false,
            len: 0,
            data: [0; TWAI_FD_MAX_DATA],
        }
    }

    fn normalized(mut self) -> Self {
        self.id &= if self.extended { 0x1fff_ffff } else { 0x7ff };
        match self.kind {
            TwaiFrameKind::Error => {
                self.id = 0;
                self.extended = false;
                self.len = 0;
                self.data = [0; TWAI_FD_MAX_DATA];
            }
            TwaiFrameKind::Fd { .. } => self.len = self.len.min(TWAI_FD_MAX_DATA as u8),
            TwaiFrameKind::Classic | TwaiFrameKind::Remote => {
                self.len = self.len.min(CAN_MAX_DATA as u8)
            }
        }
        for byte in self.data.iter_mut().skip(self.len as usize) {
            *byte = 0;
        }
        self
    }

    /// CAN arbitration priority: lower base identifier, then a standard frame over an
    /// extended frame with the same base, then the full 29-bit identifier.
    fn priority_key(&self) -> (u32, bool, u32) {
        let base = self.id & 0x7ff;
        (
            base,
            self.extended,
            if self.extended {
                self.id & 0x1fff_ffff
            } else {
                base
            },
        )
    }

    /// Wire encoding for the board callback.
    ///
    /// Classic and remote frames use the unchanged fourteen-byte
    /// `esp_soc::board::CanFrame` layout. A CAN FD frame keeps a valid fourteen-byte prefix
    /// (the first eight data bytes, so a classic-only board still decodes a coherent frame)
    /// and appends `[14] = length`, `[15..79] = the full payload`; flag bit 2 marks FD and
    /// bit 3 marks BRS. An error frame is fourteen bytes with flag bit 4 set. A board that
    /// only knows the classic decoder ignores the tail.
    pub fn encode_wire(&self) -> Vec<u8> {
        let frame = self.normalized();
        match frame.kind {
            TwaiFrameKind::Error => {
                let mut out = vec![0u8; CAN_FRAME_BYTES];
                out[0] = 1 << 4;
                out
            }
            TwaiFrameKind::Fd { bit_rate_switch } => {
                let mut out = vec![0u8; 15 + TWAI_FD_MAX_DATA];
                out[0] = u8::from(frame.extended) | (1 << 2) | (u8::from(bit_rate_switch) << 3);
                out[1..5].copy_from_slice(&frame.id.to_le_bytes());
                out[5] = frame.len.min(CAN_MAX_DATA as u8);
                let prefix = frame.len.min(CAN_MAX_DATA as u8) as usize;
                out[6..6 + prefix].copy_from_slice(&frame.data[..prefix]);
                out[14] = frame.len;
                out[15..].copy_from_slice(&frame.data);
                out
            }
            TwaiFrameKind::Classic | TwaiFrameKind::Remote => {
                let mut out = vec![0u8; CAN_FRAME_BYTES];
                out[0] =
                    u8::from(frame.extended) | (u8::from(frame.kind == TwaiFrameKind::Remote) << 1);
                out[1..5].copy_from_slice(&frame.id.to_le_bytes());
                out[5] = frame.len.min(CAN_MAX_DATA as u8);
                let n = frame.len.min(CAN_MAX_DATA as u8) as usize;
                out[6..6 + n].copy_from_slice(&frame.data[..n]);
                out
            }
        }
    }

    /// Decode either the classic wire layout or the FD extension above. `None` is a
    /// malformed board response; [`Twai::receive_malformed`] counts it.
    pub fn decode_wire(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < CAN_FRAME_BYTES {
            return None;
        }
        let flags = bytes[0];
        if flags & (1 << 4) != 0 {
            return Some(TwaiFrame::error());
        }
        let id = u32::from_le_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]);
        let extended = flags & 1 != 0;
        if flags & (1 << 2) != 0 {
            if bytes.len() < 15 {
                return None;
            }
            let len = bytes[14];
            if len as usize > TWAI_FD_MAX_DATA || bytes.len() < 15 + len as usize {
                return None;
            }
            let mut data = [0u8; TWAI_FD_MAX_DATA];
            data[..len as usize].copy_from_slice(&bytes[15..15 + len as usize]);
            return Some(
                TwaiFrame {
                    kind: TwaiFrameKind::Fd {
                        bit_rate_switch: flags & (1 << 3) != 0,
                    },
                    id,
                    extended,
                    len,
                    data,
                }
                .normalized(),
            );
        }
        let len = bytes[5];
        if len > CAN_MAX_DATA as u8 {
            return None;
        }
        let mut data = [0u8; TWAI_FD_MAX_DATA];
        data[..CAN_MAX_DATA].copy_from_slice(&bytes[6..14]);
        Some(
            TwaiFrame {
                kind: if flags & 2 != 0 {
                    TwaiFrameKind::Remote
                } else {
                    TwaiFrameKind::Classic
                },
                id,
                extended,
                len,
                data,
            }
            .normalized(),
        )
    }
}

/// What [`Twai::arbitrate_against`] decided for one frame pair.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TwaiArbitration {
    Won,
    Lost,
    Collision,
}

/// SJA1000-style TWAI controller for CAN 2.0A/B, extended with a deterministic CAN FD and
/// error-confinement surface.
///
/// The classic registers are unchanged: reset/normal/listen-only/loopback modes, one TX
/// buffer, a small RX FIFO, status and interrupt bits. On top of them the model adds:
///
/// * FD frames, enabled by DLC values 9..=15 (the CAN FD length codes) or by
///   [`TWAI_FD_CTRL`] bit 0, with the payload in the [`TWAI_FD_DATA_BASE`] window and BRS
///   in [`TWAI_FD_CTRL`] bit 1.
/// * Error counters that move: an arbitration loss or a malformed/received error frame adds
///   eight, a completed frame subtracts one. STATUS.ES is set from 128, STATUS.BS from 256,
///   and a bus-off controller refuses to latch a transmission until it is reset (MODE.RM) or
///   a valid frame arrives. This is deterministic bookkeeping, not a bit-level timing model.
pub struct Twai {
    pub mode: u32,
    pub bus_timing_0: u32,
    pub bus_timing_1: u32,
    pub int_raw: u32,
    pub int_ena: u32,
    pub alc: u32,
    pub ecc: u32,
    pub ewl: u32,
    pub rx_err: u32,
    pub tx_err: u32,
    pub clock_divider: u32,
    /// TX/RX buffer bytes, one per 32-bit register at 0x40 + 4*i.
    pub data: [u8; 13],
    /// FD payload staging, one byte per register at [`TWAI_FD_DATA_BASE`] + 4*i.
    pub fd_data: [u8; TWAI_FD_MAX_DATA],
    /// FD control (0x78): bit 0 FD, bit 1 BRS.
    pub fd_ctrl: u32,
    /// Frames received from the board but not yet released with CMD.RRB.
    rx: VecDeque<TwaiFrame>,
    /// A command latched a transmission; the SoC takes it and asks the board.
    tx_request: Option<(TwaiFrame, bool)>, // (frame, self-reception)
    tx_free: bool,
    tcs: bool,
    rs: bool,
    ram: RegRam,
    pub log: bool,
}
impl Default for Twai {
    fn default() -> Self {
        Self::new()
    }
}

impl Twai {
    pub fn new() -> Self {
        Twai {
            mode: TWAI_MODE_RM,
            bus_timing_0: 0,
            bus_timing_1: 0,
            int_raw: 0,
            int_ena: 0,
            alc: 0,
            ecc: 0,
            ewl: 96,
            rx_err: 0,
            tx_err: 0,
            clock_divider: 0,
            data: [0; 13],
            fd_data: [0; TWAI_FD_MAX_DATA],
            fd_ctrl: 0,
            rx: VecDeque::new(),
            tx_request: None,
            tx_free: true,
            tcs: false,
            rs: false,
            ram: RegRam::new(),
            log: false,
        }
    }
    pub fn in_reset_mode(&self) -> bool {
        self.mode & TWAI_MODE_RM != 0
    }
    /// A running controller may accept frames from the board; reset and listen-only do not.
    pub fn can_receive(&self) -> bool {
        !self.in_reset_mode()
    }
    /// A running controller may drive the bus; reset and listen-only may not, and neither
    /// does a bus-off controller.
    pub fn can_transmit(&self) -> bool {
        !self.in_reset_mode() && self.mode & TWAI_MODE_LOM == 0 && !self.bus_off()
    }
    pub fn has_rx_frame(&self) -> bool {
        !self.rx.is_empty()
    }
    pub fn rx_pending(&self) -> usize {
        self.rx.len()
    }
    pub fn irq(&self) -> bool {
        self.int_raw & self.int_ena != 0
    }
    pub fn error_passive(&self) -> bool {
        self.rx_err >= TWAI_ERROR_PASSIVE || self.tx_err >= TWAI_ERROR_PASSIVE
    }
    pub fn bus_off(&self) -> bool {
        self.tx_err >= TWAI_BUS_OFF
    }

    fn status(&self) -> u32 {
        let mut s = 0;
        if !self.rx.is_empty() {
            s |= TWAI_STATUS_RBS;
        }
        // The model completes a transmission as soon as the board accepts it, so the buffer
        // is free whenever no request is latched.
        if self.tx_free {
            s |= TWAI_STATUS_TBS;
        }
        if self.tcs {
            s |= TWAI_STATUS_TCS;
        }
        if self.rs {
            s |= TWAI_STATUS_RS;
        }
        if self.tx_free && self.tcs {
            s |= TWAI_STATUS_TS;
        }
        if self.error_passive() {
            s |= TWAI_STATUS_ES;
        }
        if self.bus_off() {
            s |= TWAI_STATUS_ES | TWAI_STATUS_BS;
        }
        s
    }

    pub fn read(&mut self, off: u32) -> u32 {
        match off {
            0x00 => self.mode,
            0x04 => 0, // command bits are self-clearing
            0x08 => self.status(),
            // Reading INT_RAW returns the latched bits and clears all but RI. RI is the
            // receive FIFO level, which only CMD.RRB clears.
            0x0c => {
                let v = self.int_raw;
                self.int_raw &= TWAI_INT_RI;
                v
            }
            0x10 => self.int_ena,
            0x18 => self.bus_timing_0,
            0x1c => self.bus_timing_1,
            0x2c => self.alc,
            0x30 => self.ecc,
            0x34 => self.ewl,
            0x38 => self.rx_err,
            0x3c => self.tx_err,
            0x78 => {
                if self.has_rx_frame() {
                    match self.rx.front().map(|f| f.kind) {
                        Some(TwaiFrameKind::Fd { bit_rate_switch }) => {
                            1 | (u32::from(bit_rate_switch) << 1)
                        }
                        _ => 0,
                    }
                } else {
                    self.fd_ctrl
                }
            }
            // The TX and RX buffers share these registers. While a received frame is waiting,
            // a read presents it, exactly as the hardware's shared buffer does.
            0x40..=0x70 => {
                if self.has_rx_frame() {
                    self.show_rx_buffer();
                }
                u32::from(self.data[((off - 0x40) / 4) as usize])
            }
            0x74 => (self.rx.len() as u32) & 0x7f,
            0x7c => self.clock_divider,
            0x80..=0x17c => {
                let i = ((off - TWAI_FD_DATA_BASE) / 4) as usize;
                let byte = self.rx.front().map_or(self.fd_data[i], |f| f.data[i]);
                u32::from(byte)
            }
            _ => self.ram.read(off),
        }
    }

    pub fn write(&mut self, off: u32, v: u32) {
        match off {
            0x00 => {
                self.mode = v & 0x0f;
                if self.in_reset_mode() {
                    // Reset mode aborts a latched transmission, frees the buffer and clears
                    // the error counters and confinement state, as the SJA1000 does. Doing
                    // it on every write (not only the transition) makes a firmware reset a
                    // reliable bus-off recovery even when RM was already asserted.
                    self.tx_request = None;
                    self.tx_free = true;
                    self.reset_errors();
                    self.fd_ctrl = 0;
                }
            }
            0x04 => self.command(v),
            0x0c => self.int_raw &= !v, // W1C, though silicon clears by reading
            0x10 => self.int_ena = v,
            0x18 => self.bus_timing_0 = v,
            0x1c => self.bus_timing_1 = v,
            0x2c => self.alc = v & 0xff,
            0x30 => self.ecc = v & 0xff,
            0x34 => self.ewl = v & 0xff,
            0x38 => self.rx_err = v & 0xff,
            0x3c => self.tx_err = v & 0xff,
            0x40..=0x70 => {
                let i = ((off - 0x40) / 4) as usize;
                self.data[i] = v as u8;
                if i == 0 {
                    self.tcs = false;
                } // a fresh TX frame clears TCS
            }
            0x78 => self.fd_ctrl = v & 0x3,
            0x7c => self.clock_divider = v & 0x1ff,
            0x80..=0x17c => self.fd_data[((off - TWAI_FD_DATA_BASE) / 4) as usize] = v as u8,
            _ => self.ram.write(off, v),
        }
    }

    fn command(&mut self, v: u32) {
        if v & TWAI_CMD_RRB != 0 {
            self.release_rx();
        }
        if v & TWAI_CMD_CDO != 0 { /* data overrun is never asserted, nothing to clear */ }
        // Abort alone (AT without TR/SRR) halts a pending transmission and completes it.
        if v & TWAI_CMD_AT != 0 && v & (TWAI_CMD_TR | TWAI_CMD_SRR) == 0 {
            self.tx_request = None;
            self.tx_free = true;
            self.tcs = true;
            self.int_raw |= TWAI_INT_TI;
        }
        // A transmission request latches the buffer contents. Reset and listen-only ignore it.
        // Self-test mode (STM) loops the frame back without a CMD.SRR.
        if self.can_transmit() && v & (TWAI_CMD_TR | TWAI_CMD_SRR) != 0 && self.tx_free {
            let self_rx = v & TWAI_CMD_SRR != 0 || self.mode & TWAI_MODE_STM != 0;
            self.tx_request = Some((self.buffer_frame(), self_rx));
            self.tx_free = false;
            self.tcs = false;
        }
        if self.log {
            eprintln!(
                "[twai] CMD <- {v:#04x} (tx pending {})",
                self.tx_request.is_some()
            );
        }
    }

    /// Decode the classic 13-byte TX buffer, extended with FD when DLC is 9..=15 or
    /// [`TWAI_FD_CTRL`] bit 0 is set. Layout (IDF `twai_ll_frame_buffer_t`):
    /// byte 0 = DLC | self-reception<<4 | single-shot<<5 | RTR<<6 | extended<<7;
    /// standard ID = two left-aligned big-endian bytes, then 8 data bytes;
    /// extended ID = four left-aligned big-endian bytes, then 8 data bytes.
    fn buffer_frame(&self) -> TwaiFrame {
        let info = self.data[0];
        let extended = info & 0x80 != 0;
        let rtr = info & 0x40 != 0;
        let dlc = info & 0x0f;
        let (id, data_at) = if extended {
            let raw = u32::from_le_bytes([self.data[1], self.data[2], self.data[3], self.data[4]])
                .swap_bytes()
                >> 3;
            (raw & 0x1fff_ffff, 5usize)
        } else {
            let raw = u16::from_le_bytes([self.data[1], self.data[2]]).swap_bytes() >> 5;
            (u32::from(raw) & 0x7ff, 3usize)
        };
        let fd = self.fd_ctrl & 1 != 0 || dlc > 8;
        let kind = if rtr {
            TwaiFrameKind::Remote
        } else if fd {
            TwaiFrameKind::Fd {
                bit_rate_switch: self.fd_ctrl & 2 != 0,
            }
        } else {
            TwaiFrameKind::Classic
        };
        let len = if rtr || !fd {
            dlc.min(CAN_MAX_DATA as u8)
        } else {
            fd_len_from_dlc(dlc)
        };
        let mut data = [0u8; TWAI_FD_MAX_DATA];
        if !rtr {
            let n = len as usize;
            if fd && n > CAN_MAX_DATA {
                data[..n].copy_from_slice(&self.fd_data[..n]);
            } else {
                data[..n].copy_from_slice(&self.data[data_at..data_at + n]);
            }
        }
        TwaiFrame {
            kind,
            id,
            extended,
            len,
            data,
        }
        .normalized()
    }

    /// The FD-aware counterpart of [`Twai::receive`].
    pub fn receive_frame(&mut self, frame: &TwaiFrame) {
        if frame.kind == TwaiFrameKind::Error {
            // An error frame is a bus event, not a mailbox message: count it and return.
            self.note_rx_error(8);
            return;
        }
        if self.rx.len() >= 64 {
            self.int_raw |= TWAI_INT_DOI;
            return;
        }
        self.rx.push_back(frame.normalized());
        self.int_raw |= TWAI_INT_RI;
        self.rs = true;
        if self.log {
            eprintln!(
                "[twai] RX id {:#x} ext {} dlc {} fd {}",
                frame.id,
                frame.extended,
                frame.len,
                matches!(frame.kind, TwaiFrameKind::Fd { .. })
            );
        }
    }

    /// A board frame that did not decode: count a receive error (short or malformed wire).
    pub fn receive_malformed(&mut self) {
        self.note_rx_error(8);
        if self.log {
            eprintln!("[twai] received a malformed frame");
        }
    }

    fn release_rx(&mut self) {
        let _ = self.rx.pop_front();
        if self.rx.is_empty() {
            self.int_raw &= !TWAI_INT_RI;
            self.rs = false;
        }
    }

    /// Store the oldest received frame in the RX buffer registers for the driver to read.
    fn show_rx_buffer(&mut self) {
        let Some(frame) = self.rx.front().copied() else {
            return;
        };
        let dlc = match frame.kind {
            TwaiFrameKind::Fd { .. } => fd_dlc_from_len(frame.len),
            _ => frame.len,
        };
        let info = (dlc & 0x0f)
            | (u8::from(matches!(frame.kind, TwaiFrameKind::Remote)) << 6)
            | (u8::from(frame.extended) << 7);
        self.data = [0; 13];
        self.data[0] = info;
        let data_at = if frame.extended {
            let swapped = ((frame.id & 0x1fff_ffff) << 3).swap_bytes();
            self.data[1..5].copy_from_slice(&swapped.to_le_bytes());
            5usize
        } else {
            let swapped = (((frame.id & 0x7ff) << 5) as u16).swap_bytes();
            self.data[1..3].copy_from_slice(&swapped.to_le_bytes());
            3usize
        };
        if !matches!(frame.kind, TwaiFrameKind::Remote) {
            let n = (frame.len as usize).min(CAN_MAX_DATA);
            self.data[data_at..data_at + n].copy_from_slice(&frame.data[..n]);
        }
    }

    /// An arbitration loss, as reported by a bus model that compared identifiers. Real
    /// silicon does not count this as an error; the model does, deliberately, so a test can
    /// reach error-passive and bus-off deterministically.
    pub fn record_arbitration_loss(&mut self) {
        self.note_tx_error(8);
        self.int_raw |= TWAI_INT_ALI;
    }

    /// Compare this controller's TX buffer against another frame offered on the same bus.
    /// Returns `Won` for the lower identifier, `Lost` for the higher one, and `Collision`
    /// when the identifiers match but the payload differs. A loss or collision is counted on
    /// this controller's transmit counter.
    pub fn arbitrate_against(&mut self, other: &TwaiFrame) -> TwaiArbitration {
        let own = self.buffer_frame();
        let ours = own.priority_key();
        let theirs = other.priority_key();
        if ours < theirs {
            TwaiArbitration::Won
        } else if ours > theirs {
            self.record_arbitration_loss();
            TwaiArbitration::Lost
        } else if own == *other {
            TwaiArbitration::Won
        } else {
            self.record_arbitration_loss();
            self.note_rx_error(8);
            TwaiArbitration::Collision
        }
    }

    fn note_tx_error(&mut self, amount: u32) {
        self.tx_err = self.tx_err.saturating_add(amount);
        self.int_raw |= TWAI_INT_EI;
        if self.error_passive() {
            self.int_raw |= TWAI_INT_EPI;
        }
        if self.bus_off() {
            self.int_raw |= TWAI_INT_EPI | TWAI_INT_BEI;
        }
    }

    fn note_rx_error(&mut self, amount: u32) {
        self.rx_err = self.rx_err.saturating_add(amount);
        self.int_raw |= TWAI_INT_EI;
        if self.error_passive() {
            self.int_raw |= TWAI_INT_EPI;
        }
    }

    /// A completed frame moves both counters one step back toward zero; the confinement
    /// predicate then drops as soon as a counter falls below its threshold.
    pub fn record_success(&mut self) {
        self.tx_err = self.tx_err.saturating_sub(1);
        self.rx_err = self.rx_err.saturating_sub(1);
    }

    /// Clear both counters and the latched confinement interrupts (reset-mode recovery).
    pub fn reset_errors(&mut self) {
        self.tx_err = 0;
        self.rx_err = 0;
        self.int_raw &= !(TWAI_INT_EPI | TWAI_INT_BEI | TWAI_INT_ALI);
    }

    /// The SoC calls this after any register write: a latched request is handed to the board.
    pub fn take_tx_request(&mut self) -> Option<(TwaiFrame, bool)> {
        self.tx_request.take()
    }

    /// Mark a taken transmission complete: buffer free, TCS set, transmit interrupt raised.
    pub fn complete_tx(&mut self) {
        self.tx_free = true;
        self.tcs = true;
        self.int_raw |= TWAI_INT_TI;
    }
}

/// CAN FD DLC to payload length (ISO 11898-1 Table 4).
fn fd_len_from_dlc(dlc: u8) -> u8 {
    match dlc {
        9 => 12,
        10 => 16,
        11 => 20,
        12 => 24,
        13 => 32,
        14 => 48,
        15 => 64,
        n => n.min(CAN_MAX_DATA as u8),
    }
}

/// Payload length to the smallest CAN FD DLC that holds it.
fn fd_dlc_from_len(len: u8) -> u8 {
    match len {
        0..=8 => len,
        9..=12 => 9,
        13..=16 => 10,
        17..=20 => 11,
        21..=24 => 12,
        25..=32 => 13,
        33..=48 => 14,
        _ => 15,
    }
}

impl Device for Twai {
    fn read(&mut self, off: u32) -> u32 {
        Twai::read(self, off)
    }
    fn write(&mut self, off: u32, v: u32) -> WriteEffect {
        Twai::write(self, off, v);
        WriteEffect::NONE
    }
    fn irq_sources(&self) -> u64 {
        self.irq() as u64
    }
    fn debug(&mut self, on: bool) {
        self.log = on;
    }
}
