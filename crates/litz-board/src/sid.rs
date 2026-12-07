//! The MOS 6581 and 8580 Sound Interface Device.
//!
//! The SID is a write-mostly peripheral: five address lines select one of 29
//! registers, `/CS` and `PHI2` qualify a transfer, and `R/W` chooses the
//! direction. The three oscillators, their envelopes, the analogue filter and
//! the C64 output network are the MIT `sidera` crate's job. This module is the
//! pin-level chip around it: the bus decode, reset, the two supply rails and
//! the 6 V biased audio output. The core decimates at the audio sample rate,
//! so the board's 48 kHz clock drives it directly instead of counting `PHI2`
//! edges.

use crate::{BuildError, audio::RATE_HZ, flatten::FlatPart};
use litz_core::{Drive, Level, Part, PartState, PinId, Tick};
use sidera::{ChipModel, Sid as Core};

/// The pin numbers the chip's bus and output live behind.
pub(crate) struct Ports {
    pub data: [u16; 8],
    pub address: [u16; 5],
    pub chip_select: Option<u16>,
    pub read_write: Option<u16>,
    pub phi2: Option<u16>,
    pub reset: Option<u16>,
    pub vcc: Option<u16>,
    pub vdd: Option<u16>,
    pub audio: Option<u16>,
    pub ext_in: Option<u16>,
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
    let mut address = [0; 5];
    for (bit, pin) in address.iter_mut().enumerate() {
        *pin = required(&format!("A{bit}"))?;
    }
    let model = match part.attrs.get("model").map(String::as_str) {
        Some("8580" | "mos8580" | "MOS8580") => ChipModel::Mos8580,
        _ => ChipModel::Mos6581,
    };
    let clock = part
        .attrs
        .get("clock")
        .and_then(|text| text.parse::<u32>().ok())
        .unwrap_or(985_248);
    let mut core = Core::new(RATE_HZ);
    core.set_model(model);
    core.set_chip_clock(clock);
    Ok(Box::new(Sid {
        ports: Ports {
            data,
            address,
            chip_select: index("/CS").or_else(|| index("CS")),
            read_write: index("R/W").or_else(|| index("RW")),
            phi2: index("PHI2").or_else(|| index("φ2")),
            reset: index("/RESET").or_else(|| index("RESET")),
            vcc: index("VCC"),
            vdd: index("VDD"),
            audio: index("AUDIO OUT").or_else(|| index("AUDIO")),
            ext_in: index("EXT IN").or_else(|| index("EXTIN")),
        },
        core,
        model,
        clock,
        vcc_high: true,
        vdd_high: true,
        cs_low: true,
        rw_high: true,
        phi2_high: false,
        reset_high: true,
        bus: 0,
        address_value: 0,
        registers: [0; 32],
        ext_volts: 6.0,
        ext_center: 6.0,
        last_sample: 0,
    }))
}

pub struct Sid {
    pub(crate) ports: Ports,
    core: Core,
    model: ChipModel,
    clock: u32,
    vcc_high: bool,
    vdd_high: bool,
    cs_low: bool,
    rw_high: bool,
    phi2_high: bool,
    reset_high: bool,
    bus: u8,
    address_value: u8,
    /// The last value written to each register. The SID has no readback for
    /// its sound registers, so the state report and the pitch come from here.
    registers: [u8; 32],
    ext_volts: f32,
    ext_center: f32,
    last_sample: i16,
}

impl Sid {
    fn powered(&self) -> bool {
        self.vcc_high && self.vdd_high && self.reset_high
    }

    fn selected(&self) -> bool {
        self.cs_low && self.phi2_high && self.rw_high
    }

    /// The SID's output stage sits at 6 V and swings about 3 V peak to peak at
    /// full volume. The core returns the biassed sample already, so the volts
    /// only need the pin's standing level and its full-scale swing.
    fn out_volts(&self) -> f32 {
        if !self.powered() {
            return 0.0;
        }
        let swing = match self.model {
            ChipModel::Mos6581 => 1.5,
            ChipModel::Mos8580 => 1.2,
        };
        let ext = self.ext_volts - self.ext_center;
        (6.0 + f32::from(self.last_sample) / 32_768.0 * swing + ext).clamp(0.0, 12.0)
    }
}

impl Part for Sid {
    fn drive(&self, pin: PinId) -> Drive {
        if !self.selected() || !self.powered() {
            return Drive::HIGH_Z;
        }
        let Some(bit) = self.ports.data.iter().position(|&data| data == pin.0) else {
            return Drive::HIGH_Z;
        };
        let value = self.core.read_register(self.address_value & 0x1f);
        Drive::strong(if value & (1 << bit) != 0 {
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
                self.address_value |= 1 << bit;
            } else {
                self.address_value &= !(1 << bit);
            }
        } else if pin.0 == self.ports.chip_select.unwrap_or(u16::MAX) {
            self.cs_low = !high;
        } else if pin.0 == self.ports.read_write.unwrap_or(u16::MAX) {
            self.rw_high = high;
        } else if pin.0 == self.ports.vcc.unwrap_or(u16::MAX) {
            self.vcc_high = high;
        } else if pin.0 == self.ports.vdd.unwrap_or(u16::MAX) {
            self.vdd_high = high;
        } else if pin.0 == self.ports.reset.unwrap_or(u16::MAX) {
            let falling = self.reset_high && !high;
            self.reset_high = high;
            if falling {
                self.core.reset();
                self.registers = [0; 32];
            }
        } else if pin.0 == self.ports.phi2.unwrap_or(u16::MAX) {
            let rising = !self.phi2_high && high;
            self.phi2_high = high;
            // A write happens on the rising edge with /CS low and R/W low.
            if rising && self.cs_low && !self.rw_high && self.powered() {
                let register = self.address_value & 0x1f;
                self.registers[usize::from(register)] = self.bus;
                self.core.write_register(register, self.bus);
            }
        }
    }

    fn state(&self) -> PartState {
        let frequency = u32::from(self.registers[0]) | (u32::from(self.registers[1]) << 8);
        let hz = (frequency as f64 * f64::from(self.clock) / 16_777_216.0).round() as u32;
        PartState::Tone {
            sounding: self.powered()
                && self.registers[0x04] & 0x01 != 0
                && self.registers[0x18] & 0x0f != 0,
            hz,
        }
    }

    fn analog(&self, pin: PinId) -> Option<f32> {
        if pin.0 == self.ports.audio? {
            Some(self.out_volts())
        } else if pin.0 == self.ports.ext_in? {
            Some(self.ext_volts)
        } else {
            None
        }
    }

    fn audio_source(&self, pin: PinId) -> Option<f32> {
        if pin.0 == self.ports.audio? {
            Some(self.out_volts())
        } else {
            None
        }
    }

    fn audio_sample(&mut self, pin: PinId, volts: f32) {
        if Some(pin.0) == self.ports.ext_in {
            self.ext_volts = volts;
        }
    }

    fn audio_advance(&mut self, _period_ns: u32) {
        if !self.powered() {
            self.last_sample = 0;
            return;
        }
        self.last_sample = self.core.clock();
    }

    fn audio_active(&self) -> bool {
        true
    }
}
