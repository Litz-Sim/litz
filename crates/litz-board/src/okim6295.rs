//! The OKI MSM6295 four-voice ADPCM decoder.
//!
//! Four independent voices read OKI ADPCM from an external sample ROM. The
//! decoder comes from the BSD-licensed `chipstream` core; this module is the
//! register bus, the status read, the sample-RAM load and the output stage
//! around it.
//!
//! The ROM is supplied as an attribute. `rom-hex` takes the bytes inline as
//! hexadecimal, which keeps a diagram self-contained; `rom` names a file and
//! is resolved against the process's working directory. `rom-hex` wins when
//! both are present. Each sample starts on an eight-byte header holding a
//! three-byte start address and a three-byte end address, both big-endian and
//! relative to the ROM, followed by the ADPCM nibbles.

use crate::{BuildError, flatten::FlatPart, stream::Clocked};
use chipstream::chip::{ChipRegisterWrite, Okim6295 as Core};
use litz_core::{Drive, Level, Part, PartState, PinId, Tick};
use soundlog::chip::Okim6295Spec;

pub(crate) struct Ports {
    data: [u16; 8],
    address: [u16; 4],
    cs: u16,
    rd: u16,
    wr: u16,
    reset: Option<u16>,
    clock: u16,
    pin7: Option<u16>,
    out: u16,
    vcc: Option<u16>,
}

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
    let mut address = [0; 4];
    for (bit, pin) in address.iter_mut().enumerate() {
        *pin = required(&format!("A{bit}"))?;
    }
    let clock = part
        .attrs
        .get("clock")
        .and_then(|text| text.parse::<u32>().ok())
        .unwrap_or(1_000_000);
    let supply = part
        .attrs
        .get("supply")
        .and_then(|text| text.trim_end_matches(['V', 'v']).parse::<f32>().ok())
        .unwrap_or(5.0);
    let mut core = Clocked::new(Core::new(clock).map_err(|_| {
        BuildError::Message(format!(
            "part {:?} asks for a {clock} Hz MSM6295 clock",
            part.id
        ))
    })?);
    let rom = rom_bytes(part)?;
    core.load_rom(&rom).map_err(|error| {
        BuildError::Message(format!(
            "part {:?} could not load its ROM: {error}",
            part.id
        ))
    })?;
    Ok(Box::new(Okim6295 {
        ports: Ports {
            data,
            address,
            cs: required("CS")?,
            rd: required("RD")?,
            wr: required("WR")?,
            reset: index("RESET"),
            clock: required("CLK")?,
            pin7: index("SS").or_else(|| index("PIN7")),
            out: required("OUT")?,
            vcc: index("VDD").or_else(|| index("VCC")),
        },
        core,
        supply: supply.max(0.0),
        vcc_high: true,
        cs_low: true,
        rd_low: false,
        write_low: false,
        bus: 0,
        address_bus: 0,
        pin7_high: false,
        volts: supply / 2.0,
    }))
}

/// Decode the ROM attribute, preferring inline hexadecimal.
fn rom_bytes(part: &FlatPart) -> Result<Vec<u8>, BuildError> {
    if let Some(text) = part.attrs.get("rom-hex") {
        let digits: Vec<u8> = text
            .bytes()
            .filter(|byte| !byte.is_ascii_whitespace())
            .collect();
        if !digits.len().is_multiple_of(2) {
            return Err(BuildError::Message(format!(
                "part {:?} has an odd number of hex digits in rom-hex",
                part.id
            )));
        }
        let mut bytes = Vec::with_capacity(digits.len() / 2);
        for pair in digits.chunks(2) {
            let text = core::str::from_utf8(pair).unwrap_or("");
            let byte = u8::from_str_radix(text, 16).map_err(|_| {
                BuildError::Message(format!("part {:?} has a non-hex byte in rom-hex", part.id))
            })?;
            bytes.push(byte);
        }
        return Ok(bytes);
    }
    if let Some(path) = part.attrs.get("rom") {
        let path = path.trim();
        if !path.is_empty() {
            return std::fs::read(path).map_err(|error| {
                BuildError::Message(format!(
                    "part {:?} could not read ROM {path:?}: {error}",
                    part.id
                ))
            });
        }
    }
    Ok(Vec::new())
}

