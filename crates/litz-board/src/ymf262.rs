//! The Yamaha YMF262, OPL3.
//!
//! Two OPL2 register arrays, eighteen two-operator channels, four-operator
//! linking, eight waveforms, stereo panning and five rhythm voices, all on one
//! 8-bit bus. The synthesis core is the BSD-licensed `ymfm` YMF262, which runs
//! at the chip's native `clock / 288` rate and produces the four output
//! channels A, B, C and D separately.
//!
//! The chip has no DAC. Each native sample leaves as two 16-bit offset-binary
//! words on `DOAB` (channels A and B) and two on `DOCD` (channels C and D),
//! least significant bit first, clocked by `SY` at a eighth of the master
//! clock. `SMPAC` falls after the A/C word and `SMPBD` after the B/D word so a
//! YAC512 can latch the two channels of its input. A frame is 36 `SY` clocks:
//! sixteen data bits, two idle clocks, sixteen data bits and two idle clocks,
//! which fills the 288 master clocks of one sample exactly.

use crate::{BuildError, flatten::FlatPart, ymfm::Core};
use litz_core::{Drive, Level, Part, PartState, PinId, Tick};
use ymfm_sys::ffi::ChipType;

/// The status byte's timer bits. The YMF262 has no always-set idle bits.
const STATUS_TIMER1: u8 = 0x40;
const STATUS_TIMER2: u8 = 0x20;
const STATUS_IRQ: u8 = 0x80;

/// Timer periods in ticks for a preset value (80 µs and 320 µs per step).
fn timer1_period(preset: u8) -> Tick {
    u64::from(256 - u16::from(preset)) * 80_000
}

fn timer2_period(preset: u8) -> Tick {
    u64::from(256 - u16::from(preset)) * 320_000
}

/// The pin numbers the chip's bus and DAC port live behind.
pub(crate) struct Ports {
    data: [u16; 8],
    a0: u16,
    a1: u16,
    cs: u16,
    rd: u16,
    wr: u16,
    ic: u16,
    clock: u16,
    /// The two serial data lines, their bit clock and their two latches.
    doab: u16,
    docd: u16,
    sy: u16,
    smpac: u16,
    smpbd: u16,
    irq: Option<u16>,
    vcc: Option<u16>,
}

/// Build the engine from a manifest's pins.
pub fn build(part: &FlatPart) -> Result<Box<dyn Part>, BuildError> {
    let index = |name: &str| {
        part.pins
            .iter()
            .position(|candidate| candidate == name)
            .map(|pin| pin as u16)
            .ok_or_else(|| BuildError::Message(format!("part {:?} has no {name} pin", part.id)))
    };
    let optional = |name: &str| {
        part.pins
            .iter()
            .position(|pin| pin == name)
            .map(|pin| pin as u16)
    };
    let mut data = [0; 8];
    for (bit, pin) in data.iter_mut().enumerate() {
        *pin = index(&format!("D{bit}"))?;
    }
    let clock = part
        .attrs
        .get("clock")
        .and_then(|text| crate::signal_gen::parse_hz(text))
        .map_or(14_318_180, |hz| {
            hz.round().clamp(1.0, f64::from(u32::MAX)) as u32
        });
    let core = Core::new(ChipType::Ymf262, clock).ok_or_else(|| {
        BuildError::Message(format!(
            "part {:?} could not start a YMF262 at {clock} Hz",
            part.id
        ))
    })?;
    Ok(Box::new(Ymf262::new(
        Ports {
            data,
            a0: index("A0")?,
            a1: index("A1")?,
            cs: index("CS")?,
            rd: index("RD")?,
            wr: index("WR")?,
            ic: index("IC")?,
            clock: index("CLK")?,
            doab: index("DOAB")?,
            docd: index("DOCD")?,
            sy: index("SY")?,
            smpac: index("SMPAC")?,
            smpbd: index("SMPBD")?,
            irq: optional("IRQ"),
            vcc: optional("VDD").or_else(|| optional("VCC")),
        },
        core,
        clock,
    )))
}

