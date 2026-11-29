//! The two-wire (I²C) master.
//!
//! This is a master-only state machine with the status codes a polled `Wire`
//! implementation expects: START (`0x08`), repeated START (`0x10`), SLA+W
//! acknowledged (`0x18`), data acknowledged (`0x28`), SLA+R acknowledged
//! (`0x40`), data received with ACK (`0x50`) and with NACK (`0x58`), and
//! `0xF8` after a STOP.
//!
//! # Time on the bus
//!
//! A byte on the wire occupies its SCL bit periods: an address or data byte
//! is eight data bits plus the acknowledge bit, nine SCL periods, and a START
//! or STOP is one. One period is `16 + 2 * TWBR * 4^TWPS` CPU clocks, the
//! datasheet's SCL divider, so a transfer completes over exactly the time the
//! programmed bit rate implies and `TWINT` rises when the byte has gone out,
//! not when firmware wrote `TWCR`. A polling loop therefore sees `TWINT` set
//! after the same number of cycles a scope would show.
//!
//! # The far end of the bus
//!
//! A host attaches devices with [`Twi::set_write_callback`] and
//! [`Twi::set_read_callback`] (see also
//! [`crate::Machine::set_i2c_callbacks`]):
//!
//! ```text
//! i2c_write(addr: u8, bytes: &[u8])
//! i2c_read(addr: u8, len: usize) -> u8
//! ```
//!
//! `i2c_write` is called once when a master-transmit transaction ends, either
//! with a STOP or with a repeated START, with the 7-bit address and every data
//! byte the master acknowledged.
//! `i2c_read` is called to obtain one byte at a time; this backend requests a
//! length of one per call, so a device that serves a register read must keep
//! its own cursor. Slave mode, arbitration and clock stretching are not
//! modelled.

/// Callback for a completed master write.
pub type I2cWrite = Box<dyn FnMut(u8, &[u8])>;
/// Callback for a master read; returns the byte to put in `TWDR`.
pub type I2cRead = Box<dyn FnMut(u8, usize) -> u8>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Idle,
    Started,
    Transmit,
    Receive,
}

/// One timed transaction on the SCL line.
#[derive(Clone, Copy)]
enum Action {
    Start,
    Address { read: bool },
    Transmit(u8),
    Receive { ack: bool },
    Stop,
}

/// The TWI master register block.
pub struct Twi {
    pub twbr: u8,
    /// Prescaler bits written to `TWSR`; the status bits read back live.
    pub twsr: u8,
    pub twar: u8,
    pub twdr: u8,
    pub twcr: u8,
    pub twamr: u8,
    status: u8,
    phase: Phase,
    address: u8,
    buffer: Vec<u8>,
    twint: bool,
    /// The operation the bus is currently carrying out, and the CPU cycles it
    /// still needs.
    pending: Option<Action>,
    remaining: u32,
    repeated: bool,
    write_callback: Option<I2cWrite>,
    read_callback: Option<I2cRead>,
}

impl Default for Twi {
    fn default() -> Self {
        Self::new()
    }
}

impl Twi {
    pub fn new() -> Self {
        Self {
            twbr: 0,
            twsr: 0,
            twar: 0,
            twdr: 0xff,
            twcr: 0,
            twamr: 0,
            status: 0xf8,
            phase: Phase::Idle,
            address: 0,
            buffer: Vec::new(),
            twint: false,
            pending: None,
            remaining: 0,
            repeated: false,
            write_callback: None,
            read_callback: None,
        }
    }

    /// Install the master-write callback.
    pub fn set_write_callback(&mut self, callback: I2cWrite) {
        self.write_callback = Some(callback);
    }

    /// Install the master-read callback.
    pub fn set_read_callback(&mut self, callback: I2cRead) {
        self.read_callback = Some(callback);
    }

    pub(crate) fn take_callbacks(&mut self) -> (Option<I2cWrite>, Option<I2cRead>) {
        (self.write_callback.take(), self.read_callback.take())
    }

    /// One SCL period in CPU clocks: `16 + 2 * TWBR * 4^TWPS`.
    pub fn period_cycles(&self) -> u32 {
        let prescale = 1u32 << (2 * u32::from(self.twsr & 0x03));
        16 + 2 * u32::from(self.twbr) * prescale
    }

    /// The SCL rate the firmware programmed into `TWBR` and the `TWSR`
    /// prescaler bits: `F_CPU / (16 + 2 * TWBR * 4^TWPS)`.
    pub fn scl_hz(&self, cpu_hz: u32) -> u32 {
        (cpu_hz / self.period_cycles()).clamp(1_000, 5_000_000)
    }

    pub(crate) fn read_status(&self) -> u8 {
        (self.status & 0xf8) | (self.twsr & 0x03)
    }

