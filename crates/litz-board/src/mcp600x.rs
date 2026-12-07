//! The Microchip MCP600x rail-to-rail op-amp family: one, two or four
//! amplifiers in one package.
//!
//! The parts have no digital behaviour. Their pins exist so a diagram can wire
//! them and so the analog and audio views can find their inputs and output.
//! [`crate::analog`] drives each output from the differential input at DC, and
//! [`crate::audio`] solves the same channel once per 48 kHz sample, which is
//! what makes a summing mixer or a voltage follower audible.
//!
//! Pin names follow the datasheet: `VDD`/`VSS` for the supply, and `VIN+`,
//! `VIN-`, `VOUT` with an `A` through `D` suffix when the package has more
//! than one amplifier. The generic `litz-opamp` keeps its short `+`, `-`,
//! `OUT` names; both spellings reach the same model.

use crate::BuildError;
use crate::flatten::FlatPart;
use litz_core::{Drive, Level, Part, PartState, PinId, Tick};

/// One amplifier channel, addressed by pin index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Channel {
    pub plus: u16,
    pub minus: u16,
    pub out: u16,
}

/// The engines this module builds.
pub(crate) fn is_engine(engine: &str) -> bool {
    matches!(engine, "mcp6001" | "mcp6002" | "mcp6004")
}

/// The number of amplifiers a manifest's engine names.
pub(crate) fn count(engine: &str) -> Option<usize> {
    match engine {
        "mcp6001" => Some(1),
        "mcp6002" => Some(2),
        "mcp6004" => Some(4),
        _ => None,
    }
}

/// Build one package. `channels` is the package's amplifier count.
pub fn build(part: &FlatPart, channels: usize) -> Result<Box<dyn Part>, BuildError> {
    if package_channels(PartChannels::new(part), channels).is_none() {
        return Err(BuildError::Message(format!(
            "part {:?} does not have the MCP600x pin names",
            part.id
        )));
    }
    for (names, what) in [
        (&["VDD", "V+", "VCC"][..], "supply"),
        (&["VSS", "V-", "GND", "VEE"][..], "ground"),
    ] {
        if !names
            .iter()
            .any(|name| part.pins.iter().any(|pin| pin == name))
        {
            return Err(BuildError::Message(format!(
                "part {:?} has no {what} pin",
                part.id
            )));
        }
    }
    Ok(Box::new(Mcp600x))
}

/// A package with no behaviour of its own. The analog and audio solvers read
/// the pins, not this object.
pub struct Mcp600x;

impl Part for Mcp600x {
    fn drive(&self, _pin: PinId) -> Drive {
        Drive::HIGH_Z
    }

    fn set_pin(&mut self, _pin: PinId, _level: Level, _now: Tick) {}

    fn state(&self) -> PartState {
        PartState::None
    }

    /// A board with only an op-amp and passive parts still has an audio path:
    /// the sample clock has to run for the solver to drive the output.
    fn audio_active(&self) -> bool {
        true
    }
}

/// The channels a part exposes, or `None` when its pin names do not form a
/// complete set. The analog model and the audio network both read this.
pub(crate) fn channels(part: &FlatPart) -> Option<Vec<Channel>> {
    let count = match &part.engine {
        crate::flatten::Engine::Builtin(engine) => count(engine)?,
        crate::flatten::Engine::Wasm(_) => return None,
    };
    package_channels(PartChannels::new(part), count)
}

struct PartChannels<'a> {
    part: &'a FlatPart,
}

impl<'a> PartChannels<'a> {
    fn new(part: &'a FlatPart) -> Self {
        Self { part }
    }

    fn pin(&self, names: &[&str]) -> Option<u16> {
        names
            .iter()
            .find_map(|name| self.part.pins.iter().position(|pin| pin == name))
            .map(|index| index as u16)
    }

    /// The names one channel may use. A multi-channel package requires its
    /// letter suffix; a single amplifier also accepts the bare names.
    fn channel(&self, index: usize, total: usize) -> Option<Channel> {
        let suffix = (b'A' + index as u8) as char;
        let plus_names: Vec<String> = if total == 1 {
            vec!["VIN+".into(), "IN+".into(), "+".into()]
        } else {
            vec![
                format!("VIN{suffix}+"),
                format!("INA{suffix}+"),
                format!("IN{suffix}+"),
            ]
        };
        let minus_names: Vec<String> = if total == 1 {
            vec!["VIN-".into(), "IN-".into(), "-".into()]
        } else {
            vec![
                format!("VIN{suffix}-"),
                format!("INA{suffix}-"),
                format!("IN{suffix}-"),
            ]
        };
        let out_names: Vec<String> = if total == 1 {
            vec!["VOUT".into(), "OUT".into()]
        } else {
            vec![format!("VOUT{suffix}"), format!("OUT{suffix}")]
        };
        Some(Channel {
            plus: self.pin(&as_refs(&plus_names))?,
            minus: self.pin(&as_refs(&minus_names))?,
            out: self.pin(&as_refs(&out_names))?,
        })
    }
}

fn as_refs(names: &[String]) -> Vec<&str> {
    names.iter().map(String::as_str).collect()
}

fn package_channels(part: PartChannels<'_>, count: usize) -> Option<Vec<Channel>> {
    (0..count).map(|index| part.channel(index, count)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flatten::Engine;

    fn part(engine: &str, pins: &[&str]) -> FlatPart {
        FlatPart {
            id: "u1".into(),
            type_key: "u1".into(),
            engine: Engine::Builtin(engine.into()),
            pins: pins.iter().map(|pin| (*pin).to_string()).collect(),
            pin_kinds: vec![litz_diagram::PinKind::Passive; pins.len()],
            attrs: Default::default(),
            buses: Vec::new(),
            device: None,
        }
    }

    #[test]
    fn a_single_amplifier_uses_its_datasheet_names() {
        let pins = ["VOUT", "VIN+", "VIN-", "VDD", "VSS"];
        let channels = channels(&part("mcp6001", &pins)).expect("the pin set is complete");
        assert_eq!(
            channels,
            vec![Channel {
                plus: 1,
                minus: 2,
                out: 0
            }]
        );
    }

    #[test]
    fn a_dual_amplifier_names_each_channel() {
        let pins = [
            "VOUTA", "VINA-", "VINA+", "VSS", "VINB+", "VINB-", "VOUTB", "VDD",
        ];
        let channels = channels(&part("mcp6002", &pins)).expect("the pin set is complete");
        assert_eq!(
            channels,
            vec![
                Channel {
                    plus: 2,
                    minus: 1,
                    out: 0
                },
                Channel {
                    plus: 4,
                    minus: 5,
                    out: 6
                }
            ]
        );
    }

    #[test]
    fn a_missing_channel_is_not_a_partial_package() {
        let pins = ["VOUTA", "VINA-", "VINA+", "VSS", "VINB+", "VDD"];
        assert!(channels(&part("mcp6002", &pins)).is_none());
    }
}
