//! Parts whose behaviour depends on when their edges arrive.
//!
//! Both are observers: they resolve nothing and never drive a net. A buzzer
//! reports the square-wave rate it sees; a servo the angle its pulse train asks
//! for.
//!
//! Pin edges time a square wave only; a PWM duty cycle is invisible here, so a
//! passive buzzer is heard only when the firmware toggles it.

use crate::{BuildError, flatten::FlatPart};
use litz_core::{Drive, Level, Part, PartState, PinId, TICKS_PER_SEC, Tick};

/// Above what a small buzzer can follow; a larger reading is edge noise.
const MAX_TONE_HZ: u64 = 20_000;

pub fn buzzer(part: &FlatPart) -> Result<Box<dyn Part>, BuildError> {
    let index = |name: &str| part.pins.iter().position(|p| p == name).map(|i| i as u16);
    let (Some(positive), Some(_negative)) = (index("1"), index("2")) else {
        return Err(BuildError::Message(format!(
            "part {:?} has no 1/2 pins",
            part.id
        )));
    };
    Ok(Box::new(Buzzer::new(positive)))
}

/// A buzzer driven by one pin. Frequency is the interval between rising edges,
/// which is what a firmware tone produces and a passive buzzer needs.
pub struct Buzzer {
    positive: u16,
    last_rising: Option<Tick>,
    /// The pin is high right now.
    high: bool,
    /// At least one edge has been seen, so the reading is a measurement.
    seen: bool,
    hz: u32,
}

impl Buzzer {
    pub fn new(positive: u16) -> Self {
        Self {
            positive,
            last_rising: None,
            high: false,
            seen: false,
            hz: 0,
        }
    }
}

impl Part for Buzzer {
    fn drive(&self, _pin: PinId) -> Drive {
        Drive::HIGH_Z
    }

    fn set_pin(&mut self, pin: PinId, level: Level, now: Tick) {
        if pin.0 != self.positive {
            return;
        }
        match level {
            Level::High => {
                if let Some(last) = self.last_rising {
                    // A zero-width period says nothing about a rate, which is
                    // what `checked_div` answers with.
                    let period = now.saturating_sub(last);
                    self.hz = TICKS_PER_SEC
                        .checked_div(period)
                        .unwrap_or(0)
                        .min(MAX_TONE_HZ) as u32;
                }
                self.last_rising = Some(now);
                self.high = true;
                self.seen = true;
            }
            // Falling or released: silent until the next rising edge.
            _ => self.high = false,
        }
    }

    fn state(&self) -> PartState {
        PartState::Tone {
            sounding: self.seen && self.high,
            hz: self.hz,
        }
    }
}

/// A speaker with two passive terminals: pin 1 is the positive terminal and
/// pin 2 the negative one.
pub fn speaker(part: &FlatPart) -> Result<Box<dyn Part>, BuildError> {
    let index = |name: &str| part.pins.iter().position(|p| p == name).map(|i| i as u16);
    let (Some(positive), Some(negative)) = (index("1"), index("2")) else {
        return Err(BuildError::Message(format!(
            "part {:?} has no 1/2 pins",
            part.id
        )));
    };
    let ohms = part
        .attrs
        .get("resistance")
        .and_then(|text| crate::analog::parse_resistance(text))
        .map(|ohms| ohms as f32)
        .unwrap_or(8.0);
    let rated_watts = part
        .attrs
        .get("power")
        .and_then(|text| parse_watts(text))
        .unwrap_or(0.5);
    Ok(Box::new(Speaker::new(
        positive,
        negative,
        ohms,
        rated_watts,
    )))
}

/// A speaker as a two-terminal load. Electrically it is the resistor the analog
/// model adds across pins 1 and 2. Its state comes from whichever view is
/// running: the digital edges a buzzer times, the DC current the analog solve
/// finds, or the audio samples the board's sample clock delivers. The audio
/// view wins once it has a sample, because only it knows what the coil carries
/// while the waveform is moving.
pub struct Speaker {
    buzzer: Buzzer,
    positive: u16,
    negative: u16,
    ohms: f32,
    rated_watts: f32,
    audio_plus: Option<f32>,
    audio_minus: Option<f32>,
    audio_seen: bool,
    /// Mean-square coil voltage, averaged over roughly 16 ms.
    audio_ms: f32,
    /// The DC component the tone detector subtracts.
    audio_dc: f32,
    /// The last sample's AC value, for zero crossings.
    audio_prev: f32,
    /// Crossings counted since the measurement window opened, and the
    /// samples in it. A window rather than the last half period keeps a
    /// crossover glitch from reading as a much higher note.
    audio_crossings: u32,
    audio_window: u32,
    audio_hz: u32,
}

/// Below this mean-square voltage the coil is not doing anything a person
/// would call sound. 10 mV RMS is far below the noise floor of these parts.
const AUDIBLE_MS: f32 = 1e-4;

