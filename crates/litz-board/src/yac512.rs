//! The Yamaha YAC512 stereo floating-point DAC.
//!
//! It is the analog half of the OPL3 pair. `DIN` shifts in one bit on every
//! rising edge of `CLK`, least significant bit first. A falling edge on `SMP1`
//! latches the shift register into channel 2 and `SMP2` latches it into
//! channel 1, which is why a YMF262's `SMPAC` normally feeds `SMP2` and its
//! `SMPBD` feeds `SMP1`. `FSEL` selects offset binary (high) or two's
//! complement (low); the YMF262 sends offset binary.
//!
//! The datasheet describes a 10-bit mantissa and a seven-step exponent inside
//! the DAC, which give 16-bit dynamic range. The accessible transfer curve is
//! not published, so this model reconstructs the input word linearly around
//! the half-supply centre with a quarter-supply full scale, the same output
//! stage the YM3014B uses. `CV` reports the internal half-supply reference;
//! `MP`, normally buffered from it, sets the output centre.

use crate::{BuildError, flatten::FlatPart};
use litz_core::{Drive, Level, Part, PartState, PinId, Tick};

pub(crate) struct Ports {
    pub vdd: [Option<u16>; 2],
    pub din: u16,
    pub clock: u16,
    pub fsel: Option<u16>,
    pub smp1: u16,
    pub smp2: u16,
    pub ch1: u16,
    pub ch2: u16,
    pub cv: Option<u16>,
    pub mp: Option<u16>,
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
    // Two VDD pins share a name, so collect both by position.
    let vdd_pins: Vec<u16> = part
        .pins
        .iter()
        .enumerate()
        .filter(|(_, pin)| *pin == "VDD")
        .map(|(pin, _)| pin as u16)
        .collect();
    let vdd = [vdd_pins.first().copied(), vdd_pins.get(1).copied()];
    let supply = part
        .attrs
        .get("supply")
        .and_then(|text| text.trim().trim_end_matches(['V', 'v']).parse::<f32>().ok())
        .unwrap_or(5.0);
    Ok(Box::new(Yac512 {
        ports: Ports {
            vdd,
            din: index("DIN")?,
            clock: index("CLK")?,
            fsel: optional("FSEL"),
            smp1: index("SMP1")?,
            smp2: index("SMP2")?,
            ch1: index("CH1")?,
            ch2: index("CH2")?,
            cv: optional("CV"),
            mp: optional("MP"),
        },
        supply: supply.max(0.0),
        vdd_high: [true; 2],
        din_high: false,
        clock_high: false,
        fsel_high: true,
        smp1_high: true,
        smp2_high: true,
        shift: 0,
        channels: [0; 2],
        center: supply / 2.0,
        volts: [supply / 2.0; 2],
    }))
}

pub struct Yac512 {
    pub(crate) ports: Ports,
    supply: f32,
    vdd_high: [bool; 2],
    din_high: bool,
    clock_high: bool,
    fsel_high: bool,
    smp1_high: bool,
    smp2_high: bool,
    shift: u16,
    /// The last word latched into each channel, as a signed 16-bit code.
    channels: [i32; 2],
    center: f32,
    volts: [f32; 2],
}

impl Yac512 {
    fn powered(&self) -> bool {
        self.vdd_high[0] && self.vdd_high[1]
    }

    /// Decode the shift register according to `FSEL`.
    fn word(&self) -> i32 {
        if self.fsel_high {
            i32::from(self.shift) - 32_768
        } else {
            i32::from(self.shift as i16)
        }
    }

    fn latch(&mut self, channel: usize) {
        if !self.powered() {
            return;
        }
        self.channels[channel] = self.word();
        let swing = f64::from(self.supply) / 4.0;
        let volts = f64::from(self.center) + swing * f64::from(self.channels[channel]) / 32_768.0;
        self.volts[channel] = volts.clamp(0.0, f64::from(self.supply)) as f32;
    }
}

impl Part for Yac512 {
    fn drive(&self, _pin: PinId) -> Drive {
        Drive::HIGH_Z
    }

