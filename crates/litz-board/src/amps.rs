//! Audio amplifier parts.
//!
//! These are the chips between a DAC and a speaker: the LM386 and its small
//! class-AB cousins, the class-D modules that drive a bridge-tied load, and the
//! power op-amp that drives a full-size speaker from split rails. A board's
//! audio graph hands each one the voltage on its input pins at 48 kHz and
//! reads the result on its output pins. A speaker on the far side then reports
//! real coil power, so a clipped LM386 at 5 V and a PAM8403 at 3.3 V read
//! differently even when they play the same tune.
//!
//! The class-AB parts are circuit-level: [`crate::amp_circuit`] builds a small
//! netlist around an error amplifier, a bias spread and a complementary output
//! pair, and [`litz_analog`] solves it once per sample. That is where their
//! quiescent current, finite-gain error, crossover distortion, clipping and
//! frequency-dependent supply rejection come from. The class-D parts keep the
//! averaged switching model below: their edges are too short for a 48 kHz
//! step, so gain, rail clipping and the output filter are modelled without
//! pretending to resolve a switching cycle.
//!
//! Gain normally comes from the part's `gain` attribute (the resistor or pin
//! strap a builder would fit) and the supply from `supply`. The TPA2016 is the
//! exception: its I2C register file is shared with [`crate::tpa`], so a
//! firmware write to the fixed-gain register reaches the next sample.

use crate::amp_circuit::{AbCircuit, AbValues};
use crate::tpa;
use crate::{BuildError, flatten::FlatBoard, flatten::FlatPart};
use litz_core::{Drive, Level, Part, PinId, Tick};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

/// How a part behaves once it has an input sample.
#[derive(Clone, Copy)]
pub(crate) struct AmpConfig {
    /// Voltage gain from the differential input to the output swing.
    pub gain: f32,
    /// The quiescent output level before coupling.
    pub bias: f32,
    /// The lowest and highest voltage the output stage can reach.
    pub rail_low: f32,
    pub rail_high: f32,
    /// Corner of the output high-pass, or zero for a DC-coupled output.
    pub coupling_hz: f32,
    /// Corner of the one-pole output low-pass. Class-D modules filter their
    /// switching at a few tens of kilohertz; a class-AB part rolls off with
    /// its compensation.
    pub lowpass_hz: f32,
    /// Whether each channel drives a bridge-tied load (two output pins).
    pub bridge: bool,
}

/// The pins one channel of an amplifier uses.
pub(crate) struct ChannelPins {
    pub plus: u16,
    pub minus: Option<u16>,
    pub out_plus: u16,
    pub out_minus: Option<u16>,
}

struct Channel {
    pins: ChannelPins,
    plus: f32,
    minus: f32,
    out_plus: f32,
    out_minus: f32,
    lowpass: f32,
    highpass_in: f32,
    highpass_out: f32,
    /// Transistor-level output stages for this channel. A single-ended part
    /// has one; a bridge has two, driven with opposite signs.
    circuits: Vec<AbCircuit>,
    signs: Vec<f32>,
}

/// One or two amplifier channels.
pub(crate) struct Amplifier {
    channels: Vec<Channel>,
    config: AmpConfig,
    shutdown: Option<u16>,
    enabled: bool,
    /// The pin that carries the positive supply, if the part has one.
    supply_pin: Option<u16>,
    /// The voltage on that pin, updated by `audio_sample`.
    supply_volts: f32,
    /// The number of samples the output stage had to clip, for a test or a
    /// report that wants to know a part is being overdriven.
    clipped: u64,
    /// The I2C register file of a TPA2016, when this amplifier is one.
    control: Option<tpa::Handle>,
}

impl Amplifier {
    pub(crate) fn new(
        channels: Vec<ChannelPins>,
        config: AmpConfig,
        shutdown: Option<u16>,
    ) -> Self {
        let channels = channels
            .into_iter()
            .map(|pins| Channel {
                pins,
                plus: 0.0,
                minus: 0.0,
                out_plus: 0.0,
                out_minus: 0.0,
                lowpass: 0.0,
                highpass_in: 0.0,
                highpass_out: 0.0,
                circuits: Vec::new(),
                signs: Vec::new(),
            })
            .collect();
        Self {
            channels,
            config,
            shutdown,
            enabled: true,
            supply_pin: None,
            supply_volts: 0.0,
            clipped: 0,
            control: None,
        }
    }

