//! The Yamaha YM2612 (OPN2) and its CMOS twin, the YM3438 (OPN2C).
//!
//! Six four-operator channels, eight algorithms, a sine LFO, two timers and,
//! unlike the rest of the OPN family, an on-chip stereo DAC. The FM arithmetic
//! comes from the BSD-licensed `ymfm` OPN2 cores; this module is the pin-level
//! bus, reset, timers and the two analog outputs around it.
//!
//! The YM2612's mixer truncates each channel to nine bits and drops the lower
//! bits of the sum, which is where the instrument's ladder distortion comes
//! from; `ymfm` reproduces that path, including the small discontinuity the
//! resistor string adds at the sign change. The YM3438 uses the same core with
//! its own, cleaner DAC. Both parts run the core at its oversampled rate and
//! average the samples that fall in one 48 kHz frame.

use crate::{BuildError, flatten::FlatPart, ymfm::Core};
use litz_core::{Drive, Level, Part, PartState, PinId, Tick};
use ymfm_sys::ffi::ChipType;

/// The status byte's timer bits. Bit 7 is busy; the model has no wait states.
const STATUS_TIMER_A: u8 = 0x01;
const STATUS_TIMER_B: u8 = 0x02;
const STATUS_IRQ: u8 = 0x80;

/// The pin numbers the chip's bus and outputs live behind.
pub(crate) struct Ports {
    data: [u16; 8],
    a0: u16,
    a1: u16,
    cs: u16,
    rd: u16,
    wr: u16,
    ic: u16,
    clock: u16,
    left: u16,
    right: u16,
    irq: Option<u16>,
    vcc: Option<u16>,
}

pub fn build(part: &FlatPart, cmos: bool) -> Result<Box<dyn Part>, BuildError> {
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
        .map_or(7_670_445, |hz| {
            hz.round().clamp(1.0, f64::from(u32::MAX)) as u32
        });
    let supply = part
        .attrs
        .get("supply")
        .and_then(|text| text.trim().trim_end_matches(['V', 'v']).parse::<f32>().ok())
        .unwrap_or(5.0);
    let kind = if cmos {
        ChipType::Ym3438
    } else {
        ChipType::Ym2612
    };
    let core = Core::new(kind, clock).ok_or_else(|| {
        BuildError::Message(format!(
            "part {:?} could not start an OPN2 at {clock} Hz",
            part.id
        ))
    })?;
    Ok(Box::new(Ym2612::new(
        Ports {
            data,
            a0: index("A0")?,
            a1: index("A1")?,
            cs: index("CS")?,
            rd: index("RD")?,
            wr: index("WR")?,
            ic: index("IC")?,
            clock: index("CLK")?,
            left: index("MOL")?,
            right: index("MOR")?,
            irq: optional("IRQ"),
            vcc: optional("VCC").or_else(|| optional("VDD")),
        },
        core,
        clock,
        supply,
    )))
}

/// One OPN2 with its bus, timers and stereo output.
pub struct Ym2612 {
    ports: Ports,
    core: Core,
    clock_hz: u32,
    supply: f32,
    vcc_high: bool,
    ic_high: bool,
    cs_low: bool,
    rd_low: bool,
    wr_high: bool,
    a0_high: bool,
    a1_high: bool,
    bus: u8,
    address: [u8; 2],
    /// The last value written to each address of both register banks.
    registers: [[u8; 0x100]; 2],
    /// Timer A is ten bits, timer B eight, both counting down from their
    /// preset at the chip's documented 80.8 µs and 323 µs steps.
    timer_a_preset: u16,
    timer_b_preset: u8,
    timer_a_running: bool,
    timer_b_running: bool,
    timer_a_deadline: Option<Tick>,
    timer_b_deadline: Option<Tick>,
    timer_a_enable: bool,
    timer_b_enable: bool,
    status: u8,
    volts: [f32; 2],
}