/// One YMF262 with its bus, timers and serial DAC streams.
pub struct Ymf262 {
    ports: Ports,
    core: Core,
    clock_hz: u32,
    vcc_high: bool,
    ic_high: bool,
    cs_low: bool,
    rd_low: bool,
    wr_high: bool,
    a0_high: bool,
    a1_high: bool,
    bus: u8,
    /// The last value written to each address of both register arrays.
    registers: [[u8; 0x100]; 2],
    /// Key state of the eighteen melody channels and the rhythm gate.
    keyed: [bool; 18],
    rhythm: bool,
    /// Which address each array's next data write targets.
    address: [u8; 2],
    /// Ticks of sample 0 and the index of the next native sample to render.
    epoch: Tick,
    sample_index: u64,
    next_sample: Option<Tick>,
    /// Keep the DAC clock running for a release tail after the last key-off.
    tail_until: Tick,
    /// The four 16-bit words of the current sample, split over the two lines.
    frames: [[bool; 16]; 4],
    /// The next `SY` clock to run, from 0 to 35, and its next edge.
    serial_index: u8,
    serial_at: Option<Tick>,
    doab_high: bool,
    docd_high: bool,
    sy_high: bool,
    smpac_high: bool,
    smpbd_high: bool,
    /// Timer presets, running state and expiry deadlines.
    timer1_preset: u8,
    timer2_preset: u8,
    timer1_running: bool,
    timer2_running: bool,
    timer1_deadline: Option<Tick>,
    timer2_deadline: Option<Tick>,
    timer1_mask: bool,
    timer2_mask: bool,
    status: u8,
}

impl Ymf262 {
    pub(crate) fn new(ports: Ports, core: Core, clock_hz: u32) -> Self {
        Self {
            ports,
            core,
            clock_hz,
            vcc_high: true,
            ic_high: true,
            cs_low: true,
            rd_low: false,
            wr_high: true,
            a0_high: false,
            a1_high: false,
            bus: 0,
            registers: [[0; 0x100]; 2],
            keyed: [false; 18],
            rhythm: false,
            address: [0; 2],
            epoch: 0,
            sample_index: 0,
            next_sample: None,
            tail_until: 0,
            frames: [[false; 16]; 4],
            serial_index: 0,
            serial_at: None,
            doab_high: false,
            docd_high: false,
            sy_high: false,
            smpac_high: true,
            smpbd_high: true,
            timer1_preset: 0,
            timer2_preset: 0,
            timer1_running: false,
            timer2_running: false,
            timer1_deadline: None,
            timer2_deadline: None,
            timer1_mask: false,
            timer2_mask: false,
            status: 0,
        }
    }

    fn powered(&self) -> bool {
        self.vcc_high && self.ic_high
    }

    fn playing(&self) -> bool {
        self.rhythm || self.keyed.iter().any(|&key| key)
    }

    /// One master clock in ticks. `SY` is an eighth of it.
    fn clock_period(&self) -> Tick {
        (litz_core::TICKS_PER_SEC / u64::from(self.clock_hz.max(1))).max(1)
    }

    /// The tick of native sample `index`.
    fn sample_deadline(&self, index: u64) -> Tick {
        let rate = (u64::from(self.clock_hz) / 288).max(1);
        self.epoch.saturating_add(
            (u128::from(index) * u128::from(litz_core::TICKS_PER_SEC) / u128::from(rate)) as Tick,
        )
    }

    /// Start or restart the native sample clock.
    fn note_activity(&mut self, now: Tick) {
        if self.next_sample.is_none() {
            self.epoch = now;
            self.sample_index = 0;
            self.next_sample = Some(now);
        }
        self.tail_until = now.saturating_add(20 * litz_core::TICKS_PER_SEC);
    }

    fn write_data(&mut self, value: u8, now: Tick) {
        let bank = usize::from(self.a1_high);
        let register = self.address[bank];
        self.registers[bank][usize::from(register)] = value;
        let offset = (self.a1_high as u32) * 2 + 1;
        self.core.write(offset, value);
        match register {
            0x02 if bank == 0 => self.timer1_preset = value,
            0x03 if bank == 0 => self.timer2_preset = value,
            0x04 if bank == 0 => self.write_timer_control(value, now),
            0xB0..=0xB8 => {
                let channel = bank * 9 + usize::from(register - 0xB0);
                self.keyed[channel] = value & 0x20 != 0;
            }
            0xBD if bank == 0 => {
                self.rhythm = value & 0x20 != 0 && value & 0x1f != 0;
            }
            _ => {}
        }
        if self.playing() {
            self.note_activity(now);
        }
    }