    /// Let an I2C register file set the gain and mute the output.
    pub(crate) fn with_control(mut self, control: tpa::Handle) -> Self {
        self.control = Some(control);
        self
    }

    /// Attach transistor-level output stages. `per_channel` has one entry per
    /// channel; each entry is a list of `(values, input sign)` pairs, one for
    /// a single-ended output and two for a bridge.
    fn class_ab(
        &mut self,
        per_channel: Vec<Vec<(AbValues, f32)>>,
        supply_pin: Option<u16>,
        supply: f32,
    ) {
        for (channel, specs) in self.channels.iter_mut().zip(per_channel) {
            for (values, sign) in specs {
                if let Some(circuit) = AbCircuit::new(&values) {
                    channel.circuits.push(circuit);
                    channel.signs.push(sign);
                }
            }
        }
        self.supply_pin = supply_pin;
        self.supply_volts = supply;
    }

    /// Feed one channel directly, for a part whose input is digital rather
    /// than a pin (the MAX98357A's I2S receiver).
    pub(crate) fn feed(&mut self, channel: usize, plus: f32, minus: f32) {
        if let Some(channel) = self.channels.get_mut(channel) {
            channel.plus = plus;
            channel.minus = minus;
        }
    }

    pub(crate) fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    #[allow(dead_code)] // Read by the amplifier tests.
    pub(crate) fn clipped(&self) -> u64 {
        self.clipped
    }

    fn stage(
        config: &AmpConfig,
        channel: &mut Channel,
        dt: f32,
        clipped: &mut u64,
        enabled: bool,
        gain: f32,
    ) {
        let mut signal = (channel.plus - channel.minus) * gain;
        // One pole. The exponential form stays right at corners close to
        // Nyquist, where the linear `2 pi f dt` approximation no longer is.
        let lowpass_alpha = 1.0 - (-core::f32::consts::TAU * config.lowpass_hz * dt).exp();
        channel.lowpass += lowpass_alpha * (signal - channel.lowpass);
        signal = channel.lowpass;
        if config.coupling_hz > 0.0 {
            // y[n] = x[n] - x[n-1] + r*y[n-1], with r set by the corner.
            let r = (-core::f32::consts::TAU * config.coupling_hz * dt).exp();
            let y = signal - channel.highpass_in + r * channel.highpass_out;
            channel.highpass_in = signal;
            channel.highpass_out = y;
            signal = y;
        }
        if !enabled {
            channel.out_plus = 0.0;
            channel.out_minus = 0.0;
            return;
        }
        if config.bridge {
            let half = signal * 0.5;
            let plus = config.bias + half;
            let minus = config.bias - half;
            if plus < config.rail_low
                || plus > config.rail_high
                || minus < config.rail_low
                || minus > config.rail_high
            {
                *clipped += 1;
            }
            channel.out_plus = plus.clamp(config.rail_low, config.rail_high);
            channel.out_minus = minus.clamp(config.rail_low, config.rail_high);
        } else {
            let stage = config.bias + signal;
            if stage < config.rail_low || stage > config.rail_high {
                *clipped += 1;
            }
            let stage = stage.clamp(config.rail_low, config.rail_high);
            // An output coupling capacitor removes the quiescent level. The
            // part's pin carries the AC part alone, so a speaker on the far
            // side sees what the capacitor passes.
            channel.out_plus = if config.coupling_hz > 0.0 {
                stage - config.bias
            } else {
                stage
            };
            channel.out_minus = 0.0;
        }
    }

