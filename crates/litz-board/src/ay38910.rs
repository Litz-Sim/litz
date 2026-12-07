//! The General Instrument AY-3-8910 and its Yamaha YM2149 clone.
//!
//! The chip has no address pins in the usual sense. Three bus-control lines
//! (`BDIR`, `BC2`, `BC1`) select one of four operations, and the eight data
//! lines carry either a register number or a register value:
//!
//! | BDIR | BC2 | BC1 | operation |
//! |------|-----|-----|-----------|
//! | 0 | 0 | 1 | latch address |
//! | 1 | 0 | 0 | latch address |
//! | 1 | 1 | 1 | latch address |
//! | 1 | 1 | 0 | write data |
//! | 0 | 1 | 1 | read data |
//!
//! The three tone dividers, the 17-bit noise shift register and the envelope
//! generator are the MIT `psg` crate's job. This module is the pin-level chip
//! around it: the bus decode, the two 8-bit I/O ports, reset, power and the
//! analog output. The YM2149 differs only in its envelope DAC resolution and
//! in the `SEL` pin that halves the clock; `variant` selects the first, and
//! `clock` names the resulting rate directly.

use crate::{BuildError, audio::RATE_HZ, flatten::FlatPart};
use litz_core::{Drive, Level, Part, PartState, PinId, Tick};
use psg::{ChipType, PSG};

/// The pin numbers the chip's bus and ports live behind.
pub(crate) struct Ports {
    pub data: [u16; 8],
    pub bdir: u16,
    pub bc1: u16,
    pub bc2: u16,
    pub vcc: Option<u16>,
    pub reset: Option<u16>,
    pub out_a: Option<u16>,
    pub out_b: Option<u16>,
    pub out_c: Option<u16>,
    /// A convenience mix of the three outputs, for a board that sums them.
    pub audio: Option<u16>,
    pub io_a: Option<[u16; 8]>,
    pub io_b: Option<[u16; 8]>,
}

/// Build the engine from a manifest's pins.
pub fn build(part: &FlatPart) -> Result<Box<dyn Part>, BuildError> {
    let index = |name: &str| {
        part.pins
            .iter()
            .position(|candidate| candidate == name)
            .map(|pin| pin as u16)
    };
    let required = |name: &str| {
        index(name)
            .ok_or_else(|| BuildError::Message(format!("part {:?} has no {name} pin", part.id)))
    };
    let mut data = [0; 8];
    for (bit, pin) in data.iter_mut().enumerate() {
        *pin = required(&format!("D{bit}"))?;
    }
    let bank = |prefix: &str| {
        let mut pins = [0; 8];
        for (bit, pin) in pins.iter_mut().enumerate() {
            *pin = index(&format!("{prefix}{bit}"))?;
        }
        Some(pins)
    };
    let clock = part
        .attrs
        .get("clock")
        .and_then(|text| text.parse::<f64>().ok())
        .unwrap_or(1_789_772.0);
    let supply = part
        .attrs
        .get("supply")
        .and_then(|text| text.trim_end_matches(['V', 'v']).parse::<f32>().ok())
        .unwrap_or(5.0);
    let ym = matches!(
        part.attrs.get("variant").map(String::as_str),
        Some("ym" | "ym2149" | "YM2149")
    );
    let voices = new_voices(clock, ym).map_err(|_| {
        BuildError::Message(format!(
            "part {:?} asks for a {clock} Hz clock, above what the PSG core accepts at {RATE_HZ} Hz",
            part.id
        ))
    })?;
    Ok(Box::new(Ay38910 {
        ports: Ports {
            data,
            bdir: required("BDIR")?,
            bc1: required("BC1")?,
            bc2: required("BC2")?,
            vcc: index("VCC"),
            reset: index("/RESET").or_else(|| index("RESET")),
            out_a: index("OUTA").or_else(|| index("ANALOG A")),
            out_b: index("OUTB").or_else(|| index("ANALOG B")),
            out_c: index("OUTC").or_else(|| index("ANALOG C")),
            audio: index("AUDIO"),
            io_a: bank("IOA"),
            io_b: bank("IOB"),
        },
        voices,
        ym,
        clock,
        supply: supply.max(0.0),
        bus: 0,
        bc1_high: false,
        bc2_high: false,
        bdir_high: false,
        vcc_high: true,
        reset_high: true,
        selected: 0,
        registers: [0; 16],
        io_a_levels: [Level::HighZ; 8],
        io_b_levels: [Level::HighZ; 8],
        volts: [0.0; 4],
    }))
}