    fn set_pin(&mut self, pin: PinId, level: Level, _now: Tick) {
        let high = level == Level::High;
        if Some(pin.0) == self.ports.vdd[0] {
            self.vdd_high[0] = high;
        } else if Some(pin.0) == self.ports.vdd[1] {
            self.vdd_high[1] = high;
        } else if pin.0 == self.ports.din {
            self.din_high = high;
        } else if pin.0 == self.ports.clock {
            let rising = !self.clock_high && high;
            self.clock_high = high;
            if rising && self.powered() {
                // LSB first: the first bit must end up in bit 0.
                self.shift = (self.shift >> 1) | (u16::from(self.din_high) << 15);
            }
        } else if Some(pin.0) == self.ports.fsel {
            self.fsel_high = high;
        } else if pin.0 == self.ports.smp1 {
            let falling = self.smp1_high && !high;
            self.smp1_high = high;
            if falling {
                self.latch(1);
            }
        } else if pin.0 == self.ports.smp2 {
            let falling = self.smp2_high && !high;
            self.smp2_high = high;
            if falling {
                self.latch(0);
            }
        }
        if !self.powered() {
            self.volts = [0.0; 2];
        }
    }

    fn state(&self) -> PartState {
        PartState::None
    }

    fn analog(&self, pin: PinId) -> Option<f32> {
        if !self.powered() {
            return None;
        }
        if pin.0 == self.ports.ch1 {
            Some(self.volts[0])
        } else if pin.0 == self.ports.ch2 {
            Some(self.volts[1])
        } else if Some(pin.0) == self.ports.cv {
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
            let swing = self.supply / 4.0;
            for (channel, level) in self.volts.iter_mut().zip(self.channels) {
                *channel = (self.center + swing * level as f32 / 32_768.0).clamp(0.0, self.supply);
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

    fn dac() -> Yac512 {
        Yac512 {
            ports: Ports {
                vdd: [None, None],
                din: 0,
                clock: 1,
                fsel: Some(2),
                smp1: 3,
                smp2: 4,
                ch1: 5,
                ch2: 6,
                cv: Some(7),
                mp: Some(8),
            },
            supply: 5.0,
            vdd_high: [true; 2],
            din_high: false,
            clock_high: false,
            fsel_high: true,
            smp1_high: true,
            smp2_high: true,
            shift: 0,
            channels: [0; 2],
            center: 2.5,
            volts: [2.5; 2],
        }
    }

    fn send(dac: &mut Yac512, word: u16) {
        for bit in 0..16 {
            dac.set_pin(
                PinId(0),
                if word & (1 << bit) != 0 {
                    Level::High
                } else {
                    Level::Low
                },
                0,
            );
            dac.set_pin(PinId(1), Level::High, 0);
            dac.set_pin(PinId(1), Level::Low, 0);
        }
    }

    fn pulse(pin: u16, dac: &mut Yac512) {
        dac.set_pin(PinId(pin), Level::Low, 0);
        dac.set_pin(PinId(pin), Level::High, 0);
    }

    #[test]
    fn the_first_word_reaches_channel_one_on_smp2() {
        let mut dac = dac();
        send(&mut dac, 0xffff);
        pulse(4, &mut dac);
        let left = dac.analog(PinId(5)).unwrap();
        let right = dac.analog(PinId(6)).unwrap();
        assert!(left > 3.7, "channel one follows the first word: {left}");
        assert!(
            (right - 2.5).abs() < 0.01,
            "channel two still holds silence"
        );
    }

    #[test]
    fn the_second_word_reaches_channel_two_on_smp1() {
        let mut dac = dac();
        send(&mut dac, 0x0000);
        pulse(3, &mut dac);
        let left = dac.analog(PinId(5)).unwrap();
        let right = dac.analog(PinId(6)).unwrap();
        assert!((left - 2.5).abs() < 0.01);
        assert!(right < 1.3, "channel two follows the second word: {right}");
    }

    #[test]
    fn fsel_selects_between_offset_binary_and_twos_complement() {
        let mut dac = dac();
        send(&mut dac, 0x8000);
        pulse(4, &mut dac);
        assert!(
            (dac.analog(PinId(5)).unwrap() - 2.5).abs() < 0.01,
            "offset binary 0x8000 is silence"
        );
        dac.set_pin(PinId(2), Level::Low, 0);
        send(&mut dac, 0x8000);
        pulse(4, &mut dac);
        assert!(
            (dac.analog(PinId(5)).unwrap() - 1.25).abs() < 0.01,
            "two's complement 0x8000 is full negative"
        );
    }
}
