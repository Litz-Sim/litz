//! The WonderSwan sound unit, the WSG.
//!
//! Four wavetable channels, a sweep unit, a noise channel, a direct voice
//! path and stereo outputs. The arithmetic comes from the BSD-licensed
//! `chipstream` core; this module is the memory and I/O bus, the reset line
//! and the two output stages around it.
//!
//! The part separates the two address spaces the way the console does with
//! its `IO` strobe. With `IO` high the low five address bits select one of
//! the sound registers, `0x00` to `0x14`: four frequency pairs, four pan and
//! volume bytes, the sweep, noise and sample-address registers, the channel
//! enable mask, the output control and the direct-voice volume. With `IO` low
//! the fourteen address bits select a byte of the 16 KiB waveform RAM the
//! channels read their tables from.

use crate::{BuildError, flatten::FlatPart, stream::Clocked};
use chipstream::chip::{ChipRegisterWrite, WonderSwan as Core};
use litz_core::{Drive, Level, Part, PartState, PinId, Tick};
use soundlog::chip::{WonderSwanRegSpec, WonderSwanSpec};

pub(crate) struct Ports {
    data: [u16; 8],
    address: [u16; 14],
    io: u16,
    cs: u16,
    wr: u16,
    reset: Option<u16>,
    clock: u16,
    left: u16,
    right: u16,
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
    let mut address = [0; 14];
    for (bit, pin) in address.iter_mut().enumerate() {
        *pin = required(&format!("A{bit}"))?;
    }
    let clock = part
        .attrs
        .get("clock")
        .and_then(|text| text.parse::<u32>().ok())
        .unwrap_or(3_072_000);
    let supply = part
        .attrs
        .get("supply")
        .and_then(|text| text.trim_end_matches(['V', 'v']).parse::<f32>().ok())
        .unwrap_or(3.3);
    let core = Core::new(clock).map_err(|_| {
        BuildError::Message(format!(
            "part {:?} asks for a {clock} Hz WSG clock",
            part.id
        ))
    })?;
    Ok(Box::new(WonderSwan {
        ports: Ports {
            data,
            address,
            io: required("IO")?,
            cs: required("CS")?,
            wr: required("WR")?,
            reset: index("RESET"),
            clock: required("CLK")?,
            left: required("OUTL")?,
            right: required("OUTR")?,
            vcc: index("VDD").or_else(|| index("VCC")),
        },
        core: Clocked::new(core),
        clock,
        supply: supply.max(0.0),
        vcc_high: true,
        cs_low: true,
        write_low: false,
        io_high: false,
        bus: 0,
        address_bus: 0,
        frequencies: [0; 4],
        pans: [0; 4],
        keys: 0,
        output_control: 0,
        volts: [supply / 2.0; 2],
    }))
}

pub struct WonderSwan {
    pub(crate) ports: Ports,
    core: Clocked<Core>,
    clock: u32,
    supply: f32,
    vcc_high: bool,
    cs_low: bool,
    write_low: bool,
    io_high: bool,
    bus: u8,
    address_bus: u16,
    frequencies: [u16; 4],
    pans: [u8; 4],
    keys: u8,
    output_control: u8,
    volts: [f32; 2],
}

impl WonderSwan {
    fn powered(&self) -> bool {
        self.vcc_high
    }

    fn write_now(&mut self) {
        if !self.powered() || !self.cs_low {
            return;
        }
        if self.io_high {
            let register = (self.address_bus & 0x1f) as u8;
            self.core
                .write(ChipRegisterWrite::WonderSwanReg(WonderSwanRegSpec {
                    register,
                    value: self.bus,
                }));
            match register {
                0x00..=0x07 => {
                    let channel = usize::from(register >> 1);
                    if register & 1 == 0 {
                        self.frequencies[channel] =
                            (self.frequencies[channel] & 0x700) | u16::from(self.bus);
                    } else {
                        self.frequencies[channel] =
                            (self.frequencies[channel] & 0xff) | (u16::from(self.bus & 7) << 8);
                    }
                }
                0x08..=0x0b => self.pans[usize::from(register - 8)] = self.bus,
                0x10 => self.keys = self.bus,
                0x11 => self.output_control = self.bus & 0x0f,
                _ => {}
            }
        } else {
            self.core
                .write(ChipRegisterWrite::WonderSwan(WonderSwanSpec {
                    offset: self.address_bus & 0x3fff,
                    value: self.bus,
                }));
        }
    }

    fn channel_hz(&self, channel: usize) -> u32 {
        let period = 2048 - u32::from(self.frequencies[channel] & 0x7ff);
        if period == 0 {
            return 0;
        }
        (f64::from(self.clock) / (32.0 * f64::from(period))).round() as u32
    }

    fn tone_hz(&self) -> u32 {
        for channel in 0..4 {
            if self.keys & (1 << channel) != 0 {
                return self.channel_hz(channel);
            }
        }
        0
    }
}

impl Part for WonderSwan {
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
                self.address_bus |= 1 << bit;
            } else {
                self.address_bus &= !(1 << bit);
            }
        } else if pin.0 == self.ports.io {
            self.io_high = high;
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
                self.frequencies = [0; 4];
                self.pans = [0; 4];
                self.keys = 0;
                self.output_control = 0;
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
            sounding: self.powered() && self.output_control & 9 != 0 && self.keys & 0x0f != 0,
            hz,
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
    fn a_full_scale_channel_names_440_hz() {
        let core = Core::new(3_072_000).unwrap();
        let ports = Ports {
            data: [0, 1, 2, 3, 4, 5, 6, 7],
            address: [8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21],
            io: 22,
            cs: 23,
            wr: 24,
            reset: None,
            clock: 25,
            left: 26,
            right: 27,
            vcc: None,
        };
        let mut part = WonderSwan {
            ports,
            core: Clocked::new(core),
            clock: 3_072_000,
            supply: 3.3,
            vcc_high: true,
            cs_low: true,
            write_low: false,
            io_high: false,
            bus: 0,
            address_bus: 0,
            frequencies: [0; 4],
            pans: [0; 4],
            keys: 0,
            output_control: 0,
            volts: [1.65; 2],
        };
        part.frequencies[0] = 1830;
        part.keys = 0x01;
        part.output_control = 0x09;
        assert_eq!(part.tone_hz(), 440);
    }
}