    /// Timer control at 0x04: bits 0/1 start timer 1/2, bits 5/6 mask their
    /// expiry into IRQ, and bit 7 resets the status flags and stops both.
    fn write_timer_control(&mut self, value: u8, now: Tick) {
        if value & 0x80 != 0 {
            self.status = 0;
            self.timer1_running = false;
            self.timer2_running = false;
            self.timer1_deadline = None;
            self.timer2_deadline = None;
        }
        self.timer1_mask = value & 0x40 != 0;
        self.timer2_mask = value & 0x20 != 0;
        let timer1 = value & 0x01 != 0;
        let timer2 = value & 0x02 != 0;
        if timer1 && !self.timer1_running {
            self.timer1_deadline = Some(now.saturating_add(timer1_period(self.timer1_preset)));
        } else if !timer1 {
            self.timer1_deadline = None;
        }
        if timer2 && !self.timer2_running {
            self.timer2_deadline = Some(now.saturating_add(timer2_period(self.timer2_preset)));
        } else if !timer2 {
            self.timer2_deadline = None;
        }
        self.timer1_running = timer1;
        self.timer2_running = timer2;
    }

    /// The byte the chip drives onto the data pins during a status read.
    fn read_byte(&self) -> Option<u8> {
        if !self.cs_low || !self.rd_low {
            return None;
        }
        Some(self.status)
    }

    fn write_now(&mut self, now: Tick) {
        if !self.powered() || !self.cs_low {
            return;
        }
        let bank = usize::from(self.a1_high);
        if self.a0_high {
            self.write_data(self.bus, now);
        } else {
            self.address[bank] = self.bus;
            // The core keeps the address itself; the data port needs it.
            self.core.write((bank as u32) * 2, self.bus);
        }
    }

    /// Encode one native sample as a 16-bit offset-binary word, LSB first.
    fn encode(level: f32) -> [bool; 16] {
        let code = (f64::from(level.clamp(-1.0, 1.0)) * 32_767.0).round() as i32 + 32_768;
        let code = code.clamp(0, 65_535) as u16;
        let mut bits = [false; 16];
        for (bit, value) in bits.iter_mut().enumerate() {
            *value = code & (1 << bit) != 0;
        }
        bits
    }

    /// Start the two serial words for `at`, with the first bit already driven.
    fn start_sample(&mut self, at: Tick) {
        let sample = self.core.render_native();
        for (frame, level) in self.frames.iter_mut().zip(sample) {
            *frame = Self::encode(level);
        }
        self.serial_index = 0;
        self.doab_high = self.frames[0][0];
        self.docd_high = self.frames[2][0];
        self.sy_high = false;
        self.smpac_high = true;
        self.smpbd_high = true;
        self.serial_at = Some(at.saturating_add(4 * self.clock_period()));
    }

    /// Advance the `SY`/`SMPAC`/`SMPBD` state machine up to `now`.
    ///
    /// A word occupies sixteen rising edges, then two idle clocks; the second
    /// word follows on the same two lines. `SMPAC` falls after the first word
    /// and `SMPBD` after the second, so a YAC512 latches A into its first
    /// channel and B into its second.
    fn step_serial(&mut self, now: Tick) {
        while let Some(at) = self.serial_at {
            if at > now {
                break;
            }
            let half = 4 * self.clock_period();
            if !self.sy_high {
                self.sy_high = true;
                self.serial_at = Some(at.saturating_add(half));
                continue;
            }
            self.sy_high = false;
            let finished = self.serial_index;
            self.serial_index += 1;
            if finished == 15 {
                self.smpac_high = false;
            } else if finished == 33 {
                self.smpbd_high = false;
            }
            match self.serial_index {
                1..=15 => {
                    let bit = usize::from(self.serial_index);
                    self.doab_high = self.frames[0][bit];
                    self.docd_high = self.frames[2][bit];
                }
                18 => {
                    self.doab_high = self.frames[1][0];
                    self.docd_high = self.frames[3][0];
                }
                19..=33 => {
                    let bit = usize::from(self.serial_index - 18);
                    self.doab_high = self.frames[1][bit];
                    self.docd_high = self.frames[3][bit];
                }
                _ => {}
            }
            if self.serial_index >= 36 {
                self.smpac_high = true;
                self.smpbd_high = true;
                self.serial_at = None;
            } else {
                self.serial_at = Some(at.saturating_add(half));
            }
        }
    }