impl Ym2612 {
    #[allow(clippy::too_many_arguments)] // One argument per pin, as the builder reads them.
    fn new(ports: Ports, core: Core, clock_hz: u32, supply: f32) -> Self {
        Self {
            ports,
            core,
            clock_hz,
            supply: supply.max(0.0),
            vcc_high: true,
            ic_high: true,
            cs_low: true,
            rd_low: false,
            wr_high: true,
            a0_high: false,
            a1_high: false,
            bus: 0,
            address: [0; 2],
            registers: [[0; 0x100]; 2],
            timer_a_preset: 0,
            timer_b_preset: 0,
            timer_a_running: false,
            timer_b_running: false,
            timer_a_deadline: None,
            timer_b_deadline: None,
            timer_a_enable: false,
            timer_b_enable: false,
            status: 0,
            volts: [supply / 2.0; 2],
        }
    }

    fn powered(&self) -> bool {
        self.vcc_high && self.ic_high
    }

    fn write_now(&mut self, now: Tick) {
        if !self.powered() || !self.cs_low {
            return;
        }
        let bank = usize::from(self.a1_high);
        let offset = (bank as u32) * 2;
        if self.a0_high {
            let register = self.address[bank];
            self.registers[bank][usize::from(register)] = self.bus;
            self.core.write(offset + 1, self.bus);
            match register {
                0x24 => self.timer_a_preset = (self.timer_a_preset & 0x300) | u16::from(self.bus),
                0x25 => {
                    self.timer_a_preset =
                        (self.timer_a_preset & 0xff) | (u16::from(self.bus & 0x03) << 8)
                }
                0x26 => self.timer_b_preset = self.bus,
                0x27 => self.write_timer_control(self.bus, now),
                _ => {}
            }
        } else {
            self.address[bank] = self.bus;
            self.core.write(offset, self.bus);
        }
    }

    /// OPN2 timer control at 0x27: bits 0/1 load A/B, bits 2/3 enable their
    /// expiry into IRQ, bits 4/5 reset the flags and stop both.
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
        self.timer_a_enable = value & 0x04 != 0;
        self.timer_b_enable = value & 0x08 != 0;
        let load_a = value & 0x01 != 0;
        let load_b = value & 0x02 != 0;
        if load_a && !self.timer_a_running {
            let steps = u64::from(1024 - self.timer_a_preset);
            self.timer_a_deadline = Some(now.saturating_add(steps * 80_800));
        } else if !load_a {
            self.timer_a_deadline = None;
        }
        if load_b && !self.timer_b_running {
            let steps = u64::from(256 - u16::from(self.timer_b_preset));
            self.timer_b_deadline = Some(now.saturating_add(steps * 323_000));
        } else if !load_b {
            self.timer_b_deadline = None;
        }
        self.timer_a_running = load_a;
        self.timer_b_running = load_b;
        if self.status & (STATUS_TIMER_A | STATUS_TIMER_B) == 0 {
            self.status &= !STATUS_IRQ;
        }
    }

    fn advance_timers(&mut self, now: Tick) {
        if let Some(at) = self.timer_a_deadline
            && at <= now
        {
            self.status |= STATUS_TIMER_A;
            if self.timer_a_enable {
                self.status |= STATUS_IRQ;
            }
            self.timer_a_deadline = None;
        }
        if let Some(at) = self.timer_b_deadline
            && at <= now
        {
            self.status |= STATUS_TIMER_B;
            if self.timer_b_enable {
                self.status |= STATUS_IRQ;
            }
            self.timer_b_deadline = None;
        }
    }

    fn read_byte(&self) -> Option<u8> {
        if !self.cs_low || !self.rd_low || !self.a0_high {
            return None;
        }
        Some(self.status)
    }

    fn tone_hz(&self) -> u32 {
        for channel in 0..6 {
            let bank = channel / 3;
            let offset = channel % 3;
            if self.registers[bank][0x28 + offset] & 0xf0 == 0 {
                continue;
            }
            let high = self.registers[bank][0xA4 + offset];
            let low = self.registers[bank][0xA0 + offset];
            let fnum = u64::from(low) | (u64::from(high & 0x07) << 8);
            let block = u32::from((high >> 3) & 0x07);
            let denominator = 144.0 * 2f64.powi(21 - block as i32);
            return (fnum as f64 * f64::from(self.clock_hz) / denominator).round() as u32;
        }
        0
    }
}

