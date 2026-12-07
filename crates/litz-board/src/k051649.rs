//! The Konami K051649, known as the SCC, and its K052539 twin, the SCC+.
//!
//! Five wavetable channels playing 32-byte signed waveforms. The sound
//! arithmetic comes from the BSD-licensed `chipstream` core; this module is
//! the memory-mapped bus, the reset line and the summed analog output around
//! it. In the SCC channels 4 and 5 share one waveform; the SCC+ gives every
//! channel its own.
//!
//! The register window follows the MSX mapping: `0x00` to `0x7f` write the
//! waveform of channels 1 to 4, `0x80` to `0x89` the five twelve-bit
//! frequencies, `0x8a` to `0x8e` the volumes, `0x8f` the key-on mask and
//! `0xe0` the test register. The SCC+'s second waveform bank appears at the
//! same addresses when `A8` is high.

use crate::{BuildError, flatten::FlatPart, stream::Clocked};
use chipstream::chip::{ChipRegisterWrite, K051649 as Core};
use litz_core::{Drive, Level, Part, PartState, PinId, Tick};
use soundlog::chip::Scc1Spec;

pub(crate) struct Ports {
    data: [u16; 8],
    address: [u16; 8],
    a8: Option<u16>,
    cs: u16,
    rd: Option<u16>,
    wr: u16,
    clock: u16,
    reset: Option<u16>,
    audio: u16,
    vcc: Option<u16>,
}

pub fn build(part: &FlatPart, plus: bool) -> Result<Box<dyn Part>, BuildError> {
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
    let mut address = [0; 8];
    for (bit, pin) in address.iter_mut().enumerate() {
        *pin = required(&format!("A{bit}"))?;
    }
    let clock = part
        .attrs
        .get("clock")
        .and_then(|text| text.parse::<u32>().ok())
        .unwrap_or(3_579_545);
    let supply = part
        .attrs
        .get("supply")
        .and_then(|text| text.trim_end_matches(['V', 'v']).parse::<f32>().ok())
        .unwrap_or(5.0);
    let core = Core::with_k052539(clock, plus).map_err(|_| {
        BuildError::Message(format!(
            "part {:?} asks for a {clock} Hz SCC clock",
            part.id
        ))
    })?;
    Ok(Box::new(K051649 {
        ports: Ports {
            data,
            address,
            a8: index("A8"),
            cs: required("CS")?,
            rd: index("RD"),
            wr: required("WR")?,
            clock: required("CLK")?,
            reset: index("RESET"),
            audio: required("AUDIO")?,
            vcc: index("VDD").or_else(|| index("VCC")),
        },
        core: Clocked::new(core),
        plus,
        clock,
        supply: supply.max(0.0),
        vcc_high: true,
        cs_low: true,
        write_low: false,
        a8_high: false,
        bus: u8::MAX,
        address_bus: 0,
        registers: [[0; 2]; 5],
        volumes: [15; 5],
        keys: 0,
        wave: [0; 0xa0],
        wave_hi: [0; 0xa0],
        volts: supply / 2.0,
    }))
}

pub struct K051649 {
    pub(crate) ports: Ports,
    core: Clocked<Core>,
    plus: bool,
    clock: u32,
    supply: f32,
    vcc_high: bool,
    cs_low: bool,
    write_low: bool,
    a8_high: bool,
    bus: u8,
    address_bus: u8,
    /// Frequency registers and volumes, for the state report.
    registers: [[u8; 2]; 5],
    volumes: [u8; 5],
    keys: u8,
    /// Waveform RAM, for the read path. The SCC+ has a second bank.
    wave: [u8; 0xa0],
    wave_hi: [u8; 0xa0],
    volts: f32,
}

impl K051649 {
    fn powered(&self) -> bool {
        self.vcc_high
    }

    fn write_register(&mut self, port: u8, register: u8, value: u8) {
        self.core.write(ChipRegisterWrite::Scc1(Scc1Spec {
            port,
            register,
            value,
        }));
    }

    fn write_now(&mut self) {
        if !self.powered() || !self.cs_low {
            return;
        }
        let address = self.address_bus;
        if self.plus && self.a8_high {
            // The second waveform bank: all five channels, no registers.
            self.wave_hi[usize::from(address)] = self.bus;
            self.write_register(4, address, self.bus);
            return;
        }
        match address {
            0x00..=0x7f => {
                self.wave[usize::from(address)] = self.bus;
                self.write_register(0, address, self.bus);
            }
            0x80..=0x89 => {
                let channel = usize::from((address - 0x80) / 2);
                if (address - 0x80).is_multiple_of(2) {
                    self.registers[channel][0] = self.bus;
                } else {
                    self.registers[channel][1] = self.bus & 0x0f;
                }
                self.write_register(1, address - 0x80, self.bus);
            }
            0x8a..=0x8e => {
                let channel = usize::from(address - 0x8a);
                self.volumes[channel] = self.bus & 0x0f;
                self.write_register(2, address - 0x8a, self.bus);
            }
            0x8f => {
                self.keys = self.bus & 0x1f;
                self.write_register(3, 0, self.bus);
            }
            0xe0..=0xff => self.write_register(5, 0, self.bus),
            _ => {}
        }
    }