    fn advance_timers(&mut self, now: Tick) {
        if let Some(at) = self.timer1_deadline
            && at <= now
        {
            self.status |= STATUS_TIMER1;
            if self.timer1_mask {
                self.status |= STATUS_IRQ;
            }
            self.timer1_deadline = None;
        }
        if let Some(at) = self.timer2_deadline
            && at <= now
        {
            self.status |= STATUS_TIMER2;
            if self.timer2_mask {
                self.status |= STATUS_IRQ;
            }
            self.timer2_deadline = None;
        }
    }

    fn tone_hz(&self) -> u32 {
        for bank in 0..2 {
            for channel in 0..9 {
                let high = self.registers[bank][0xB0 + channel];
                if high & 0x20 == 0 {
                    continue;
                }
                let low = self.registers[bank][0xA0 + channel];
                let fnum = u64::from(low) | (u64::from(high & 0x03) << 8);
                let block = u32::from((high >> 2) & 0x07);
                let denominator = 288.0 * 2f64.powi(20 - block as i32);
                return (fnum as f64 * f64::from(self.clock_hz) / denominator).round() as u32;
            }
        }
        0
    }
}

impl Part for Ymf262 {
    fn drive(&self, pin: PinId) -> Drive {
        if Some(pin.0) == self.ports.irq {
            return if self.powered() && self.status & STATUS_IRQ != 0 {
                Drive::weak(Level::Low)
            } else {
                Drive::HIGH_Z
            };
        }
        if pin.0 == self.ports.clock {
            return Drive::HIGH_Z;
        }
        let serial = if pin.0 == self.ports.doab {
            Some(self.doab_high)
        } else if pin.0 == self.ports.docd {
            Some(self.docd_high)
        } else if pin.0 == self.ports.sy {
            Some(self.sy_high)
        } else if pin.0 == self.ports.smpac {
            Some(self.smpac_high)
        } else if pin.0 == self.ports.smpbd {
            Some(self.smpbd_high)
        } else {
            None
        };
        if let Some(high) = serial {
            return Drive::strong(if high { Level::High } else { Level::Low });
        }
        let Some(byte) = self.read_byte() else {
            return Drive::HIGH_Z;
        };
        let Some(bit) = self.ports.data.iter().position(|&data| data == pin.0) else {
            return Drive::HIGH_Z;
        };
        Drive::strong(if byte & (1 << bit) != 0 {
            Level::High
        } else {
            Level::Low
        })
    }

    fn set_pin(&mut self, pin: PinId, level: Level, now: Tick) {
        let high = level == Level::High;
        if pin.0 == self.ports.cs {
            self.cs_low = !high;
        } else if pin.0 == self.ports.rd {
            self.rd_low = !high;
        } else if pin.0 == self.ports.wr {
            let rising = !self.wr_high && high;
            self.wr_high = high;
            if rising {
                self.write_now(now);
            }
        } else if pin.0 == self.ports.a0 {
            self.a0_high = high;
        } else if pin.0 == self.ports.a1 {
            self.a1_high = high;
        } else if pin.0 == self.ports.ic {
            let falling = self.ic_high && !high;
            self.ic_high = high;
            if falling {
                self.core.reset();
                self.registers = [[0; 0x100]; 2];
                self.keyed = [false; 18];
                self.rhythm = false;
                self.address = [0; 2];
                self.status = 0;
                self.timer1_running = false;
                self.timer2_running = false;
                self.timer1_deadline = None;
                self.timer2_deadline = None;
                self.next_sample = None;
                self.serial_at = None;
                self.sy_high = false;
                self.doab_high = false;
                self.docd_high = false;
                self.smpac_high = true;
                self.smpbd_high = true;
            }
        } else if pin.0 == self.ports.clock {
            // The master clock's level only gates the chip in hardware; the
            // board's event clock supplies the timing here.
        } else if pin.0 == self.ports.vcc.unwrap_or(u16::MAX) {
            self.vcc_high = high;
        } else if let Some(bit) = self.ports.data.iter().position(|&data| data == pin.0) {
            if high {
                self.bus |= 1 << bit;
            } else {
                self.bus &= !(1 << bit);
            }
        }
    }