    fn step(&mut self, period_ns: u32) {
        let dt = period_ns as f32 / 1e9;
        let config = self.config;
        let enabled = self.enabled;
        let supply = self.supply_volts;
        // One lock per sample, not per channel: the register file changes at
        // the firmware's pace, so the cost is a read of seven bytes.
        let (gain, registers_enabled) = match &self.control {
            Some(control) => {
                let control = control
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                (control.gain(), control.speakers_enabled())
            }
            None => (config.gain, true),
        };
        let enabled = enabled && registers_enabled;
        let mut clipped = 0u64;
        for channel in &mut self.channels {
            if channel.circuits.is_empty() {
                Self::stage(&config, channel, dt, &mut clipped, enabled, gain);
                continue;
            }
            let input = channel.plus - channel.minus;
            let mut outputs = [0.0f32; 2];
            let mut solved = true;
            for (index, circuit) in channel.circuits.iter_mut().enumerate() {
                circuit.set_supply(supply);
                circuit.set_input(if enabled {
                    input * channel.signs[index]
                } else {
                    0.0
                });
                match circuit.step(dt as f64) {
                    Some(out) => outputs[index] = out,
                    None => {
                        solved = false;
                        break;
                    }
                }
            }
            if !solved {
                // A Newton failure at some extreme operating point is not a
                // reason to lose the audio; the behavioural stage takes over
                // for the rest of the run.
                channel.circuits.clear();
                channel.signs.clear();
                Self::stage(&config, channel, dt, &mut clipped, enabled, gain);
                continue;
            }
            if channel.circuits.len() == 2 {
                channel.out_plus = outputs[0];
                channel.out_minus = outputs[1];
            } else {
                channel.out_plus = outputs[0];
                channel.out_minus = 0.0;
            }
            if channel.circuits.iter().any(AbCircuit::clipped) {
                clipped += 1;
            }
        }
        self.clipped += clipped;
    }

    fn source(&self, pin: PinId) -> Option<f32> {
        for channel in &self.channels {
            if pin.0 == channel.pins.out_plus {
                return Some(channel.out_plus);
            }
            if channel.pins.out_minus == Some(pin.0) {
                return Some(channel.out_minus);
            }
        }
        None
    }

    fn input(&mut self, pin: PinId, volts: f32) {
        for channel in &mut self.channels {
            if pin.0 == channel.pins.plus {
                channel.plus = volts;
            } else if channel.pins.minus == Some(pin.0) {
                channel.minus = volts;
            }
        }
    }
}

impl Part for Amplifier {
    fn drive(&self, _pin: PinId) -> Drive {
        Drive::HIGH_Z
    }

    fn set_pin(&mut self, pin: PinId, level: Level, now: Tick) {
        let _ = now;
        if self.shutdown == Some(pin.0) {
            // Every part here enables on a high level: the LM4871 and TPA2016
            // have an active-low /SHUTDOWN, while the PAM and MAX modules use
            // a high SD pin. The model follows the pin name, and all of them
            // expose an enable-style name.
            self.enabled = level == Level::High;
        }
    }

    fn audio_sample(&mut self, pin: PinId, volts: f32) {
        if self.supply_pin == Some(pin.0) {
            self.supply_volts = volts;
        }
        self.input(pin, volts);
    }

    fn audio_advance(&mut self, period_ns: u32) {
        self.step(period_ns);
    }

    fn audio_source(&self, pin: PinId) -> Option<f32> {
        self.source(pin)
    }

    fn audio_active(&self) -> bool {
        true
    }
}

/// The register files the board's bus devices and pin parts share.
///
/// A TPA2016 has two faces: an I2C target and an audio part. Building each
/// from the same handle is what lets a firmware's gain write reach the next
/// audio sample without the audio graph knowing about buses.
#[derive(Default)]
pub(crate) struct AudioControls {
    tpa: BTreeMap<String, tpa::Handle>,
}

impl AudioControls {
    pub(crate) fn new(flat: &FlatBoard) -> Self {
        let mut controls = Self::default();
        for part in &flat.parts {
            if !matches!(&part.engine, crate::flatten::Engine::Builtin(engine) if engine == "tpa2016")
            {
                continue;
            }
            let control = Arc::new(Mutex::new(tpa::Tpa2016::default()));
            if let Some(gain) = attr_f32(part, "gain") {
                control
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .set_gain(gain);
            }
            controls.tpa.insert(part.id.clone(), control);
        }
        controls
    }

    pub(crate) fn tpa(&self, id: &str) -> Option<tpa::Handle> {
        self.tpa.get(id).cloned()
    }
}

fn pin(part: &FlatPart, name: &str) -> Result<u16, BuildError> {
    part.pins
        .iter()
        .position(|candidate| candidate == name)
        .map(|pin| pin as u16)
        .ok_or_else(|| BuildError::Message(format!("part {:?} has no {name} pin", part.id)))
}

