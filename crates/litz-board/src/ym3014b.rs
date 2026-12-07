//! The YM3014B serial-input floating-point DAC.
//!
//! It is the analog half of the OPL2 pair. `SD` shifts in one bit on every
//! rising edge of `CLOCK`; the YM3812 sends sixteen bits per sample, LSB
//! first: three ignored bits, a ten-bit offset-binary mantissa and a
//! three-bit exponent. The trailing edge of `LOAD` latches the word, and the
//! output becomes
//!
//! ```text
//! OUT = MP + VDD/4 * (mantissa/512 + 1/1024) * 2^(exponent - 7)
//! ```
//!
//! with `MP` normally held at `VDD/2` by the `RB` reference through a buffer.
//! The exponent code 0 is not allowed by the datasheet, so the part holds its
//! previous output rather than inventing a value.

use crate::{BuildError, flatten::FlatPart};
use litz_core::{Drive, Level, Part, PartState, PinId, Tick};

pub struct Ym3014b {
    vdd: Option<u16>,
    out: u16,
    clock: u16,
    sd: u16,
    load: u16,
    rb: u16,
    mp: Option<u16>,
    supply: f32,
    powered: bool,
    clock_high: bool,
    load_high: bool,
    sd_high: bool,
    shift: u16,
    volts: f32,
    mp_volts: Option<f32>,
}

impl Ym3014b {
    #[allow(clippy::too_many_arguments)] // One argument per pin, as the builder reads them.
    pub(crate) fn new(
        vdd: Option<u16>,
        out: u16,
        clock: u16,
        sd: u16,
        load: u16,
        rb: u16,
        mp: Option<u16>,
        supply: f32,
    ) -> Self {
        Self {
            vdd,
            out,
            clock,
            sd,
            load,
            rb,
            mp,
            supply: supply.max(0.0),
            powered: vdd.is_none(),
            clock_high: false,
            load_high: false,
            sd_high: false,
            shift: 0,
            volts: 0.0,
            mp_volts: None,
        }
    }

    fn center(&self) -> f32 {
        self.mp_volts.unwrap_or(self.supply / 2.0)
    }

    /// Decode the latched word. The exponent is the number of right shifts the
    /// chip applied to the sample, so the DAC shifts it back by `7 - exponent`.
    fn latch(&mut self) {
        let mantissa = (self.shift >> 3) & 0x1ff;
        let sign = (self.shift >> 12) & 1;
        let exponent = (self.shift >> 13) & 0x7;
        if exponent == 0 {
            return;
        }
        let code = i32::from((sign << 9) | mantissa) - 512;
        let weight =
            (f64::from(code) / 512.0 + 1.0 / 1024.0) * 2f64.powi(-(i32::from(7 - exponent)));
        let volts = f64::from(self.center()) + f64::from(self.supply) / 4.0 * weight;
        self.volts = volts.clamp(0.0, f64::from(self.supply)) as f32;
    }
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
    Ok(Box::new(Ym3014b::new(
        optional("VDD"),
        index("OUT")?,
        index("CLOCK")?,
        index("SD")?,
        index("LOAD")?,
        index("RB")?,
        optional("MP"),
        supply,
    )))
}

impl Part for Ym3014b {
    fn drive(&self, _pin: PinId) -> Drive {
        Drive::HIGH_Z
    }

    fn set_pin(&mut self, pin: PinId, level: Level, now: Tick) {
        let _ = now;
        let high = level == Level::High;
        if Some(pin.0) == self.vdd {
            self.powered = high;
            if !self.powered {
                self.volts = 0.0;
            }
        } else if pin.0 == self.sd {
            self.sd_high = high;
        } else if pin.0 == self.clock {
            let rising = !self.clock_high && high;
            self.clock_high = high;
            if rising {
                // LSB first: the first bit must end up in bit 0.
                self.shift = (self.shift >> 1) | (u16::from(self.sd_high) << 15);
            }
        } else if pin.0 == self.load {
            let falling = self.load_high && !high;
            self.load_high = high;
            if falling {
                self.latch();
            }
        }
    }