/// Three cores, one audible channel each. The real chip has one mixer and
/// three DAC outputs; running one muted core per channel reproduces those
/// outputs without duplicating the tone, noise and envelope generators.
fn new_voices(clock: f64, ym: bool) -> Result<Vec<PSG>, psg::Error> {
    let mut voices = Vec::with_capacity(3);
    for _ in 0..3 {
        let mut voice = PSG::new(clock, RATE_HZ)?;
        voice.set_chip_type(if ym { ChipType::YM } else { ChipType::AY });
        voices.push(voice);
    }
    Ok(voices)
}

pub struct Ay38910 {
    pub(crate) ports: Ports,
    voices: Vec<PSG>,
    ym: bool,
    clock: f64,
    supply: f32,
    bus: u8,
    bc1_high: bool,
    bc2_high: bool,
    bdir_high: bool,
    vcc_high: bool,
    reset_high: bool,
    selected: u8,
    /// The last value written to each register, for reads and for the state
    /// report. The core owns the synthesis; this is the register file.
    registers: [u8; 16],
    io_a_levels: [Level; 8],
    io_b_levels: [Level; 8],
    /// The volts each of the three DAC outputs and the summed `AUDIO` pin
    /// carry at the current sample.
    volts: [f32; 4],
}

impl Ay38910 {
    fn powered(&self) -> bool {
        self.vcc_high && self.reset_high
    }

    /// Decode the current bus-control combination. The chip reacts when the
    /// lines change, not on a clock edge, so every control write calls this.
    fn decode(&mut self) {
        if !self.reset_high {
            self.selected = 0;
            return;
        }
        let address = matches!(
            (self.bdir_high, self.bc2_high, self.bc1_high),
            (false, false, true) | (true, false, false) | (true, true, true)
        );
        let write = matches!(
            (self.bdir_high, self.bc2_high, self.bc1_high),
            (true, true, false)
        );
        if address {
            self.selected = self.bus & 0x0f;
        } else if write {
            let register = usize::from(self.selected);
            self.registers[register] = self.bus;
            for (index, voice) in self.voices.iter_mut().enumerate() {
                voice.set_register(self.selected, self.bus);
                // Keep only this core's channel audible. The other two share
                // the same noise and envelope state but feed nothing.
                for other in 0..3 {
                    if other != index {
                        voice.set_register(8 + other as u8, 0);
                    }
                }
            }
        }
    }

    fn reading(&self) -> bool {
        matches!(
            (self.bdir_high, self.bc2_high, self.bc1_high),
            (false, true, true)
        )
    }

    /// The byte a read presents. Registers 14 and 15 return the pin levels on
    /// input bits, not the last value written.
    fn read_byte(&self) -> u8 {
        match self.selected {
            14 => self.port_value(14, &self.io_a_levels),
            15 => self.port_value(15, &self.io_b_levels),
            _ => self.registers[usize::from(self.selected)],
        }
    }

    fn port_value(&self, register: u8, levels: &[Level; 8]) -> u8 {
        let direction = if register == 14 { 0x40 } else { 0x80 };
        let mut value = self.registers[usize::from(register)];
        if self.registers[7] & direction == 0 {
            for (bit, level) in levels.iter().enumerate() {
                if *level == Level::High {
                    value |= 1 << bit;
                } else {
                    value &= !(1 << bit);
                }
            }
        }
        value
    }
}