fn optional(part: &FlatPart, name: &str) -> Option<u16> {
    part.pins
        .iter()
        .position(|candidate| candidate == name)
        .map(|pin| pin as u16)
}

fn attr_f32(part: &FlatPart, name: &str) -> Option<f32> {
    part.attrs
        .get(name)
        .and_then(|text| text.trim().parse::<f32>().ok())
}

fn gain(part: &FlatPart, default: f32) -> f32 {
    attr_f32(part, "gain").unwrap_or(default).max(0.0)
}

fn supply(part: &FlatPart, default: f32) -> f32 {
    attr_f32(part, "supply").unwrap_or(default).max(0.0)
}

/// A single-supply class-AB stage: the output swings between the saturation
/// voltages of the output transistors, biased at half the supply.
fn single_supply(gain: f32, supply: f32, coupling_hz: f32, lowpass_hz: f32) -> AmpConfig {
    AmpConfig {
        gain,
        bias: supply / 2.0,
        rail_low: 0.12,
        rail_high: (supply - 0.12).max(0.12),
        coupling_hz,
        lowpass_hz,
        bridge: false,
    }
}

/// A single-supply bridge stage: both outputs sit at the same quiescent level
/// and move in opposite directions, so the load sees twice the single-ended
/// swing and no DC.
fn bridge_supply(gain: f32, supply: f32, rail_loss: f32, lowpass_hz: f32) -> AmpConfig {
    AmpConfig {
        gain,
        bias: supply / 2.0,
        rail_low: rail_loss,
        rail_high: (supply - rail_loss).max(rail_loss),
        coupling_hz: 0.0,
        lowpass_hz,
        bridge: true,
    }
}

/// LM386: the small class-AB speaker amplifier. Gain is 20 with the gain pins
/// open and 200 with a capacitor across them, which the `gain` attribute
/// selects. Its output is AC-coupled, as the application circuit requires.
pub fn lm386(part: &FlatPart) -> Result<Box<dyn Part>, BuildError> {
    let supply = supply(part, 5.0);
    let gain = gain(part, 20.0);
    let mut amp = Amplifier::new(
        vec![ChannelPins {
            plus: pin(part, "IN+")?,
            minus: Some(pin(part, "IN-")?),
            out_plus: pin(part, "OUT")?,
            out_minus: None,
        }],
        single_supply(gain, supply, 20.0, 300_000.0),
        None,
    );
    amp.class_ab(
        vec![vec![(
            AbValues {
                gain,
                supply,
                coupled: true,
                split: false,
                load_ohms: 8.0,
            },
            1.0,
        )]],
        optional(part, "VS"),
        supply,
    );
    Ok(Box::new(amp))
}

/// TDA2822M: two class-AB channels in one package, usually used for a small
/// stereo pair.
pub fn tda2822m(part: &FlatPart) -> Result<Box<dyn Part>, BuildError> {
    let supply = supply(part, 9.0);
    let gain = gain(part, 90.0);
    let mut amp = Amplifier::new(
        vec![
            ChannelPins {
                plus: pin(part, "IN1+")?,
                minus: Some(pin(part, "IN1-")?),
                out_plus: pin(part, "OUT1")?,
                out_minus: None,
            },
            ChannelPins {
                plus: pin(part, "IN2+")?,
                minus: Some(pin(part, "IN2-")?),
                out_plus: pin(part, "OUT2")?,
                out_minus: None,
            },
        ],
        single_supply(gain, supply, 20.0, 80_000.0),
        None,
    );
    let values = AbValues {
        gain,
        supply,
        coupled: true,
        split: false,
        load_ohms: 8.0,
    };
    amp.class_ab(
        vec![vec![(values, 1.0)], vec![(values, 1.0)]],
        optional(part, "VCC"),
        supply,
    );
    Ok(Box::new(amp))
}

