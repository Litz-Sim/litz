//! The Yamaha YM3012 two-channel floating-point DAC.
//!
//! It is the analog half of the YM2151 pair. `SD` shifts in one bit on every
//! rising edge of `CLOCK`, LSB first, in the same sixteen-bit frame the
//! YM3014B takes: three ignored bits, a ten-bit offset-binary mantissa and a
//! three-bit exponent. A falling edge on `SAM1` latches the word into channel
//! 1 and `SAM2` latches it into channel 2. The output is
//!
//! ```text
//! OUT = MP + VDD/4 * (mantissa/512 + 1/1024) * 2^(exponent - 7)
//! ```
//!
//! around the centre `MP`, normally the internal half-supply reference `RB`
//! through a buffer. Exponent code 0 is not allowed, so the part holds its
//! previous value rather than inventing one. `/ICL` low returns both outputs
//! to the centre.

use crate::{BuildError, flatten::FlatPart};
use litz_core::{Drive, Level, Part, PartState, PinId, Tick};

pub(crate) struct Ports {
    pub vdd: Option<u16>,
    pub clock: u16,
    pub sd: u16,
    pub sam1: u16,
    pub sam2: u16,
    pub icl: Option<u16>,
    pub ch1: u16,
    pub ch2: u16,
    pub mp: Option<u16>,
    pub rb: Option<u16>,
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
    let supply = part
        .attrs
        .get("supply")
        .and_then(|text| text.trim().trim_end_matches(['V', 'v']).parse::<f32>().ok())
        .unwrap_or(5.0);
    Ok(Box::new(Ym3012 {
        ports: Ports {
            vdd: optional("VDD"),
            clock: index("CLOCK")?,
            sd: index("SD")?,
            sam1: index("SAM1")?,
            sam2: index("SAM2")?,
            icl: optional("ICL"),
            ch1: index("CH1")?,
            ch2: index("CH2")?,
            mp: optional("MP"),
            rb: optional("RB"),
        },
        supply: supply.max(0.0),
        powered: true,
        clock_high: false,
        sd_high: false,
        sam1_high: true,
        sam2_high: true,
        shift: 0,
        words: [0; 2],
        center: supply / 2.0,
        volts: [supply / 2.0; 2],
    }))
}

pub struct Ym3012 {
    pub(crate) ports: Ports,
    supply: f32,
    powered: bool,
    clock_high: bool,
    sd_high: bool,
    sam1_high: bool,
    sam2_high: bool,
    shift: u16,
    /// The last word latched into each channel, for the centre updates.
    words: [u16; 2],
    center: f32,
    volts: [f32; 2],
}

impl Ym3012 {
    fn decode(&self, word: u16) -> Option<f32> {
        let mantissa = (word >> 3) & 0x1ff;
        let sign = (word >> 12) & 1;
        let exponent = (word >> 13) & 0x7;
        if exponent == 0 {
            return None;
        }
        let code = i32::from((sign << 9) | mantissa) - 512;
        let weight =
            (f64::from(code) / 512.0 + 1.0 / 1024.0) * 2f64.powi(-(i32::from(7 - exponent)));
        let volts = f64::from(self.center) + f64::from(self.supply) / 4.0 * weight;
        Some(volts.clamp(0.0, f64::from(self.supply)) as f32)
    }

    fn latch(&mut self, channel: usize) {
        if !self.powered {
            return;
        }
        self.words[channel] = self.shift;
        if let Some(volts) = self.decode(self.shift) {
            self.volts[channel] = volts;
        }
    }
}

impl Part for Ym3012 {
    fn drive(&self, _pin: PinId) -> Drive {
        Drive::HIGH_Z
    }

    fn set_pin(&mut self, pin: PinId, level: Level, _now: Tick) {
        let high = level == Level::High;
        if Some(pin.0) == self.ports.vdd {
            self.powered = high;
            if !self.powered {
                self.volts = [0.0; 2];
            }
        } else if Some(pin.0) == self.ports.icl {
            if !high {
                self.volts = [self.center; 2];
            }
        } else if pin.0 == self.ports.sd {
            self.sd_high = high;
        } else if pin.0 == self.ports.clock {
            let rising = !self.clock_high && high;
            self.clock_high = high;
            if rising && self.powered {
                // LSB first: the first bit must end up in bit 0.
                self.shift = (self.shift >> 1) | (u16::from(self.sd_high) << 15);
            }
        } else if pin.0 == self.ports.sam1 {
            let falling = self.sam1_high && !high;
            self.sam1_high = high;
            if falling {
                self.latch(0);
            }
        } else if pin.0 == self.ports.sam2 {
            let falling = self.sam2_high && !high;
            self.sam2_high = high;
            if falling {
                self.latch(1);
            }
        }
    }

