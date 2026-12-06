//! The board's audio graph, sampled at 48 kHz.
//!
//! A digital run resolves every net to a level, and the analog view resolves a
//! DC operating point. Neither carries a waveform through a capacitor or an
//! amplifier: a speaker behind a coupling capacitor sees no voltage at DC, and
//! a class-D amplifier's output is not a level at all. This module adds a third,
//! narrow view. At a fixed sample rate it asks each part for the voltage it
//! sources on a pin, resolves the nets the way the digital runtime does, and
//! hands the result back to every part on the net through
//! [`Part::audio_sample`](litz_core::Part::audio_sample). The parts own the
//! behaviour that matters: gain, clipping against the rails, output coupling,
//! a speaker's coil power and the zero crossings a tone is measured from. The
//! graph only routes voltages between them and, when asked, records the result
//! as 16-bit samples.
//!
//! The graph is deliberately not a second SPICE solve. It has no small-signal
//! matrix, no feedback resistors and no parasitic capacitance. What it carries
//! is the signal path a diagram actually draws: a source on a net, an amplifier
//! that scales and clips it, and a speaker that turns the voltage into power.
//! That is enough to hear a firmware's output and to tell a clipped tone from a
//! clean one, which is what the part models promise.

use crate::analog::AnalogConfig;
use crate::flatten::{Endpoint, Engine, FlatBoard, Rail};
use litz_core::{Part, PinId, TICKS_PER_SEC, Tick};
use std::collections::BTreeMap;

/// The audio sample clock. 48 kHz is the rate of the codecs these boards carry
/// and divides every common I2S rate exactly.
pub const RATE_HZ: u32 = 48_000;
/// One sample period in nanoseconds, rounded down. The deadline of sample `n`
/// is computed from `n` rather than accumulated, so the clock never drifts.
const PERIOD_NS: u32 = (TICKS_PER_SEC / RATE_HZ as u64) as u32;
/// Full scale for a recorded sample. A 5 V amplifier can swing past this, and
/// the recorder clips there rather than wrapping.
const CAPTURE_FULL_SCALE: f32 = 5.0;
/// Corner of the DC blocker the recorder applies, so a line output's bias does
/// not become a WAV offset.
const CAPTURE_DC_HZ: f32 = 5.0;

/// Where a recorded waveform is taken from.
#[derive(Clone, Copy, Debug)]
enum Target {
    /// The voltage between two pins of one part, which is what a speaker's
    /// voice coil carries.
    Pins { part: usize, plus: u16, minus: u16 },
}

struct Capture {
    samples: Vec<i16>,
    dc: f32,
}

#[derive(Default)]
pub(crate) struct AudioGraph {
    active: bool,
    /// Parts that take part in the graph, in flat order.
    active_parts: Vec<usize>,
    /// `(part, pin)` on each net.
    net_parts: Vec<Vec<(usize, u16)>>,
    /// The net each part pin sits on, or `u16::MAX` when the pin is unwired.
    pin_net: Vec<Vec<u16>>,
    /// The supply rail on each net, if one is wired there. A rail is a stiff
    /// source: it fixes the net instead of mixing with a part's output.
    net_rails: Vec<Option<Rail>>,
    /// The resolved voltage on each net at the current sample.
    volts: Vec<f32>,
    index: u64,
    next_at: Option<Tick>,
    capture: Option<Capture>,
    target: Option<Target>,
}

impl AudioGraph {
    pub(crate) fn build(flat: &FlatBoard, parts: &[Box<dyn Part>]) -> Self {
        let active_parts: Vec<usize> = parts
            .iter()
            .enumerate()
            .filter(|(_, part)| part.audio_active())
            .map(|(index, _)| index)
            .collect();
        let mut net_parts = vec![Vec::new(); flat.nets.len()];
        for (net, endpoints) in flat.nets.iter().enumerate() {
            for endpoint in endpoints {
                if let Endpoint::Part { part, pin } = endpoint {
                    net_parts[net].push((usize::from(*part), *pin));
                }
            }
        }
        let mut pin_net: Vec<Vec<u16>> = flat
            .parts
            .iter()
            .map(|part| vec![u16::MAX; part.pins.len()])
            .collect();
        let mut net_rails = vec![None; flat.nets.len()];
        for (net, endpoints) in flat.nets.iter().enumerate() {
            for endpoint in endpoints {
                match endpoint {
                    Endpoint::Part { part, pin } => {
                        if let Some(pins) = pin_net.get_mut(usize::from(*part))
                            && let Some(slot) = pins.get_mut(usize::from(*pin))
                        {
                            *slot = net as u16;
                        }
                    }
                    Endpoint::Rail(rail) | Endpoint::BoardRail { rail, .. } => {
                        net_rails[net] = Some(*rail);
                    }
                    Endpoint::Chip(_) | Endpoint::ChipOn { .. } => {}
                }
            }
        }
        Self {
            active: !active_parts.is_empty(),
            active_parts,
            net_parts,
            pin_net,
            net_rails,
            volts: vec![0.0; flat.nets.len()],
            index: 0,
            next_at: None,
            capture: None,
            target: None,
        }
    }