    /// `TWCR` as firmware reads it: the control bits plus `TWINT`.
    pub(crate) fn read_control(&self) -> u8 {
        (self.twcr & 0x7f) | if self.twint { 0x80 } else { 0 }
    }

    pub(crate) fn write_status(&mut self, value: u8) {
        self.twsr = value & 0x03;
    }

    pub(crate) fn write_control(&mut self, value: u8) {
        let clear_twint = value & 0x80 != 0;
        let enabled = value & 0x04 != 0;
        let stop = value & 0x10 != 0;
        let start = value & 0x20 != 0;
        // TWSTO is a strobe: hardware clears it once the STOP condition has
        // been sent, and this model sends it within the same write, so it must
        // not read back set (firmware polls it, e.g. Wire's `twi_stop`).
        self.twcr = value & 0x6f;

        if !enabled {
            self.finish_write();
            self.phase = Phase::Idle;
            self.twint = false;
            self.status = 0xf8;
            self.pending = None;
            self.remaining = 0;
            return;
        }
        if !clear_twint {
            return;
        }
        self.twint = false;

        if stop {
            self.pending = Some(Action::Stop);
            self.remaining = self.period_cycles();
            return;
        }
        if start {
            // A repeated START ends any transaction in progress, so a pending
            // master-write (the register pointer of a `write_read`) must reach
            // the device now, before the read begins.
            self.finish_write();
            self.repeated = self.phase != Phase::Idle;
            self.pending = Some(Action::Start);
            self.remaining = self.period_cycles();
            return;
        }

        match self.phase {
            Phase::Started => {
                let read = self.twdr & 0x01 != 0;
                self.address = self.twdr >> 1;
                self.pending = Some(Action::Address { read });
                self.remaining = self.period_cycles() * 9;
            }
            Phase::Transmit => {
                self.pending = Some(Action::Transmit(self.twdr));
                self.remaining = self.period_cycles() * 9;
            }
            Phase::Receive => {
                // Every read strobe clocks in one data byte; TWEA decides
                // whether the master acknowledges it (0x50) or not (0x58).
                let ack = value & 0x40 != 0;
                self.pending = Some(Action::Receive { ack });
                self.remaining = self.period_cycles() * 9;
            }
            Phase::Idle => {
                self.status = 0xf8;
                self.twint = false;
            }
        }
    }

    /// Advance the bus. The byte in flight finishes when its bit periods have
    /// elapsed.
    pub(crate) fn advance(&mut self, cycles: u64) {
        let Some(action) = self.pending.take() else {
            return;
        };
        if cycles >= u64::from(self.remaining) {
            self.remaining = 0;
            self.complete(action);
        } else {
            self.remaining -= cycles as u32;
            self.pending = Some(action);
        }
    }

    fn complete(&mut self, action: Action) {
        match action {
            Action::Start => {
                let repeated = self.repeated;
                self.repeated = false;
                self.buffer.clear();
                self.phase = Phase::Started;
                self.status = if repeated { 0x10 } else { 0x08 };
                self.twint = true;
            }
            Action::Address { read } => {
                self.buffer.clear();
                if read {
                    // The status reports SLA+R acknowledged; the first data
                    // byte arrives on the next read strobe, not here.
                    self.phase = Phase::Receive;
                    self.status = 0x40;
                } else {
                    self.phase = Phase::Transmit;
                    self.status = 0x18;
                }
                self.twint = true;
            }
            Action::Transmit(byte) => {
                self.buffer.push(byte);
                self.status = 0x28;
                self.twint = true;
            }
            Action::Receive { ack } => {
                // The byte is latched before firmware reads TWDR, including on
                // the final NACK of a multi-byte read.
                self.load_receive_byte();
                self.status = if ack { 0x50 } else { 0x58 };
                self.twint = true;
            }
            Action::Stop => {
                self.finish_write();
                self.phase = Phase::Idle;
                self.status = 0xf8;
                self.twint = false;
            }
        }
    }

    fn load_receive_byte(&mut self) {
        self.twdr = match self.read_callback.as_mut() {
            Some(callback) => callback(self.address, 1),
            None => 0xff,
        };
    }

    fn finish_write(&mut self) {
        if self.phase == Phase::Transmit
            && !self.buffer.is_empty()
            && let Some(callback) = self.write_callback.as_mut()
        {
            callback(self.address, &self.buffer);
        }
        self.buffer.clear();
    }

    pub(crate) fn interrupt_pending(&self) -> bool {
        self.twint && self.twcr & 0x01 != 0
    }

    pub(crate) fn can_wake(&self) -> bool {
        self.twcr & 0x01 != 0 && (self.twint || self.pending.is_some())
    }

    pub(crate) fn acknowledge(&mut self) {
        self.twint = false;
    }
}