pub struct Okim6295 {
    pub(crate) ports: Ports,
    core: Clocked<Core>,
    supply: f32,
    vcc_high: bool,
    cs_low: bool,
    rd_low: bool,
    write_low: bool,
    bus: u8,
    address_bus: u8,
    pin7_high: bool,
    volts: f32,
}

impl Okim6295 {
    fn powered(&self) -> bool {
        self.vcc_high
    }

    fn write_now(&mut self) {
        if !self.powered() || !self.cs_low {
            return;
        }
        self.core.write(ChipRegisterWrite::Okim6295(Okim6295Spec {
            register: self.address_bus & 0x0f,
            value: self.bus,
        }));
    }

    fn status(&self) -> u8 {
        self.core.chip().status()
    }
}

impl Part for Okim6295 {
    fn drive(&self, pin: PinId) -> Drive {
        if !self.powered() || !self.cs_low || !self.rd_low {
            return Drive::HIGH_Z;
        }
        let Some(bit) = self.ports.data.iter().position(|&data| data == pin.0) else {
            return Drive::HIGH_Z;
        };
        let byte = self.status();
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
        } else if pin.0 == self.ports.cs {
            self.cs_low = !high;
        } else if pin.0 == self.ports.rd {
            self.rd_low = !high;
        } else if pin.0 == self.ports.wr {
            let falling = !self.write_low && !high;
            self.write_low = !high;
            if falling {
                self.write_now();
            }
        } else if pin.0 == self.ports.reset.unwrap_or(u16::MAX) {
            if !high {
                self.core.reset();
            }
        } else if pin.0 == self.ports.pin7.unwrap_or(u16::MAX) {
            self.pin7_high = high;
            let _ = self.core.chip_mut().set_pin7(high);
        } else if pin.0 == self.ports.vcc.unwrap_or(u16::MAX) {
            self.vcc_high = high;
        } else if pin.0 == self.ports.clock {
            // The board's audio clock drives the core.
        }
    }

    fn state(&self) -> PartState {
        PartState::Tone {
            sounding: self.powered() && self.status() & 0x0f != 0,
            hz: 0,
        }
    }

    fn analog(&self, pin: PinId) -> Option<f32> {
        if pin.0 == self.ports.out {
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

    fn ports() -> Ports {
        Ports {
            data: [0, 1, 2, 3, 4, 5, 6, 7],
            address: [8, 9, 10, 11],
            cs: 12,
            rd: 13,
            wr: 14,
            reset: None,
            clock: 15,
            pin7: None,
            out: 16,
            vcc: None,
        }
    }

    /// One sample: header points at bytes 8 to 15, filled with full-scale
    /// positive nibbles so the first voice leaves silence immediately.
    fn rom() -> Vec<u8> {
        let mut rom = vec![0; 16];
        rom[0..3].copy_from_slice(&[0x00, 0x00, 8]);
        rom[3..6].copy_from_slice(&[0x00, 0x00, 15]);
        for byte in &mut rom[8..] {
            *byte = 0x77;
        }
        rom
    }

    #[test]
    fn a_command_starts_a_voice_and_the_output_moves() {
        let mut core = Clocked::new(Core::new(1_000_000).unwrap());
        core.load_rom(&rom()).unwrap();
        let mut part = Okim6295 {
            ports: ports(),
            core,
            supply: 5.0,
            vcc_high: true,
            cs_low: true,
            rd_low: false,
            write_low: false,
            bus: 0,
            address_bus: 0,
            pin7_high: false,
            volts: 2.5,
        };
        let write = |part: &mut Okim6295, register: u8, value: u8| {
            part.address_bus = register;
            part.bus = value;
            part.set_pin(PinId(14), Level::Low, 0);
            part.set_pin(PinId(14), Level::High, 0);
        };
        write(&mut part, 0, 0x80); // latch sample 0
        write(&mut part, 0, 0x11); // start voice 0 at volume 1
        assert!(part.status() & 0x0f != 0, "a voice is playing");
        let mut low = f32::INFINITY;
        let mut high = f32::NEG_INFINITY;
        for _ in 0..4_800 {
            part.audio_advance(20_833);
            low = low.min(part.volts);
            high = high.max(part.volts);
        }
        assert!(high - low > 0.01, "the decoder output moves");
    }
}