impl Part for Ay38910 {
    fn drive(&self, pin: PinId) -> Drive {
        if !self.powered() {
            return Drive::HIGH_Z;
        }
        if self.reading()
            && let Some(bit) = self.ports.data.iter().position(|&data| data == pin.0)
        {
            let value = self.read_byte();
            return Drive::strong(if value & (1 << bit) != 0 {
                Level::High
            } else {
                Level::Low
            });
        }
        if let Some(pins) = self.ports.io_a
            && let Some(bit) = pins.iter().position(|&candidate| candidate == pin.0)
            && self.registers[7] & 0x40 != 0
        {
            let value = self.registers[14];
            return Drive::strong(if value & (1 << bit) != 0 {
                Level::High
            } else {
                Level::Low
            });
        }
        if let Some(pins) = self.ports.io_b
            && let Some(bit) = pins.iter().position(|&candidate| candidate == pin.0)
            && self.registers[7] & 0x80 != 0
        {
            let value = self.registers[15];
            return Drive::strong(if value & (1 << bit) != 0 {
                Level::High
            } else {
                Level::Low
            });
        }
        Drive::HIGH_Z
    }

    fn set_pin(&mut self, pin: PinId, level: Level, _now: Tick) {
        let high = level == Level::High;
        if Some(pin.0) == self.ports.vcc {
            self.vcc_high = high;
        } else if Some(pin.0) == self.ports.reset {
            let falling = self.reset_high && !high;
            self.reset_high = high;
            if falling {
                self.registers = [0; 16];
                self.selected = 0;
                self.voices = new_voices(self.clock, self.ym)
                    .expect("the clock and sample rate were accepted at build time");
                self.volts = [0.0; 4];
            }
        } else if pin.0 == self.ports.bdir {
            self.bdir_high = high;
            self.decode();
        } else if pin.0 == self.ports.bc1 {
            self.bc1_high = high;
            self.decode();
        } else if pin.0 == self.ports.bc2 {
            self.bc2_high = high;
            self.decode();
        } else if let Some(bit) = self.ports.data.iter().position(|&data| data == pin.0) {
            if high {
                self.bus |= 1 << bit;
            } else {
                self.bus &= !(1 << bit);
            }
        } else if let Some(pins) = self.ports.io_a
            && let Some(bit) = pins.iter().position(|&candidate| candidate == pin.0)
        {
            self.io_a_levels[bit] = level;
        } else if let Some(pins) = self.ports.io_b
            && let Some(bit) = pins.iter().position(|&candidate| candidate == pin.0)
        {
            self.io_b_levels[bit] = level;
        }
    }

    fn state(&self) -> PartState {
        let period = u32::from(self.registers[0]) | (u32::from(self.registers[1] & 0x0f) << 8);
        let audible = period > 0
            && (self.registers[7] & 0x01 == 0)
            && (self.registers[8] & 0x1f != 0)
            && self.powered();
        let hz = if period == 0 {
            0
        } else {
            (self.clock / (16.0 * f64::from(period))).round() as u32
        };
        PartState::Tone {
            sounding: audible,
            hz,
        }
    }

    fn analog(&self, pin: PinId) -> Option<f32> {
        if !self.powered() {
            return None;
        }
        let index = if Some(pin.0) == self.ports.audio {
            3
        } else if Some(pin.0) == self.ports.out_a {
            0
        } else if Some(pin.0) == self.ports.out_b {
            1
        } else if Some(pin.0) == self.ports.out_c {
            2
        } else {
            return None;
        };
        Some(self.volts[index])
    }

    fn audio_source(&self, pin: PinId) -> Option<f32> {
        self.analog(pin)
    }

    fn audio_advance(&mut self, _period_ns: u32) {
        if !self.powered() {
            self.volts = [0.0; 4];
            return;
        }
        let mut sum = 0.0f32;
        for index in 0..3 {
            let (left, right) = self.voices[index].render();
            let level = ((left + right) * 0.5) as f32;
            sum += level;
            // Each output sits around the middle of the supply. A coupling
            // capacitor, an amplifier and the audio graph see a real swing.
            self.volts[index] =
                (self.supply / 2.0 + level * self.supply * 0.4).clamp(0.0, self.supply);
        }
        self.volts[3] = (self.supply / 2.0 + sum * self.supply * 0.25).clamp(0.0, self.supply);
    }

    fn audio_active(&self) -> bool {
        true
    }
}