/// LM4871: a bridge-tied class-AB amplifier. The gain is set by the feedback
/// resistors in the application circuit; `gain` defaults to 10.
pub fn lm4871(part: &FlatPart) -> Result<Box<dyn Part>, BuildError> {
    let supply = supply(part, 5.0);
    let gain = gain(part, 10.0);
    let mut amp = Amplifier::new(
        vec![ChannelPins {
            plus: pin(part, "IN+")?,
            minus: Some(pin(part, "IN-")?),
            out_plus: pin(part, "VO1")?,
            out_minus: Some(pin(part, "VO2")?),
        }],
        bridge_supply(gain, supply, 0.2, 40_000.0),
        optional(part, "SHUTDOWN"),
    );
    // Each half swings half the differential output. The load is shared, so
    // each output stage works into twice the speaker resistance.
    let half = bridge_half_gain(gain);
    let values = AbValues {
        gain: half,
        supply,
        coupled: false,
        split: false,
        load_ohms: 16.0,
    };
    amp.class_ab(
        vec![vec![(values, 1.0), (values, -1.0)]],
        optional(part, "VDD"),
        supply,
    );
    Ok(Box::new(amp))
}

/// A bridge half needs at least unity gain for the feedback divider to exist.
fn bridge_half_gain(gain: f32) -> f32 {
    (gain * 0.5).max(1.0)
}

/// PAM8403: a stereo class-D module with a bridge-tied output per channel.
pub fn pam8403(part: &FlatPart) -> Result<Box<dyn Part>, BuildError> {
    let supply = supply(part, 5.0);
    Ok(Box::new(Amplifier::new(
        vec![
            ChannelPins {
                plus: pin(part, "INL")?,
                minus: None,
                out_plus: pin(part, "OUTL+")?,
                out_minus: Some(pin(part, "OUTL-")?),
            },
            ChannelPins {
                plus: pin(part, "INR")?,
                minus: None,
                out_plus: pin(part, "OUTR+")?,
                out_minus: Some(pin(part, "OUTR-")?),
            },
        ],
        bridge_supply(gain(part, 16.0), supply, 0.1, 22_000.0),
        optional(part, "SHDN"),
    )))
}

/// PAM8302: a mono class-D module, the 2.5 W sibling of the PAM8403.
pub fn pam8302(part: &FlatPart) -> Result<Box<dyn Part>, BuildError> {
    let supply = supply(part, 5.0);
    Ok(Box::new(Amplifier::new(
        vec![ChannelPins {
            plus: pin(part, "IN+")?,
            minus: Some(pin(part, "IN-")?),
            out_plus: pin(part, "OUT+")?,
            out_minus: Some(pin(part, "OUT-")?),
        }],
        bridge_supply(gain(part, 16.0), supply, 0.1, 22_000.0),
        optional(part, "SD"),
    )))
}

/// TPA2016: a class-D amplifier with I2C gain control. Register 5 sets the
/// fixed gain in 1 dB steps, and register 1's speaker-enable bits mute it;
/// both are read on every audio sample. The `gain` attribute seeds register 5
/// so a diagram that never writes the bus still plays at the gain it asks for.
pub fn tpa2016(part: &FlatPart) -> Result<Box<dyn Part>, BuildError> {
    tpa2016_with_control(part, None)
}

pub(crate) fn tpa2016_with_control(
    part: &FlatPart,
    control: Option<tpa::Handle>,
) -> Result<Box<dyn Part>, BuildError> {
    let supply = supply(part, 5.0);
    let control = control.unwrap_or_else(|| Arc::new(Mutex::new(tpa::Tpa2016::default())));
    if let Some(gain) = attr_f32(part, "gain") {
        control
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .set_gain(gain);
    }
    let initial = control
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .gain();
    let amp = Amplifier::new(
        vec![ChannelPins {
            plus: pin(part, "IN+")?,
            minus: Some(pin(part, "IN-")?),
            out_plus: pin(part, "OUT+")?,
            out_minus: Some(pin(part, "OUT-")?),
        }],
        bridge_supply(initial, supply, 0.1, 22_000.0),
        optional(part, "SHDN"),
    )
    .with_control(control);
    Ok(Box::new(amp))
}