impl Speaker {
    pub fn new(positive: u16, negative: u16, ohms: f32, rated_watts: f32) -> Self {
        Self {
            buzzer: Buzzer::new(positive),
            positive,
            negative,
            ohms,
            rated_watts,
            audio_plus: None,
            audio_minus: None,
            audio_seen: false,
            audio_ms: 0.0,
            audio_dc: 0.0,
            audio_prev: 0.0,
            audio_crossings: 0,
            audio_window: 0,
            audio_hz: 0,
        }
    }

    fn audio_state(&self) -> Option<PartState> {
        if !self.audio_seen {
            return None;
        }
        let watts = self.audio_ms / self.ohms.max(0.001);
        let milliwatts = (watts * 1000.0).round().clamp(0.0, 4_000_000.0) as u32;
        Some(PartState::Speaker {
            sounding: self.audio_ms > AUDIBLE_MS,
            hz: self.audio_hz,
            milliwatts,
            rated_milliwatts: (self.rated_watts * 1000.0).round().max(0.0) as u32,
        })
    }
}

impl Part for Speaker {
    fn drive(&self, _pin: PinId) -> Drive {
        Drive::HIGH_Z
    }

    fn set_pin(&mut self, pin: PinId, level: Level, now: Tick) {
        self.buzzer.set_pin(pin, level, now);
    }

    fn state(&self) -> PartState {
        if let Some(state) = self.audio_state() {
            return state;
        }
        let PartState::Tone { sounding, hz } = self.buzzer.state() else {
            return PartState::None;
        };
        PartState::Speaker {
            sounding,
            hz,
            // Only the solved circuit knows the coil current.
            milliwatts: 0,
            rated_milliwatts: (self.rated_watts * 1000.0).round().max(0.0) as u32,
        }
    }

    fn audio_sample(&mut self, pin: PinId, volts: f32) {
        if pin.0 == self.positive {
            self.audio_plus = Some(volts);
            self.audio_seen = true;
        } else if pin.0 == self.negative {
            self.audio_minus = Some(volts);
            self.audio_seen = true;
        }
    }

    fn audio_advance(&mut self, period_ns: u32) {
        let (Some(plus), Some(minus)) = (self.audio_plus, self.audio_minus) else {
            return;
        };
        let volts = plus - minus;
        // Power is the mean square of the whole coil voltage, DC included:
        // a coil with a standing current heats just as much as one carrying a
        // tone. The time constant is long enough to read a stable number from
        // a low note and short enough to follow a volume change.
        let seconds = period_ns as f32 / 1e9;
        let power_alpha = (seconds * core::f32::consts::TAU * 10.0).min(1.0);
        self.audio_ms += power_alpha * (volts * volts - self.audio_ms);
        // The tone detector needs the AC part alone, or a biased output would
        // never cross zero.
        let dc_alpha = (seconds * core::f32::consts::TAU * 2.0).min(1.0);
        self.audio_dc += dc_alpha * (volts - self.audio_dc);
        let ac = volts - self.audio_dc;
        let crossed = (self.audio_prev < 0.0 && ac >= 0.0) || (self.audio_prev > 0.0 && ac <= 0.0);
        if crossed {
            self.audio_crossings += 1;
        }
        self.audio_window += 1;
        // A tenth of a second spans 44 cycles of a low A, enough for a
        // stable count, and still follows a note change quickly.
        if self.audio_window >= 4_800 {
            let hz = self.audio_crossings as f32 * 5.0;
            if hz <= 20_000.0 {
                self.audio_hz = hz as u32;
            }
            self.audio_window = 0;
            self.audio_crossings = 0;
        }
        self.audio_prev = ac;
        self.audio_seen = true;
    }

    fn audio_active(&self) -> bool {
        true
    }

    fn speaker_rating(&self) -> Option<(f32, f32)> {
        Some((self.ohms, self.rated_watts))
    }
}

/// Parse a power rating in watts: `0.5`, `0.5W`, `500mW`.
fn parse_watts(text: &str) -> Option<f32> {
    let cleaned = text.trim();
    let (number, scale) = if let Some(milliwatts) = cleaned
        .strip_suffix("mW")
        .or_else(|| cleaned.strip_suffix("mw"))
    {
        (milliwatts, 1e-3)
    } else {
        (cleaned.trim_end_matches(['W', 'w']), 1.0)
    };
    let watts = number.trim().parse::<f32>().ok()? * scale;
    (watts > 0.0).then_some(watts)
}

/// Shorter than the narrowest legal 0.5 ms pulse, with glitch margin.
const MIN_PULSE_US: u64 = 100;
/// Longer than the widest legal 2.5 ms pulse, so a stuck edge cannot steer.
const MAX_PULSE_US: u64 = 5_000;

pub fn servo(part: &FlatPart) -> Result<Box<dyn Part>, BuildError> {
    let index = |name: &str| part.pins.iter().position(|p| p == name).map(|i| i as u16);
    let (Some(_gnd), Some(_vplus), Some(pwm)) = (index("GND"), index("V+"), index("PWM")) else {
        return Err(BuildError::Message(format!(
            "part {:?} has no GND/V+/PWM pins",
            part.id
        )));
    };
    Ok(Box::new(Servo::new(pwm)))
}