    /// Turn the sample clock on once a part has declared audio. The first
    /// sample is taken at tick zero so a capture starts with the run.
    pub(crate) fn start(&mut self) {
        if self.active && self.next_at.is_none() {
            self.next_at = Some(0);
        }
    }

    pub(crate) fn is_active(&self) -> bool {
        self.active
    }

    pub(crate) fn next_event(&self) -> Option<Tick> {
        self.next_at
    }

    /// Record the voltage between a part's two pins. `None` when the part has
    /// no such pair, so a caller can report that instead of writing silence.
    pub(crate) fn select_capture(
        &mut self,
        flat: &FlatBoard,
        id: Option<&str>,
    ) -> Result<(), String> {
        let index = match id {
            Some(id) => flat
                .parts
                .iter()
                .position(|part| part.id == id)
                .ok_or_else(|| format!("the circuit has no part {id:?}"))?,
            None => flat
                .parts
                .iter()
                .position(
                    |part| matches!(&part.engine, Engine::Builtin(engine) if engine == "speaker"),
                )
                .or_else(|| {
                    self.active_parts.iter().copied().find(|&index| {
                        let pins = &flat.parts[index].pins;
                        pins.iter()
                            .any(|pin| pin == "OUT" || pin == "OUT+" || pin == "LOUT")
                    })
                })
                .ok_or_else(|| {
                    "the circuit has no speaker or audio output to record".to_string()
                })?,
        };
        let pins = &flat.parts[index].pins;
        let named = |names: &[&str]| {
            names
                .iter()
                .find_map(|name| pins.iter().position(|pin| pin == name))
                .map(|pin| pin as u16)
        };
        let (plus, minus) = if pins.iter().any(|pin| pin == "1") {
            (named(&["1"]), named(&["2"]))
        } else if pins.iter().any(|pin| pin == "OUT+") {
            (named(&["OUT+"]), named(&["OUT-"]))
        } else if pins.iter().any(|pin| pin == "LOUT") {
            (named(&["LOUT"]), named(&["GND"]))
        } else {
            (named(&["OUT"]), named(&["GND"]))
        };
        let (Some(plus), Some(minus)) = (plus, minus) else {
            return Err(format!(
                "part {:?} has no pair of output pins to record",
                flat.parts[index].id
            ));
        };
        self.target = Some(Target::Pins {
            part: index,
            plus,
            minus,
        });
        self.capture = Some(Capture {
            samples: Vec::new(),
            dc: 0.0,
        });
        Ok(())
    }

    pub(crate) fn take_capture(&mut self) -> Option<Vec<i16>> {
        self.capture
            .as_mut()
            .map(|capture| std::mem::take(&mut capture.samples))
    }

    pub(crate) fn capture_len(&self) -> usize {
        self.capture
            .as_ref()
            .map_or(0, |capture| capture.samples.len())
    }

    /// Run every sample whose deadline is at or before `now`.
    pub(crate) fn advance_to(
        &mut self,
        now: Tick,
        parts: &mut [Box<dyn Part>],
        flat: &FlatBoard,
        chip_analog: &BTreeMap<(u16, u8), f64>,
        config: &AnalogConfig,
    ) {
        while let Some(at) = self.next_at.filter(|at| *at <= now) {
            self.step(parts, flat, chip_analog, config);
            self.index += 1;
            let next =
                (u128::from(self.index) * u128::from(TICKS_PER_SEC) / u128::from(RATE_HZ)) as Tick;
            self.next_at = Some(next);
            debug_assert!(self.next_at != Some(at), "the audio clock must advance");
        }
    }