/// LM1875: a power op-amp on split rails, the part a hi-fi build reaches for.
/// The `supply` attribute is the positive rail; the negative one is its mirror.
pub fn lm1875(part: &FlatPart) -> Result<Box<dyn Part>, BuildError> {
    let supply = supply(part, 25.0);
    let gain = gain(part, 20.0);
    let config = AmpConfig {
        gain,
        bias: 0.0,
        rail_low: -(supply - 1.0),
        rail_high: supply - 1.0,
        coupling_hz: 0.0,
        lowpass_hz: 100_000.0,
        bridge: false,
    };
    let mut amp = Amplifier::new(
        vec![ChannelPins {
            plus: pin(part, "IN+")?,
            minus: Some(pin(part, "IN-")?),
            out_plus: pin(part, "OUT")?,
            out_minus: None,
        }],
        config,
        None,
    );
    amp.class_ab(
        vec![vec![(
            AbValues {
                gain,
                supply,
                coupled: false,
                split: true,
                load_ohms: 8.0,
            },
            1.0,
        )]],
        optional(part, "V+"),
        supply,
    );
    Ok(Box::new(amp))
}

// ---------------------------------------------------------------------------
// I2S input

/// A receiver for the I2S wire format: data is MSB-first and left-justified,
/// one bit per rising BCLK, with the left channel selected while LRC is low.
/// The first 16 bits of each slot are the sample; a 24-bit slot is truncated
/// to the same 16, which is the range these parts actually play.
pub(crate) struct I2sReceiver {
    bclk: u16,
    lrc: u16,
    din: u16,
    bclk_high: bool,
    din_high: bool,
    shift: u32,
    bits: u8,
    left: bool,
    sample: [i16; 2],
}

impl I2sReceiver {
    pub(crate) fn new(bclk: u16, lrc: u16, din: u16) -> Self {
        Self {
            bclk,
            lrc,
            din,
            bclk_high: false,
            din_high: false,
            shift: 0,
            bits: 0,
            left: true,
            sample: [0, 0],
        }
    }

    pub(crate) fn pins(&self) -> [u16; 3] {
        [self.bclk, self.lrc, self.din]
    }

    /// Feed one pin edge. Returns the channel and sample when LRC closes a
    /// frame, so a part can scale it immediately.
    pub(crate) fn set_pin(&mut self, pin: u16, level: Level, _now: Tick) -> Option<(usize, i16)> {
        if pin == self.lrc {
            let left = level == Level::Low;
            let closed = if self.bits >= 16 {
                let shift = self.bits - 16;
                let value = (self.shift >> shift) as i16;
                let channel = if self.left { 0 } else { 1 };
                self.sample[channel] = value;
                Some((channel, value))
            } else {
                None
            };
            self.shift = 0;
            self.bits = 0;
            self.left = left;
            return closed;
        }
        if pin == self.din {
            self.din_high = level == Level::High;
            return None;
        }
        if pin != self.bclk {
            return None;
        }
        let high = level == Level::High;
        let rising = !self.bclk_high && high;
        self.bclk_high = high;
        if !rising {
            return None;
        }
        self.shift = (self.shift << 1) | u32::from(self.din_high);
        self.bits = self.bits.saturating_add(1);
        None
    }

    /// The most recent sample of one channel, already converted to a voltage
    /// around `bias` with `full_scale` volts for a full-code sample.
    pub(crate) fn volts(&self, channel: usize, bias: f32, full_scale: f32) -> f32 {
        let sample = self.sample.get(channel).copied().unwrap_or(0);
        bias + (sample as f32 / 32_768.0) * full_scale
    }
}

/// MAX98357A: an I2S DAC and class-D amplifier in one module. The digital
/// input is real I2S, decoded on BCLK and LRC; SD_MODE enables the output.
/// Full-scale digital reaches the rails, so a firmware that does not attenuate
/// its samples clips exactly as the module would.
pub struct Max98357a {
    receiver: I2sReceiver,
    amp: Amplifier,
    sd: u16,
    full_scale: f32,
}

impl Max98357a {
    pub(crate) fn new(receiver: I2sReceiver, amp: Amplifier, sd: u16, full_scale: f32) -> Self {
        Self {
            receiver,
            amp,
            sd,
            full_scale,
        }
    }

    /// Both channels of one frame, averaged, in volts around silence.
    fn feed_received(&mut self) {
        let left = self.receiver.volts(0, 0.0, self.full_scale);
        let right = self.receiver.volts(1, 0.0, self.full_scale);
        self.amp.feed(0, (left + right) * 0.5, 0.0);
    }
}

