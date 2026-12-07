//! The Yamaha YM2151, OPM.
//!
//! Eight four-operator channels, eight algorithms, a sine LFO, noise, two
//! timers and stereo output. The FM arithmetic is the BSD-licensed `ymfm`
//! OPM core; this module is the bus, reset, timers and the serial DAC port
//! around it.
//!
//! The chip has no DAC. Each native sample becomes two sixteen-bit words,
//! right channel first, on `SO`: three ignored bits, a ten-bit offset-binary
//! mantissa and a three-bit exponent, least significant bit first. `PHI1`
//! clocks the bits at half the master clock; `SH1` is high for the right word
//! and `SH2` for the left, and their falling edges latch a YM3012. Wire
//! `SH1` to `SAM1` and `SH2` to `SAM2` for channel 1 = right, or cross them
//! for channel 1 = left.

use crate::{BuildError, flatten::FlatPart, ym3812::encode_sample, ymfm::Core};
use litz_core::{Drive, Level, Part, PartState, PinId, Tick};
use ymfm_sys::ffi::ChipType;

/// The status byte's timer bits. Bit 7 is busy; the model has no wait states.
const STATUS_TIMER_A: u8 = 0x01;
const STATUS_TIMER_B: u8 = 0x02;
const STATUS_IRQ: u8 = 0x80;

/// The pin numbers the chip's bus and DAC port live behind.
pub(crate) struct Ports {
    data: [u16; 8],
    a0: u16,
    cs: u16,
    rd: u16,
    wr: u16,
    ic: u16,
    clock: u16,
    so: u16,
    phi1: u16,
    sh1: u16,
    sh2: u16,
    ct1: u16,
    ct2: u16,
    irq: Option<u16>,
    vcc: Option<u16>,
}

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
        .map_or(3_579_545, |hz| {
            hz.round().clamp(1.0, f64::from(u32::MAX)) as u32
        });
    let core = Core::new(ChipType::Ym2151, clock).ok_or_else(|| {
        BuildError::Message(format!(
            "part {:?} could not start a YM2151 at {clock} Hz",
            part.id
        ))
    })?;
    Ok(Box::new(Ym2151::new(
        Ports {
            data,
            a0: index("A0")?,
            cs: index("CS")?,
            rd: index("RD")?,
            wr: index("WR")?,
            ic: index("IC")?,
            clock: index("CLK")?,
            so: index("SO")?,
            phi1: index("PHI1")?,
            sh1: index("SH1")?,
            sh2: index("SH2")?,
            ct1: index("CT1")?,
            ct2: index("CT2")?,
            irq: optional("IRQ"),
            vcc: optional("VDD").or_else(|| optional("VCC")),
        },
        core,
        clock,
    )))
}

/// One YM2151 with its bus, timers and serial DAC stream.
pub struct Ym2151 {
    ports: Ports,
    core: Core,
    clock_hz: u32,
    vcc_high: bool,
    ic_high: bool,
    cs_low: bool,
    rd_low: bool,
    wr_high: bool,
    a0_high: bool,
    bus: u8,
    address: u8,
    /// The last value written to each register, for the state report.
    registers: [u8; 0x100],
    /// Ticks of sample 0 and the index of the next native sample.
    epoch: Tick,
    sample_index: u64,
    next_sample: Option<Tick>,
    /// The next `PHI1` clock, from 0 to 31, and its next edge.
    serial_index: u8,
    serial_at: Option<Tick>,
    /// Right and left words, in the order the chip sends them.
    frames: [[bool; 16]; 2],
    so_high: bool,
    phi1_high: bool,
    sh1_high: bool,
    sh2_high: bool,
    timer_a_preset: u16,
    timer_b_preset: u8,
    timer_a_running: bool,
    timer_b_running: bool,
    timer_a_deadline: Option<Tick>,
    timer_b_deadline: Option<Tick>,
    status: u8,
}