    fn step(
        &mut self,
        parts: &mut [Box<dyn Part>],
        flat: &FlatBoard,
        chip_analog: &BTreeMap<(u16, u8), f64>,
        config: &AnalogConfig,
    ) {
        for &index in &self.active_parts {
            parts[index].audio_advance(PERIOD_NS);
        }
        for net in 0..self.volts.len() {
            // A rail is a stiff source. It fixes the net instead of averaging
            // with a part, which is what makes a speaker wired straight to
            // 3V3 see the same voltage the analog view solves.
            if let Some(rail) = self.net_rails[net] {
                self.volts[net] = rail_volts(rail, config);
                continue;
            }
            let mut sum = 0.0f32;
            let mut count = 0u32;
            for &(index, pin) in &self.net_parts[net] {
                if let Some(volts) = parts[index].audio_source(PinId(pin)) {
                    sum += volts;
                    count += 1;
                }
            }
            // A chip's own DAC drives its pad from the vendor model rather
            // than from a part, so it is a source on the same net.
            for (&(board, gpio), &volts) in chip_analog {
                let endpoint = Endpoint::chip(board, gpio);
                if flat.endpoint_net.get(&endpoint) == Some(&(net as u16)) {
                    sum += volts as f32;
                    count += 1;
                }
            }
            self.volts[net] = if count == 0 { 0.0 } else { sum / count as f32 };
        }
        for net in 0..self.volts.len() {
            let volts = self.volts[net];
            for &(index, pin) in &self.net_parts[net] {
                parts[index].audio_sample(PinId(pin), volts);
            }
        }
        if let Some(Target::Pins { part, plus, minus }) = self.target
            && let Some(capture) = &mut self.capture
        {
            let plus = self
                .pin_net
                .get(part)
                .and_then(|pins| pins.get(usize::from(plus)))
                .copied()
                .filter(|net| *net != u16::MAX)
                .map_or(0.0, |net| self.volts[usize::from(net)]);
            let minus = self
                .pin_net
                .get(part)
                .and_then(|pins| pins.get(usize::from(minus)))
                .copied()
                .filter(|net| *net != u16::MAX)
                .map_or(0.0, |net| self.volts[usize::from(net)]);
            let volts = plus - minus;
            // A one-pole DC blocker. A line output sits at half its rail; a
            // WAV should not.
            let alpha = (core::f32::consts::TAU * CAPTURE_DC_HZ / RATE_HZ as f32).min(1.0);
            capture.dc += alpha * (volts - capture.dc);
            let sample = (volts - capture.dc) / CAPTURE_FULL_SCALE;
            let sample = (sample.clamp(-1.0, 1.0) * i16::MAX as f32).round() as i16;
            capture.samples.push(sample);
        }
    }
}

/// Encode signed 16-bit mono samples as a RIFF/WAVE file. The header is the
/// canonical 44-byte one, so any player or editor reads it.
pub fn wav_bytes(samples: &[i16], rate: u32) -> Vec<u8> {
    let data_bytes = (samples.len() * 2) as u32;
    let mut bytes = Vec::with_capacity(44 + samples.len() * 2);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes()); // PCM
    bytes.extend_from_slice(&1u16.to_le_bytes()); // mono
    bytes.extend_from_slice(&rate.to_le_bytes());
    bytes.extend_from_slice(&(rate * 2).to_le_bytes());
    bytes.extend_from_slice(&2u16.to_le_bytes());
    bytes.extend_from_slice(&16u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data_bytes.to_le_bytes());
    for sample in samples {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    bytes
}

/// Write signed 16-bit mono samples to `path` as a RIFF/WAVE file.
pub fn write_wav(path: &std::path::Path, samples: &[i16], rate: u32) -> std::io::Result<()> {
    std::fs::write(path, wav_bytes(samples, rate))
}

/// The voltage a rail holds in the audio view.
fn rail_volts(rail: Rail, config: &AnalogConfig) -> f32 {
    match rail {
        Rail::Gnd => 0.0,
        Rail::V33 => config.v33 as f32,
        Rail::V5 => config.v5 as f32,
        Rail::Vin => config.vin as f32,
    }
}