impl Part for Max98357a {
    fn drive(&self, _pin: PinId) -> Drive {
        Drive::HIGH_Z
    }

    fn set_pin(&mut self, pin: PinId, level: Level, now: Tick) {
        if pin.0 == self.sd {
            self.amp.set_enabled(level == Level::High);
            return;
        }
        if self.receiver.pins().contains(&pin.0)
            && self.receiver.set_pin(pin.0, level, now).is_some()
        {
            self.feed_received();
        }
    }

    fn audio_advance(&mut self, period_ns: u32) {
        self.amp.step(period_ns);
    }

    fn audio_source(&self, pin: PinId) -> Option<f32> {
        self.amp.source(pin)
    }

    fn audio_active(&self) -> bool {
        true
    }
}

pub fn max98357a(part: &FlatPart) -> Result<Box<dyn Part>, BuildError> {
    let supply = supply(part, 5.0);
    let gain = gain(part, 3.0);
    let config = bridge_supply(gain, supply, 0.1, 22_000.0);
    let amp = Amplifier::new(
        vec![ChannelPins {
            plus: u16::MAX,
            minus: None,
            out_plus: pin(part, "OUT+")?,
            out_minus: Some(pin(part, "OUT-")?),
        }],
        config,
        None,
    );
    Ok(Box::new(Max98357a::new(
        I2sReceiver::new(pin(part, "BCLK")?, pin(part, "LRC")?, pin(part, "DIN")?),
        amp,
        pin(part, "SD_MODE")?,
        // A full-code sample, divided by the stage gain, is exactly the
        // swing that reaches the rail.
        if gain > 0.0 { supply / gain } else { supply },
    )))
}

/// A plain I2S DAC module, the PCM5102A-class part that turns the wire into
/// a line output. Its outputs are the decoded samples around a 1.65 V bias,
/// ready for an amplifier or a recording.
pub struct I2sDac {
    receiver: I2sReceiver,
    lout: u16,
    rout: u16,
}

impl I2sDac {
    pub(crate) fn new(bclk: u16, lrc: u16, din: u16, lout: u16, rout: u16) -> Self {
        Self {
            receiver: I2sReceiver::new(bclk, lrc, din),
            lout,
            rout,
        }
    }
}

impl Part for I2sDac {
    fn drive(&self, _pin: PinId) -> Drive {
        Drive::HIGH_Z
    }

    fn set_pin(&mut self, pin: PinId, level: Level, now: Tick) {
        self.receiver.set_pin(pin.0, level, now);
    }

    fn audio_source(&self, pin: PinId) -> Option<f32> {
        if pin.0 == self.lout {
            Some(self.receiver.volts(0, 1.65, 1.65))
        } else if pin.0 == self.rout {
            Some(self.receiver.volts(1, 1.65, 1.65))
        } else {
            None
        }
    }

    fn audio_active(&self) -> bool {
        true
    }
}