/// A hobby servo: a 50 Hz train where high time picks the angle. Supplies are
/// validated so a miswired part fails at build time.
pub struct Servo {
    pwm: u16,
    rising: Option<Tick>,
    degrees: u16,
}

impl Servo {
    pub fn new(pwm: u16) -> Self {
        Self {
            pwm,
            rising: None,
            degrees: 0,
        }
    }
}

impl Part for Servo {
    fn drive(&self, _pin: PinId) -> Drive {
        Drive::HIGH_Z
    }

    fn set_pin(&mut self, pin: PinId, level: Level, now: Tick) {
        if pin.0 != self.pwm {
            return;
        }
        if level == Level::High {
            self.rising = Some(now);
        } else if let Some(start) = self.rising.take()
            && let Some(degrees) = degrees_for(now.saturating_sub(start))
        {
            self.degrees = degrees;
        }
    }

    fn state(&self) -> PartState {
        PartState::Servo {
            degrees: self.degrees,
        }
    }
}

/// Pulse width in ticks to an angle, or `None` when the edge was not a command.
///
/// 0.5 ms is 0 degrees and 2.5 ms is 180, so 1.5 ms lands at 90. Out-of-range
/// widths are rejected rather than clamped, or a stray spike would slam the
/// horn to an end stop.
fn degrees_for(width: Tick) -> Option<u16> {
    let pulse_us = width / 1_000;
    if !(MIN_PULSE_US..=MAX_PULSE_US).contains(&pulse_us) {
        return None;
    }
    Some((pulse_us.saturating_sub(500) * 180 / 2_000).min(180) as u16)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pulse(servo: &mut Servo, at: Tick, width: Tick) {
        servo.set_pin(PinId(0), Level::High, at);
        servo.set_pin(PinId(0), Level::Low, at + width);
    }

    #[test]
    fn buzzer_reads_a_kilohertz_square_wave() {
        let mut buzzer = Buzzer::new(0);
        buzzer.set_pin(PinId(0), Level::High, 0);
        buzzer.set_pin(PinId(0), Level::Low, 500_000);
        buzzer.set_pin(PinId(0), Level::High, 1_000_000);
        assert_eq!(
            buzzer.state(),
            PartState::Tone {
                sounding: true,
                hz: 1_000
            }
        );
    }

    #[test]
    fn servo_maps_pulse_width_to_angle() {
        let mut servo = Servo::new(0);
        pulse(&mut servo, 0, 1_500_000);
        assert_eq!(servo.state(), PartState::Servo { degrees: 90 });
        pulse(&mut servo, 20_000_000, 500_000);
        assert_eq!(servo.state(), PartState::Servo { degrees: 0 });
        pulse(&mut servo, 40_000_000, 2_500_000);
        assert_eq!(servo.state(), PartState::Servo { degrees: 180 });
    }

    #[test]
    fn servo_ignores_a_glitch() {
        let mut servo = Servo::new(0);
        pulse(&mut servo, 0, 1_500_000);
        pulse(&mut servo, 20_000_000, 20_000);
        assert_eq!(servo.state(), PartState::Servo { degrees: 90 });
    }

    #[test]
    fn observers_never_drive() {
        let buzzer = Buzzer::new(0);
        let servo = Servo::new(0);
        for pin in 0..4 {
            assert_eq!(buzzer.drive(PinId(pin)), Drive::HIGH_Z);
            assert_eq!(servo.drive(PinId(pin)), Drive::HIGH_Z);
        }
    }

    #[test]
    fn a_speaker_carries_its_rating_and_the_tone_on_its_pins() {
        let mut speaker = Speaker::new(0, 1, 8.0, 0.5);
        speaker.set_pin(PinId(0), Level::High, 0);
        speaker.set_pin(PinId(0), Level::Low, 500_000);
        speaker.set_pin(PinId(0), Level::High, 1_000_000);
        assert_eq!(
            speaker.state(),
            PartState::Speaker {
                sounding: true,
                hz: 1_000,
                milliwatts: 0,
                rated_milliwatts: 500,
            }
        );
        assert_eq!(speaker.speaker_rating(), Some((8.0, 0.5)));
    }

    #[test]
    fn a_rating_is_written_with_the_units_a_dat_sheet_uses() {
        assert_eq!(crate::analog::parse_resistance("8"), Some(8.0));
        assert_eq!(crate::analog::parse_resistance("8R"), Some(8.0));
        assert_eq!(crate::analog::parse_resistance("4.7k"), Some(4_700.0));
        assert_eq!(parse_watts("0.5"), Some(0.5));
        assert_eq!(parse_watts("0.5W"), Some(0.5));
        assert_eq!(parse_watts("500mW"), Some(0.5));
        assert_eq!(parse_watts("0"), None);
    }
}
