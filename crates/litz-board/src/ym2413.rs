//! The Yamaha YM2413, OPLL.
//!
//! Nine two-operator FM channels, an instrument ROM, and a fifth rhythm mode
//! that borrows the last three channels. The chip has no serial DAC pins: its
//! nine-bit converter drives `MO` (melody) and `RO` (rhythm) directly, so the
//! part ends at two analog pins. The FM arithmetic and the instrument ROM are
//! the BSD-licensed `ymfm` core's job; this module is the bus, reset, supplies
//! and the analog output around it.

use crate::{BuildError, flatten::FlatPart, ymfm::Core};
use litz_core::{Drive, Level, Part, PartState, PinId, Tick};
use ymfm_sys::ffi::ChipType;

/// The pin numbers the chip's bus and outputs live behind.
pub(crate) struct Ports {
    pub data: [u16; 8],
    pub a0: u16,
    pub we: Option<u16>,
    pub cs: Option<u16>,
    pub ic: Option<u16>,
    pub vcc: Option<u16>,
    pub melody: Option<u16>,
    pub rhythm: Option<u16>,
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
    let core = Core::new(ChipType::Ym2413, clock).ok_or_else(|| {
        BuildError::Message(format!(
            "part {:?} could not start a YM2413 at {clock} Hz",
            part.id
        ))
    })?;
    Ok(Box::new(Ym2413 {
        ports: Ports {
            data,
            a0: required("A0")?,
            we: index("/WE").or_else(|| index("WR")),
            cs: index("/CS"),
            ic: index("/IC"),
            vcc: index("VCC"),
            melody: index("MO"),
            rhythm: index("RO"),
        },
        core,
        chip_clock: clock,
        supply: supply.max(0.0),
        vcc_high: true,
        cs_low: true,
        ic_high: true,
        we_low: false,
        a0_high: false,
        bus: 0,
        address: 0,
        registers: [0; 0x40],
        volts: supply / 2.0,
    }))
}

pub struct Ym2413 {
    pub(crate) ports: Ports,
    core: Core,
    chip_clock: u32,
    supply: f32,
    vcc_high: bool,
    cs_low: bool,
    ic_high: bool,
    we_low: bool,
    a0_high: bool,
    bus: u8,
    address: u8,
    /// The last value written to each register, for the state report. The
    /// chip's read port only exposes a status byte, not the register file.
    registers: [u8; 0x40],
    volts: f32,
}

impl Ym2413 {
    fn powered(&self) -> bool {
        self.vcc_high && self.ic_high
    }

    fn write_now(&mut self) {
        if !self.powered() || !self.cs_low {
            return;
        }
        if self.a0_high {
            self.registers[usize::from(self.address & 0x3f)] = self.bus;
            self.core.write(1, self.bus);
        } else {
            self.address = self.bus & 0x3f;
            self.core.write(0, self.bus);
        }
    }
}

impl Part for Ym2413 {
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
        } else if pin.0 == self.ports.a0 {
            self.a0_high = high;
        } else if pin.0 == self.ports.we.unwrap_or(u16::MAX) {
            let falling = !self.we_low && !high;
            self.we_low = !high;
            if falling {
                self.write_now();
            }
        } else if pin.0 == self.ports.cs.unwrap_or(u16::MAX) {
            self.cs_low = !high;
        } else if pin.0 == self.ports.ic.unwrap_or(u16::MAX) {
            let falling = self.ic_high && !high;
            self.ic_high = high;
            if falling {
                self.core.reset();
                self.registers = [0; 0x40];
                self.address = 0;
            }
        } else if pin.0 == self.ports.vcc.unwrap_or(u16::MAX) {
            self.vcc_high = high;
        }
    }

    fn state(&self) -> PartState {
        let mut hz = 0;
        let mut sounding = false;
        for channel in 0..9 {
            let low = self.registers[0x10 + channel];
            let high = self.registers[0x20 + channel];
            if high & 0x10 != 0 {
                let fnum = u32::from(low) | (u32::from(high & 0x01) << 8);
                let block = u32::from((high >> 1) & 0x07);
                hz = (f64::from(fnum) * f64::from(self.chip_clock)
                    / (72.0 * 2f64.powi(19 - block as i32)))
                .round() as u32;
                sounding = true;
                break;
            }
        }
        PartState::Tone {
            sounding: sounding && self.powered(),
            hz,
        }
    }

    fn analog(&self, pin: PinId) -> Option<f32> {
        if pin.0 == self.ports.melody? || pin.0 == self.ports.rhythm? {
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
        self.volts = (self.supply / 2.0 + level * self.supply * 0.4).clamp(0.0, self.supply);
    }

    fn audio_active(&self) -> bool {
        true
    }
}