    fn state(&self) -> PartState {
        PartState::None
    }

    fn analog(&self, pin: PinId) -> Option<f32> {
        if !self.powered {
            return None;
        }
        if pin.0 == self.ports.ch1 {
            Some(self.volts[0])
        } else if pin.0 == self.ports.ch2 {
            Some(self.volts[1])
        } else if Some(pin.0) == self.ports.rb {
            Some(self.supply / 2.0)
        } else {
            None
        }
    }

    fn audio_source(&self, pin: PinId) -> Option<f32> {
        if pin.0 == self.ports.ch1 {
            Some(self.volts[0])
        } else if pin.0 == self.ports.ch2 {
            Some(self.volts[1])
        } else {
            None
        }
    }

    fn audio_sample(&mut self, pin: PinId, volts: f32) {
        if Some(pin.0) == self.ports.mp {
            self.center = volts;
            let decoded = self.words.map(|word| self.decode(word));
            for (channel, value) in self.volts.iter_mut().zip(decoded) {
                if let Some(value) = value {
                    *channel = value;
                }
            }
        }
    }

    fn audio_active(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dac() -> Ym3012 {
        Ym3012 {
            ports: Ports {
                vdd: None,
                clock: 0,
                sd: 1,
                sam1: 2,
                sam2: 3,
                icl: None,
                ch1: 4,
                ch2: 5,
                mp: None,
                rb: Some(6),
            },
            supply: 5.0,
            powered: true,
            clock_high: false,
            sd_high: false,
            sam1_high: true,
            sam2_high: true,
            shift: 0,
            words: [0; 2],
            center: 2.5,
            volts: [2.5; 2],
        }
    }

    fn send(dac: &mut Ym3012, word: u16) {
        for bit in 0..16 {
            dac.set_pin(
                PinId(1),
                if word & (1 << bit) != 0 {
                    Level::High
                } else {
                    Level::Low
                },
                0,
            );
            dac.set_pin(PinId(0), Level::High, 0);
            dac.set_pin(PinId(0), Level::Low, 0);
        }
    }

    fn pulse(pin: u16, dac: &mut Ym3012) {
        dac.set_pin(PinId(pin), Level::Low, 0);
        dac.set_pin(PinId(pin), Level::High, 0);
    }

    /// A word with mantissa code `code` (-512..=511) and exponent `exponent`.
    fn word(code: i32, exponent: u16) -> u16 {
        let mantissa = (code + 512) as u16;
        let sign = (mantissa >> 9) & 1;
        let magnitude = mantissa & 0x1ff;
        (magnitude << 3) | (sign << 12) | (exponent << 13)
    }

    #[test]
    fn sam1_and_sam2_latch_their_own_channel() {
        let mut dac = dac();
        send(&mut dac, word(511, 7));
        pulse(2, &mut dac);
        assert!((dac.analog(PinId(4)).unwrap() - 3.75).abs() < 0.01);
        assert!((dac.analog(PinId(5)).unwrap() - 2.5).abs() < 0.01);

        send(&mut dac, word(-512, 7));
        pulse(3, &mut dac);
        assert!((dac.analog(PinId(4)).unwrap() - 3.75).abs() < 0.01);
        assert!((dac.analog(PinId(5)).unwrap() - 1.25).abs() < 0.002);
    }

    #[test]
    fn an_invalid_exponent_holds_the_previous_value() {
        let mut dac = dac();
        send(&mut dac, word(100, 7));
        pulse(2, &mut dac);
        let held = dac.analog(PinId(4)).unwrap();
        send(&mut dac, word(-100, 0));
        pulse(2, &mut dac);
        assert_eq!(dac.analog(PinId(4)), Some(held));
    }
}