    fn channel_hz(&self, channel: usize) -> u32 {
        let frequency = u16::from(self.registers[channel][0])
            | (u16::from(self.registers[channel][1] & 0x0f) << 8);
        if frequency <= 8 {
            return 0;
        }
        (f64::from(self.clock) / (32.0 * (f64::from(frequency) + 1.0))).round() as u32
    }

    fn tone_hz(&self) -> u32 {
        for channel in 0..5 {
            if self.keys & (1 << channel) != 0 {
                return self.channel_hz(channel);
            }
        }
        0
    }
}

impl Part for K051649 {
    fn drive(&self, pin: PinId) -> Drive {
        if !self.powered() || !self.cs_low || self.ports.rd != Some(pin.0) {
            return Drive::HIGH_Z;
        }
        let Some(bit) = self.ports.data.iter().position(|&data| data == pin.0) else {
            return Drive::HIGH_Z;
        };
        let byte = if self.plus && self.a8_high {
            self.wave_hi[usize::from(self.address_bus)]
        } else if self.address_bus < 0x80 {
            self.wave[usize::from(self.address_bus)]
        } else {
            0xff
        };
        Drive::strong(if byte & (1 << bit) != 0 {
            Level::High
        } else {
            Level::Low
        })
    }

    fn set_pin(&mut self, pin: PinId, level: Level, _now: Tick) {
        let high = level == Level::High;
        if let Some(bit) = self.ports.data.iter().position(|&data| data == pin.0) {
            if high {
                self.bus |= 1 << bit;
            } else {
                self.bus &= !(1 << bit);
            }
        } else if let Some(bit) = self.ports.address.iter().position(|&a| a == pin.0) {
            if high {
                self.address_bus |= 1 << bit;
            } else {
                self.address_bus &= !(1 << bit);
            }
        } else if pin.0 == self.ports.a8.unwrap_or(u16::MAX) {
            self.a8_high = high;
        } else if pin.0 == self.ports.cs {
            self.cs_low = !high;
        } else if pin.0 == self.ports.wr {
            let falling = !self.write_low && !high;
            self.write_low = !high;
            if falling {
                self.write_now();
            }
        } else if pin.0 == self.ports.reset.unwrap_or(u16::MAX) {
            if !high {
                self.core.reset();
                self.registers = [[0; 2]; 5];
                self.volumes = [15; 5];
                self.keys = 0;
                self.wave = [0; 0xa0];
                self.wave_hi = [0; 0xa0];
            }
        } else if pin.0 == self.ports.vcc.unwrap_or(u16::MAX) {
            self.vcc_high = high;
        } else if pin.0 == self.ports.clock {
            // The board's audio clock drives the core.
        }
    }

    fn state(&self) -> PartState {
        let hz = self.tone_hz();
        PartState::Tone {
            sounding: self.powered() && hz > 0,
            hz,
        }
    }

    fn analog(&self, pin: PinId) -> Option<f32> {
        if pin.0 == self.ports.audio {
            Some(self.volts)
        } else {
            None
        }
    }

    fn audio_source(&self, pin: PinId) -> Option<f32> {
        self.analog(pin)
    }

    fn audio_advance(&mut self, _period_ns: u32) {
        if !self.powered() {
            self.volts = 0.0;
            return;
        }
        let [mono, _] = self.core.render();
        self.volts = (self.supply / 2.0 + mono * self.supply * 0.4).clamp(0.0, self.supply);
    }

    fn audio_active(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_memory_window_reaches_every_register() {
        let core = Core::new(3_579_545).unwrap();
        let ports = Ports {
            data: [0, 1, 2, 3, 4, 5, 6, 7],
            address: [8, 9, 10, 11, 12, 13, 14, 15],
            a8: None,
            cs: 16,
            rd: None,
            wr: 17,
            clock: 18,
            reset: None,
            audio: 19,
            vcc: None,
        };
        let mut part = K051649 {
            ports,
            core: Clocked::new(core),
            plus: false,
            clock: 3_579_545,
            supply: 5.0,
            vcc_high: true,
            cs_low: true,
            write_low: false,
            a8_high: false,
            bus: 0,
            address_bus: 0,
            registers: [[0; 2]; 5],
            volumes: [15; 5],
            keys: 0,
            wave: [0; 0xa0],
            wave_hi: [0; 0xa0],
            volts: 2.5,
        };
        part.address_bus = 0x80;
        part.bus = 0xfd;
        part.write_now();
        part.address_bus = 0x81;
        part.bus = 0x00;
        part.write_now();
        part.address_bus = 0x8f;
        part.bus = 0x01;
        part.write_now();
        assert_eq!(part.registers[0], [0xfd, 0x00]);
        assert_eq!(part.tone_hz(), 440);
    }
}