impl Ym2151 {
    fn new(ports: Ports, core: Core, clock_hz: u32) -> Self {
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
            bus: 0,
            address: 0,
            registers: [0; 0x100],
            epoch: 0,
            sample_index: 0,
            next_sample: None,
            serial_index: 0,
            serial_at: None,
            frames: [[false; 16]; 2],
            so_high: false,
            phi1_high: false,
            sh1_high: false,
            sh2_high: false,
            timer_a_preset: 0,
            timer_b_preset: 0,
            timer_a_running: false,
            timer_b_running: false,
            timer_a_deadline: None,
            timer_b_deadline: None,
            status: 0,
        }
    }

    fn powered(&self) -> bool {
        self.vcc_high && self.ic_high
    }

    /// The chip's native sample rate is the master clock divided by 64.
    fn sample_rate(&self) -> u32 {
        (self.clock_hz / 64).max(1)
    }

    fn clock_period(&self) -> Tick {
        (litz_core::TICKS_PER_SEC / u64::from(self.clock_hz.max(1))).max(1)
    }

    fn sample_deadline(&self, index: u64) -> Tick {
        self.epoch.saturating_add(
            (u128::from(index) * u128::from(litz_core::TICKS_PER_SEC)
                / u128::from(self.sample_rate())) as Tick,
        )
    }

    fn playing(&self) -> bool {
        (0..8).any(|channel| self.registers[0x08 + channel] & 0x78 != 0)
    }

    fn note_activity(&mut self, now: Tick) {
        if self.next_sample.is_none() {
            self.epoch = now;
            self.sample_index = 0;
            self.next_sample = Some(now);
        }
    }

    fn write_now(&mut self, now: Tick) {
        if !self.powered() || !self.cs_low {
            return;
        }
        if self.a0_high {
            self.registers[usize::from(self.address)] = self.bus;
            self.core.write(1, self.bus);
            match self.address {
                0x08..=0x0f => {
                    // Bits 3 to 6 key the channel's four operators.
                    if self.bus & 0x78 != 0 {
                        self.note_activity(now);
                    }
                }
                0x14 => {
                    self.timer_a_preset =
                        (self.timer_a_preset & 0xff) | (u16::from(self.bus & 0x03) << 8)
                }
                0x15 => self.timer_a_preset = (self.timer_a_preset & 0x300) | u16::from(self.bus),
                0x16 => self.timer_b_preset = self.bus,
                0x17 => self.write_timer_control(self.bus, now),
                _ => {}
            }
        } else {
            self.address = self.bus;
            self.core.write(0, self.bus);
        }
    }

    /// Timer control at 0x17: bits 0/1 load A/B, bits 2/3 enable their expiry
    /// into IRQ, bits 4/5 reset the flags and stop both.
    fn write_timer_control(&mut self, value: u8, now: Tick) {
        if value & 0x10 != 0 {
            self.status &= !STATUS_TIMER_A;
            self.timer_a_running = false;
            self.timer_a_deadline = None;
        }
        if value & 0x20 != 0 {
            self.status &= !STATUS_TIMER_B;
            self.timer_b_running = false;
            self.timer_b_deadline = None;
        }
        let load_a = value & 0x01 != 0;
        let load_b = value & 0x02 != 0;
        if load_a && !self.timer_a_running {
            let steps = u64::from(1024 - self.timer_a_preset);
            self.timer_a_deadline = Some(now.saturating_add(steps * 10_100));
        } else if !load_a {
            self.timer_a_deadline = None;
        }
        if load_b && !self.timer_b_running {
            let steps = u64::from(256 - u16::from(self.timer_b_preset));
            self.timer_b_deadline = Some(now.saturating_add(steps * 160_000));
        } else if !load_b {
            self.timer_b_deadline = None;
        }
        self.timer_a_running = load_a;
        self.timer_b_running = load_b;
    }

    fn advance_timers(&mut self, now: Tick) {
        if let Some(at) = self.timer_a_deadline
            && at <= now
        {
            self.status |= STATUS_TIMER_A | STATUS_IRQ;
            self.timer_a_deadline = None;
        }
        if let Some(at) = self.timer_b_deadline
            && at <= now
        {
            self.status |= STATUS_TIMER_B | STATUS_IRQ;
            self.timer_b_deadline = None;
        }
    }

    fn read_byte(&self) -> Option<u8> {
        if !self.cs_low || !self.rd_low {
            return None;
        }
        Some(self.status)
    }

    /// Start the serial frame for `at`, with the first right-channel bit
    /// already on `SO` and `SH1` high.
    fn start_sample(&mut self, at: Tick) {
        let sample = self.core.render_native();
        self.frames[0] = encode_sample((sample[1] * 32_767.0) as i32);
        self.frames[1] = encode_sample((sample[0] * 32_767.0) as i32);
        self.serial_index = 0;
        self.so_high = self.frames[0][0];
        self.phi1_high = false;
        self.sh1_high = true;
        self.sh2_high = false;
        self.serial_at = Some(at.saturating_add(self.clock_period()));
    }

    /// Advance the `PHI1`/`SH1`/`SH2`/`SO` state machine up to `now`.
    fn step_serial(&mut self, now: Tick) {
        while let Some(at) = self.serial_at {
            if at > now {
                break;
            }
            let half = self.clock_period();
            if !self.phi1_high {
                self.phi1_high = true;
                self.serial_at = Some(at.saturating_add(half));
                continue;
            }
            self.phi1_high = false;
            let finished = self.serial_index;
            self.serial_index += 1;
            if finished == 15 {
                self.sh1_high = false;
                self.sh2_high = true;
            } else if finished == 31 {
                self.sh2_high = false;
            }
            if self.serial_index < 16 {
                self.so_high = self.frames[0][usize::from(self.serial_index)];
            } else if self.serial_index < 32 {
                self.so_high = self.frames[1][usize::from(self.serial_index - 16)];
            }
            if self.serial_index >= 32 {
                self.sh1_high = false;
                self.sh2_high = false;
                self.serial_at = None;
            } else {
                self.serial_at = Some(at.saturating_add(half));
            }
        }
    }

    /// The OPM key code and fraction of channel 0, folded into hertz.
    fn tone_hz(&self) -> u32 {
        for channel in 0..8 {
            if self.registers[0x08 + channel] & 0x78 == 0 {
                continue;
            }
            let kc = self.registers[0x28 + channel];
            let kf = (self.registers[0x30 + channel] >> 2) & 0x3f;
            let block = u32::from(kc >> 4);
            let note = u32::from(kc & 0x0f);
            // The key code skips four values per octave; remove the gaps
            // before treating it as a semitone number.
            let semitone = note - (note >> 2);
            let fraction = f64::from(kf) / 64.0;
            let step = 41_568.0 * 2f64.powf((f64::from(semitone) + fraction) / 12.0)
                / 2f64.powi(7 - block as i32);
            let hz = step * f64::from(self.sample_rate()) / 1_048_576.0;
            return hz.round() as u32;
        }
        0
    }
}

