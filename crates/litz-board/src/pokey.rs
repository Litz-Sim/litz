//! The Atari C012294 POKEY.
//!
//! Four divider channels with polynomial noise, a keyboard scanner, eight
//! paddle inputs and the SIO serial port. Only the audio side is modelled:
//! the four channels and their shared mixer come from the BSD-licensed
//! `chipstream` POKEY core, and this module is the bus, selects, supplies and
//! the single `AUD` pin around it. POKEY has no audio reset pin; `SKCTL`'s
//! reset bits are register writes like any other.

use crate::{BuildError, flatten::FlatPart, stream::Clocked};
use chipstream::chip::ChipRegisterWrite;
use chipstream::chip::Pokey;
use litz_core::{Drive, Level, Part, PartState, PinId, Tick};
use soundlog::chip::PokeySpec;

/// The pin numbers the chip's bus and output live behind.
pub(crate) struct Ports {
    pub data: [u16; 8],
    pub address: [u16; 4],
    pub cs0: Option<u16>,
    pub cs1: Option<u16>,
    pub read_write: Option<u16>,
    pub phi2: Option<u16>,
    pub vcc: Option<u16>,
    pub audio: Option<u16>,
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
        .unwrap_or(1_789_790);
    let supply = part
        .attrs
        .get("supply")
        .and_then(|text| text.trim_end_matches(['V', 'v']).parse::<f32>().ok())
        .unwrap_or(5.0);
    let core = Pokey::new(clock).map_err(|_| {
        BuildError::Message(format!(
            "part {:?} asks for a {clock} Hz POKEY clock",
            part.id
        ))
    })?;
    Ok(Box::new(PokeyPart {
        ports: Ports {
            data,
            address,
            cs0: index("/CS0").or_else(|| index("CS0")),
            cs1: index("CS1"),
            read_write: index("R/W").or_else(|| index("RW")),
            phi2: index("PHI2").or_else(|| index("Ø2")),
            vcc: index("VCC").or_else(|| index("VDD")),
            audio: index("AUD").or_else(|| index("AUDIO")),
        },
        core: Clocked::new(core),
        clock,
        supply: supply.max(0.0),
        vcc_high: true,
        cs0_low: true,
        cs1_high: true,
        rw_high: true,
        phi2_high: false,
        bus: 0,
        address_value: 0,
        registers: [0; 16],
        hz: 0,
        volts: supply / 2.0,
    }))
}

pub struct PokeyPart {
    pub(crate) ports: Ports,
    core: Clocked<Pokey>,
    clock: u32,
    supply: f32,
    vcc_high: bool,
    cs0_low: bool,
    cs1_high: bool,
    rw_high: bool,
    phi2_high: bool,
    bus: u8,
    address_value: u8,
    registers: [u8; 16],
    hz: u32,
    volts: f32,
}

impl PokeyPart {
    fn powered(&self) -> bool {
        self.vcc_high
    }

    fn selected(&self) -> bool {
        self.powered() && self.cs0_low && self.cs1_high
    }

    /// The tone counters run from the clock divided by 28 (NTSC; PAL uses
    /// 114 in the 16-bit modes), and each channel toggles every divider count.
    /// The shared-bit modes change this, but the state report follows channel
    /// 1 alone.
    fn tone(&self) -> u32 {
        let divider = u64::from(self.registers[0]) + 1;
        let clock = u64::from(self.clock);
        (clock / (2 * 28 * divider)) as u32
    }
}

impl Part for PokeyPart {
    fn drive(&self, _pin: PinId) -> Drive {
        Drive::HIGH_Z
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
                self.address_value |= 1 << bit;
            } else {
                self.address_value &= !(1 << bit);
            }
        } else if pin.0 == self.ports.cs0.unwrap_or(u16::MAX) {
            self.cs0_low = !high;
        } else if pin.0 == self.ports.cs1.unwrap_or(u16::MAX) {
            self.cs1_high = high;
        } else if pin.0 == self.ports.read_write.unwrap_or(u16::MAX) {
            self.rw_high = high;
        } else if pin.0 == self.ports.vcc.unwrap_or(u16::MAX) {
            self.vcc_high = high;
        } else if pin.0 == self.ports.phi2.unwrap_or(u16::MAX) {
            let rising = !self.phi2_high && high;
            self.phi2_high = high;
            if rising && self.selected() && !self.rw_high {
                let register = self.address_value & 0x0f;
                self.registers[usize::from(register)] = self.bus;
                self.core.write(ChipRegisterWrite::Pokey(PokeySpec {
                    register,
                    value: self.bus,
                }));
                self.hz = self.tone();
            }
        }
    }

    fn state(&self) -> PartState {
        let volume = self.registers[1] & 0x0f;
        PartState::Tone {
            sounding: self.powered() && volume != 0 && self.hz > 0,
            hz: self.hz,
        }
    }

    fn analog(&self, pin: PinId) -> Option<f32> {
        if pin.0 == self.ports.audio? {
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
        let [level, _] = self.core.render();
        self.volts = (self.supply / 2.0 + level * self.supply * 0.8).clamp(0.0, self.supply);
    }

    fn audio_active(&self) -> bool {
        true
    }
}