    fn next_event(&self) -> Option<Tick> {
        self.next_sample
            .into_iter()
            .chain(self.serial_at)
            .chain(self.timer1_deadline)
            .chain(self.timer2_deadline)
            .min()
    }

    fn advance(&mut self, now: Tick) {
        self.advance_timers(now);
        let mut next = self.next_sample;
        while let Some(at) = next {
            if at > now {
                break;
            }
            self.start_sample(at);
            self.sample_index += 1;
            if self.playing() || now < self.tail_until {
                next = Some(self.sample_deadline(self.sample_index));
            } else {
                next = None;
                self.serial_at = None;
                self.sy_high = false;
                self.doab_high = false;
                self.docd_high = false;
                self.smpac_high = true;
                self.smpbd_high = true;
            }
        }
        self.next_sample = next;
        self.step_serial(now);
    }

    fn state(&self) -> PartState {
        PartState::Tone {
            sounding: self.powered() && self.playing(),
            hz: self.tone_hz(),
        }
    }

    fn audio_active(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_silent_sample_is_the_offset_binary_centre() {
        assert_eq!(Ymf262::encode(0.0), {
            let mut bits = [false; 16];
            bits[15] = true;
            bits
        });
    }
}

#[cfg(test)]
mod serial_probe {
    use super::*;

    fn ports() -> Ports {
        Ports {
            data: [0, 1, 2, 3, 4, 5, 6, 7],
            a0: 8,
            a1: 9,
            cs: 10,
            rd: 11,
            wr: 12,
            ic: 13,
            clock: 14,
            doab: 15,
            docd: 16,
            sy: 17,
            smpac: 18,
            smpbd: 19,
            irq: None,
            vcc: None,
        }
    }

    #[test]
    fn serial_words_round_trip() {
        let core = Core::new(ChipType::Ymf262, 14_318_180).unwrap();
        let mut part = Ymf262::new(ports(), core, 14_318_180);
        let levels = [0.25, -0.5, 0.1, 0.0];
        for (frame, level) in part.frames.iter_mut().zip(levels) {
            *frame = Ymf262::encode(level);
        }
        part.serial_index = 0;
        part.doab_high = part.frames[0][0];
        part.docd_high = part.frames[2][0];
        part.sy_high = false;
        part.smpac_high = true;
        part.smpbd_high = true;
        part.serial_at = Some(4 * part.clock_period());

        let mut seen = Vec::new();
        while let Some(at) = part.next_event() {
            part.advance(at);
            if part.sy_high {
                seen.push((
                    part.doab_high,
                    part.docd_high,
                    part.smpac_high,
                    part.smpbd_high,
                ));
            }
            if part.serial_at.is_none() && seen.len() >= 36 {
                break;
            }
        }
        assert_eq!(seen.len(), 36);
        for bit in 0..16 {
            assert_eq!(seen[bit].0, part.frames[0][bit], "A bit {bit}");
            assert_eq!(seen[bit].1, part.frames[2][bit], "C bit {bit}");
            assert_eq!(seen[18 + bit].0, part.frames[1][bit], "B bit {bit}");
            assert_eq!(seen[18 + bit].1, part.frames[3][bit], "D bit {bit}");
        }
        assert!(seen[15].2, "SMPAC is still high at the last A bit");
        assert!(!seen[16].2, "SMPAC falls after the A word");
        assert!(seen[33].3, "SMPBD is still high at the last B bit");
        assert!(!seen[34].3, "SMPBD falls after the B word");
    }
}