    fn next_event(&self) -> Option<Tick> {
        None
    }

    fn advance(&mut self, _now: Tick) {}

    fn state(&self) -> PartState {
        PartState::None
    }

    fn analog(&self, pin: PinId) -> Option<f32> {
        if !self.powered {
            return None;
        }
        if pin.0 == self.out {
            Some(self.volts)
        } else if pin.0 == self.rb {
            Some(self.supply / 2.0)
        } else {
            None
        }
    }

    fn audio_active(&self) -> bool {
        true
    }

    fn audio_source(&self, pin: PinId) -> Option<f32> {
        (pin.0 == self.out).then_some(self.volts)
    }

    fn audio_sample(&mut self, pin: PinId, volts: f32) {
        if Some(pin.0) == self.mp {
            self.mp_volts = Some(volts);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dac() -> Ym3014b {
        // OUT, SD, CLOCK, LOAD, RB; VDD unwired so the part is powered.
        Ym3014b::new(None, 0, 2, 1, 3, 4, Some(5), 5.0)
    }

    fn send(dac: &mut Ym3014b, word: u16) {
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
            dac.set_pin(PinId(2), Level::High, 0);
            dac.set_pin(PinId(2), Level::Low, 0);
        }
        dac.set_pin(PinId(3), Level::High, 0);
        dac.set_pin(PinId(3), Level::Low, 0);
    }

    /// A word with mantissa code `code` (-512..=511) and exponent `exponent`.
    fn word(code: i32, exponent: u16) -> u16 {
        let mantissa = (code + 512) as u16;
        let sign = (mantissa >> 9) & 1;
        let magnitude = mantissa & 0x1ff;
        (magnitude << 3) | (sign << 12) | (exponent << 13)
    }

    #[test]
    fn the_full_scale_ends_reach_a_quarter_supply_around_the_midpoint() {
        let mut dac = dac();
        send(&mut dac, word(-512, 7));
        // The extra half-LSB in the transfer function keeps the extreme just
        // inside a quarter supply.
        assert!((dac.analog(PinId(0)).unwrap() - 1.25).abs() < 0.002);
        send(&mut dac, word(511, 7));
        assert!((dac.analog(PinId(0)).unwrap() - 3.75).abs() < 0.01);
    }

    #[test]
    fn the_exponent_scales_the_mantissa() {
        let mut dac = dac();
        send(&mut dac, word(256, 7));
        let full = dac.analog(PinId(0)).unwrap();
        send(&mut dac, word(256, 6));
        let half = dac.analog(PinId(0)).unwrap();
        assert!(((full - 2.5) / (half - 2.5) - 2.0).abs() < 0.01);
    }

    #[test]
    fn an_invalid_exponent_holds_the_previous_value() {
        let mut dac = dac();
        send(&mut dac, word(100, 7));
        let held = dac.analog(PinId(0)).unwrap();
        send(&mut dac, word(-100, 0));
        assert_eq!(dac.analog(PinId(0)), Some(held));
    }

    #[test]
    fn mp_moves_the_center_and_rb_reports_half_supply() {
        let mut dac = dac();
        dac.audio_sample(PinId(5), 1.0);
        send(&mut dac, word(0, 7));
        assert!((dac.analog(PinId(0)).unwrap() - 1.0).abs() < 0.01);
        assert_eq!(dac.analog(PinId(4)), Some(2.5));
    }

    #[test]
    fn an_unpowered_dac_has_no_analog_output() {
        let mut dac = Ym3014b::new(Some(6), 0, 2, 1, 3, 4, None, 5.0);
        send(&mut dac, word(100, 7));
        dac.set_pin(PinId(6), Level::Low, 0);
        assert_eq!(dac.analog(PinId(0)), None);
    }
}