pub fn i2s_dac(part: &FlatPart) -> Result<Box<dyn Part>, BuildError> {
    Ok(Box::new(I2sDac::new(
        pin(part, "BCLK")?,
        pin(part, "LRC")?,
        pin(part, "DIN")?,
        pin(part, "LOUT")?,
        pin(part, "ROUT")?,
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn channel(
        plus: u16,
        minus: Option<u16>,
        out_plus: u16,
        out_minus: Option<u16>,
    ) -> ChannelPins {
        ChannelPins {
            plus,
            minus,
            out_plus,
            out_minus,
        }
    }

    fn amp(config: AmpConfig, channels: Vec<ChannelPins>) -> Amplifier {
        Amplifier::new(channels, config, None)
    }

    fn flat(config: AmpConfig) -> AmpConfig {
        AmpConfig {
            coupling_hz: 0.0,
            lowpass_hz: 1e9,
            ..config
        }
    }

    #[test]
    fn a_single_ended_stage_multiplies_the_input_and_stops_at_the_rail() {
        let config = flat(single_supply(20.0, 5.0, 0.0, 1e9));
        let mut amp = amp(config, vec![channel(0, Some(1), 2, None)]);
        amp.audio_sample(PinId(0), 0.01);
        amp.audio_advance(20_833);
        assert!((amp.audio_source(PinId(2)).unwrap() - 2.7).abs() < 1e-4);
        amp.audio_sample(PinId(0), 1.0);
        amp.audio_advance(20_833);
        assert!((amp.audio_source(PinId(2)).unwrap() - 4.88).abs() < 1e-4);
        assert!(amp.clipped() > 0);
    }

    #[test]
    fn a_bridge_stage_moves_both_outputs_in_opposition() {
        let config = flat(bridge_supply(10.0, 5.0, 0.2, 1e9));
        let mut amp = amp(config, vec![channel(0, Some(1), 2, Some(3))]);
        amp.audio_sample(PinId(0), 0.2);
        amp.audio_advance(20_833);
        let plus = amp.audio_source(PinId(2)).unwrap();
        let minus = amp.audio_source(PinId(3)).unwrap();
        assert!((plus - 3.5).abs() < 1e-4);
        assert!((minus - 1.5).abs() < 1e-4);
        assert!((plus - minus - 2.0).abs() < 1e-4);
    }

    #[test]
    fn a_shutdown_stage_lets_go_of_both_outputs() {
        let config = flat(bridge_supply(10.0, 5.0, 0.2, 1e9));
        let mut amp = Amplifier::new(vec![channel(0, Some(1), 2, Some(3))], config, Some(4));
        amp.set_pin(PinId(4), Level::Low, 0);
        amp.audio_sample(PinId(0), 0.2);
        amp.audio_advance(20_833);
        assert_eq!(amp.audio_source(PinId(2)), Some(0.0));
        assert_eq!(amp.audio_source(PinId(3)), Some(0.0));
    }

    #[test]
    fn an_i2s_receiver_at_16_khz_keeps_a_440_hz_wave() {
        let mut receiver = I2sReceiver::new(0, 1, 2);
        let mut now = 0u64;
        let mut volts = Vec::new();
        let mut feed = |receiver: &mut I2sReceiver, sample: i16, level: Level| {
            for bit in (0..16).rev() {
                let bit_level = if sample & (1 << bit) != 0 {
                    Level::High
                } else {
                    Level::Low
                };
                receiver.set_pin(2, bit_level, now);
                receiver.set_pin(0, Level::Low, now);
                now += 1_953;
                receiver.set_pin(0, Level::High, now);
            }
            receiver.set_pin(1, level, now);
        };
        for index in 0..3_200 {
            let phase = core::f64::consts::TAU * 440.0 * index as f64 / 16_000.0;
            let sample = (phase.sin() * 16_384.0) as i16;
            feed(&mut receiver, sample, Level::Low);
            feed(&mut receiver, sample, Level::High);
            volts.push(receiver.volts(0, 0.0, 1.0));
        }
        let mean = volts.iter().sum::<f32>() / volts.len() as f32;
        let crossings = volts
            .windows(2)
            .filter(|pair| (pair[0] - mean) < 0.0 && (pair[1] - mean) >= 0.0)
            .count();
        let hz = crossings as f32 / (3_200.0 / 16_000.0);
        assert!((hz - 440.0).abs() < 10.0, "measured {hz} Hz");
    }

    /// A 16-bit left channel and a silent right channel, in the I2S wire
    /// order: LRC low selects left, the MSB follows the first rising BCLK.
    #[test]
    fn an_i2s_receiver_latches_the_left_channel() {
        let mut receiver = I2sReceiver::new(0, 1, 2);
        receiver.set_pin(1, Level::Low, 0);
        let sample = 0x1234u16;
        for bit in (0..16).rev() {
            let level = if sample & (1 << bit) != 0 {
                Level::High
            } else {
                Level::Low
            };
            receiver.set_pin(2, level, 0);
            receiver.set_pin(0, Level::Low, 0);
            receiver.set_pin(0, Level::High, 0);
        }
        // The LRC edge closes the left slot and starts the right one.
        receiver.set_pin(1, Level::High, 48_000);
        assert_eq!(receiver.volts(0, 0.0, 1.0), 0x1234i16 as f32 / 32_768.0);
        receiver.set_pin(0, Level::Low, 48_000);
        receiver.set_pin(0, Level::High, 48_000);
    }
}
