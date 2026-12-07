//! The Philips SAA1099.
//!
//! Six tone channels in two banks of three, two noise generators, two
//! envelope generators and a stereo current-sink output. The channels and
//! noise come from the BSD-licensed `chipstream` core; this module is the
//! bus, the two analog outputs and the reference pin around it. The core
//! decimates internally to clock/256, so the adapter only resamples it to the
//! board's audio rate.

use crate::{BuildError, flatten::FlatPart, stream::Clocked};
use chipstream::chip::ChipRegisterWrite;
use chipstream::chip::Saa1099;
use litz_core::{Drive, Level, Part, PartState, PinId, Tick};
use soundlog::chip::Saa1099Spec;

/// The pin numbers the chip's bus and outputs live behind.
pub(crate) struct Ports {
    pub data: [u16; 8],
    pub write: Option<u16>,
    pub chip_select: Option<u16>,
    pub a0: u16,
    pub vcc: Option<u16>,
    pub left: Option<u16>,
    pub right: Option<u16>,
    pub reference: Option<u16>,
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
    let clock = part
        .attrs
        .get("clock")
        .and_then(|text| text.parse::<u32>().ok())
        .unwrap_or(8_000_000);
    let supply = part
        .attrs
        .get("supply")
        .and_then(|text| text.trim_end_matches(['V', 'v']).parse::<f32>().ok())
        .unwrap_or(5.0);
    let core = Saa1099::new(clock).map_err(|_| {
        BuildError::Message(format!(
            "part {:?} asks for a {clock} Hz SAA1099 clock",
            part.id
        ))
    })?;
    Ok(Box::new(Saa1099Part {
        ports: Ports {
            data,
            write: index("/WR").or_else(|| index("WR")),
            chip_select: index("/CS").or_else(|| index("CS")),
            a0: required("A0")?,
            vcc: index("VDD").or_else(|| index("VCC")),
            left: index("OUTL"),
            right: index("OUTR"),
            reference: index("IREF"),
        },
        core: Clocked::new(core),
        clock,
        supply: supply.max(0.0),
        vcc_high: true,
        cs_low: true,
        write_low: false,
        a0_high: false,
        bus: 0,
        address: 0,
        registers: [0; 0x20],
        volts: [supply / 2.0; 2],
    }))
}

pub struct Saa1099Part {
    pub(crate) ports: Ports,
    core: Clocked<Saa1099>,
    clock: u32,
    supply: f32,
    vcc_high: bool,
    cs_low: bool,
    write_low: bool,
    a0_high: bool,
    bus: u8,
    address: u8,
    /// The last value written to each register, for the state report.
    registers: [u8; 0x20],
    volts: [f32; 2],
}

impl Saa1099Part {
    fn powered(&self) -> bool {
        self.vcc_high
    }

    fn write_now(&mut self) {
        if !self.powered() || !self.cs_low {
            return;
        }
        if self.a0_high {
            self.address = self.bus & 0x1f;
        } else {
            self.registers[usize::from(self.address)] = self.bus;
            self.core.write(ChipRegisterWrite::Saa1099(Saa1099Spec {
                register: self.address,
                value: self.bus,
            }));
        }
    }

    /// Channel 0's tone: the division base runs at clock/256, and the channel
    /// toggles every `(511 - frequency) << (8 - octave)` of those ticks.
    fn channel_hz(&self) -> u32 {
        let frequency = i64::from(self.registers[0x08]);
        let octave = i64::from(self.registers[0x10] & 0x07);
        let period = (511 - frequency) << (8 - octave);
        if period <= 0 {
            return 0;
        }
        (f64::from(self.clock) / (2.0 * period as f64)).round() as u32
    }
}

impl Part for Saa1099Part {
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
        } else if pin.0 == self.ports.write.unwrap_or(u16::MAX) {
            let falling = !self.write_low && !high;
            self.write_low = !high;
            if falling {
                self.write_now();
            }
        } else if pin.0 == self.ports.chip_select.unwrap_or(u16::MAX) {
            self.cs_low = !high;
        } else if pin.0 == self.ports.vcc.unwrap_or(u16::MAX) {
            self.vcc_high = high;
        }
    }

    fn state(&self) -> PartState {
        PartState::Tone {
            sounding: self.powered()
                && self.registers[0x1c] & 0x01 != 0
                && self.registers[0x14] & 0x01 != 0
                && self.registers[0x00] & 0x77 != 0,
            hz: self.channel_hz(),
        }
    }

    fn analog(&self, pin: PinId) -> Option<f32> {
        if Some(pin.0) == self.ports.left {
            Some(self.volts[0])
        } else if Some(pin.0) == self.ports.right {
            Some(self.volts[1])
        } else if Some(pin.0) == self.ports.reference {
            Some(self.supply / 2.0)
        } else {
            None
        }
    }

    fn audio_source(&self, pin: PinId) -> Option<f32> {
        if Some(pin.0) == self.ports.left {
            Some(self.volts[0])
        } else if Some(pin.0) == self.ports.right {
            Some(self.volts[1])
        } else {
            None
        }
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