impl Part for Ym2612 {
    fn drive(&self, pin: PinId) -> Drive {
        if Some(pin.0) == self.ports.irq {
            return if self.powered() && self.status & STATUS_IRQ != 0 {
                Drive::weak(Level::Low)
            } else {
                Drive::HIGH_Z
            };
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
                self.address = [0; 2];
                self.status = 0;
                self.timer_a_running = false;
                self.timer_b_running = false;
                self.timer_a_deadline = None;
                self.timer_b_deadline = None;
            }
        } else if pin.0 == self.ports.clock {
            // The board's event clock supplies the timing; the pin only gates
            // the chip in hardware.
        } else if pin.0 == self.ports.vcc.unwrap_or(u16::MAX) {
            self.vcc_high = high;
            if !self.powered() {
                self.volts = [0.0; 2];
            }
        } else if let Some(bit) = self.ports.data.iter().position(|&data| data == pin.0) {
            if high {
                self.bus |= 1 << bit;
            } else {
                self.bus &= !(1 << bit);
            }
        }
    }

    fn next_event(&self) -> Option<Tick> {
        self.timer_a_deadline
            .into_iter()
            .chain(self.timer_b_deadline)
            .min()
    }

    fn advance(&mut self, now: Tick) {
        self.advance_timers(now);
    }

    fn state(&self) -> PartState {
        PartState::Tone {
            sounding: self.powered() && self.tone_hz() > 0,
            hz: self.tone_hz(),
        }
    }

    fn analog(&self, pin: PinId) -> Option<f32> {
        if pin.0 == self.ports.left {
            Some(self.volts[0])
        } else if pin.0 == self.ports.right {
            Some(self.volts[1])
        } else {
            None
        }
    }

    fn audio_source(&self, pin: PinId) -> Option<f32> {
        self.analog(pin)
    }

    fn audio_advance(&mut self, _period_ns: u32) {
        if !self.powered() {
            self.volts = [0.0; 2];
            return;
        }
        let [left, right] = self.core.render();
        for (volts, level) in self.volts.iter_mut().zip([left, right]) {
            *volts = (self.supply / 2.0 + level * self.supply * 0.4).clamp(0.0, self.supply);
        }
    }

    fn audio_active(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_keyed_patch_produces_signal() {
        let mut core = Core::new(ChipType::Ym2612, 7_670_445).unwrap();
        let mut write = |address: u8, value: u8| {
            core.write(0, address);
            core.write(1, value);
        };
        write(0x22, 0x00);
        write(0x27, 0x00);
        write(0x2b, 0x80);
        for operator in [0x30, 0x34, 0x38, 0x3c] {
            for (register, value) in [
                (0x00, 0x01),
                (0x10, 0x00),
                (0x20, 0x1f),
                (0x30, 0x00),
                (0x40, 0x00),
                (0x50, 0x0f),
                (0x60, 0x00),
            ] {
                write(operator + register, value);
            }
        }
        write(0xb0, 0x07);
        write(0xb4, 0xc0);
        write(0xa4, 0x24);
        write(0xa0, 0x3b);
        write(0x28, 0xf0);
        let mut low = f32::INFINITY;
        let mut high = f32::NEG_INFINITY;
        for index in 0..20_000 {
            let [left, right] = core.render();
            let level = left.abs().max(right.abs());
            if index > 5_000 {
                low = low.min(level);
                high = high.max(level);
            }
        }
        assert!(
            high - low > 0.01,
            "the output stays between {low} and {high}"
        );
    }

    #[test]
    fn the_frequency_registers_name_a440() {
        let core = Core::new(ChipType::Ym2612, 7_670_445).unwrap();
        let ports = Ports {
            data: [0, 1, 2, 3, 4, 5, 6, 7],
            a0: 8,
            a1: 9,
            cs: 10,
            rd: 11,
            wr: 12,
            ic: 13,
            clock: 14,
            left: 15,
            right: 16,
            irq: None,
            vcc: None,
        };
        let mut part = Ym2612::new(ports, core, 7_670_445, 5.0);
        part.registers[0][0xA4] = 0x24;
        part.registers[0][0xA0] = 0x3b;
        part.registers[0][0x28] = 0xF0;
        assert_eq!(part.tone_hz(), 440);
    }
}