impl Part for Ym2151 {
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
        if pin.0 == self.ports.ct1 || pin.0 == self.ports.ct2 {
            let bit = if pin.0 == self.ports.ct1 { 6 } else { 7 };
            return Drive::strong(if self.registers[0x1b] & (1 << bit) != 0 {
                Level::High
            } else {
                Level::Low
            });
        }
        let serial = if pin.0 == self.ports.so {
            Some(self.so_high)
        } else if pin.0 == self.ports.phi1 {
            Some(self.phi1_high)
        } else if pin.0 == self.ports.sh1 {
            Some(self.sh1_high)
        } else if pin.0 == self.ports.sh2 {
            Some(self.sh2_high)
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
        } else if pin.0 == self.ports.ic {
            let falling = self.ic_high && !high;
            self.ic_high = high;
            if falling {
                self.core.reset();
                self.registers = [0; 0x100];
                self.address = 0;
                self.status = 0;
                self.timer_a_running = false;
                self.timer_b_running = false;
                self.timer_a_deadline = None;
                self.timer_b_deadline = None;
                self.next_sample = None;
                self.serial_at = None;
                self.so_high = false;
                self.phi1_high = false;
                self.sh1_high = false;
                self.sh2_high = false;
            }
        } else if pin.0 == self.ports.clock {
            // The board's event clock supplies the timing.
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
            .chain(self.timer_a_deadline)
            .chain(self.timer_b_deadline)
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
            if self.playing() {
                next = Some(self.sample_deadline(self.sample_index));
            } else {
                next = None;
                self.serial_at = None;
                self.phi1_high = false;
                self.sh1_high = false;
                self.sh2_high = false;
                self.so_high = false;
            }
        }
        self.next_sample = next;
        self.step_serial(now);
    }

    fn state(&self) -> PartState {
        let hz = self.tone_hz();
        PartState::Tone {
            sounding: self.powered() && hz > 0,
            hz,
        }
    }

    fn audio_active(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ports() -> Ports {
        Ports {
            data: [0, 1, 2, 3, 4, 5, 6, 7],
            a0: 8,
            cs: 9,
            rd: 10,
            wr: 11,
            ic: 12,
            clock: 13,
            so: 14,
            phi1: 15,
            sh1: 16,
            sh2: 17,
            ct1: 18,
            ct2: 19,
            irq: None,
            vcc: None,
        }
    }

    #[test]
    fn kc_4a_is_a440() {
        let core = Core::new(ChipType::Ym2151, 3_579_545).unwrap();
        let mut part = Ym2151::new(ports(), core, 3_579_545);
        part.registers[0x08] = 0x78;
        part.registers[0x28] = 0x4a;
        assert_eq!(part.tone_hz(), 440);
    }

    #[test]
    fn the_serial_frame_carries_right_then_left() {
        let core = Core::new(ChipType::Ym2151, 3_579_545).unwrap();
        let mut part = Ym2151::new(ports(), core, 3_579_545);
        part.frames[0] = encode_sample(4096);
        part.frames[1] = encode_sample(-4096);
        part.serial_index = 0;
        part.so_high = part.frames[0][0];
        part.phi1_high = false;
        part.sh1_high = true;
        part.sh2_high = false;
        part.serial_at = Some(part.clock_period());

        let mut seen = Vec::new();
        while let Some(at) = part.next_event() {
            part.advance(at);
            if part.phi1_high {
                seen.push((part.so_high, part.sh1_high, part.sh2_high));
            }
            if part.serial_at.is_none() && seen.len() >= 32 {
                break;
            }
        }
        assert_eq!(seen.len(), 32);
        for bit in 0..16 {
            assert_eq!(seen[bit].0, part.frames[0][bit], "right bit {bit}");
            assert_eq!(seen[16 + bit].0, part.frames[1][bit], "left bit {bit}");
        }
        assert!(seen[15].1, "SH1 is high through the right word");
        assert!(!seen[16].1, "SH1 falls at the word boundary");
        assert!(!seen[15].2, "SH2 is low through the right word");
        assert!(seen[16].2, "SH2 rises at the word boundary");
        assert!(seen[31].2, "SH2 is high through the left word");
    }
}
