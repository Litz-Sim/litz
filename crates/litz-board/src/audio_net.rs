//! The passive and op-amp network under the audio graph.
//!
//! The audio graph on its own carries a voltage from a source to a sink. That
//! is enough to hear a DAC, but it cannot attenuate a signal through a
//! potentiometer or sum two inputs at an op-amp's virtual ground: both are
//! currents through resistors, and averaging voltages has no current in it.
//! This module builds the small linear circuit around those parts and solves it
//! once per 48 kHz sample. Sources are ideal voltages behind a one-ohm output
//! resistance, rails are ideal sources, and the nodes are the board's nets.
//! Resistors, potentiometers, capacitors, inductors and every op-amp channel
//! become elements. The solved node voltages then flow back through the audio
//! graph to the parts that listen on those nets.
//!
//! A board with no passive or op-amp part in its audio path never builds this
//! network and keeps the cheaper average-the-sources path. A network with a
//! capacitor or inductor steps a transient, so coupling capacitors and filter
//! caps behave like the parts they are; a purely resistive network solves a DC
//! operating point each sample.
//!
//! This is not a second general-purpose SPICE solve. The parts are ideal, the
//! netlist contains only the audio component kinds, and a solve that does not
//! settle falls back to the audio graph's old average rather than producing a
//! silent board.

use crate::analog::{
    AnalogConfig, opamp_model, parse_capacitance, parse_inductance, parse_percent, parse_resistance,
};
use crate::flatten::{Endpoint, Engine, FlatBoard, FlatPart, Rail};
use crate::{audio, mcp600x};
use litz_analog::{Element, ElementId, Netlist, Solution, Transient};
use litz_core::{Part, PartState, PinId};
use std::collections::{BTreeMap, BTreeSet};

/// Output resistance of an audio source. A DAC or signal generator drives a
/// net through this, so two sources tied together average and a resistor to
/// ground only droops the net by the ratio of this to the load.
const SOURCE_OHMS: f64 = 1.0;
/// The value a source's series resistor takes while it is not sourcing, so an
/// idle part leaves the net alone.
const OPEN_OHMS: f64 = 1e9;
/// A conductance from every node to ground. Without it a net that only a
/// capacitor reaches would make the matrix singular at DC; the leakage is far
/// below anything a board's audio measures.
const GMIN_OHMS: f64 = 1e9;
/// The smallest resistance given to a potentiometer's track. At either end one
/// half is a short, which an ideal resistor cannot be.
const MIN_OHMS: f64 = 1e-3;

/// One sample period, in seconds, for a transient network.
const DT: f64 = 1.0 / audio::RATE_HZ as f64;

/// A source that follows a part's pin.
#[derive(Clone, Copy)]
struct SourceSlot {
    part: usize,
    pin: u16,
    voltage: ElementId,
    series: ElementId,
    connected: bool,
}

/// A source that follows a chip's analog output pad.
#[derive(Clone, Copy)]
struct ChipSlot {
    key: (u16, u8),
    voltage: ElementId,
    series: ElementId,
    connected: bool,
}

/// One potentiometer's two track halves and the travel they last encoded.
#[derive(Clone, Copy)]
struct PotSlot {
    part: usize,
    total_ohms: f64,
    side1: Option<ElementId>,
    side3: Option<ElementId>,
    initial: f64,
    travel: f64,
}

/// What steps the network: a DC solve for a resistive circuit, or a transient
/// when a capacitor or inductor gives the circuit state.
enum Solver {
    Steady(Netlist),
    Transient(Transient),
}

impl Solver {
    fn set_voltage(&mut self, id: ElementId, volts: f64) -> Result<(), litz_analog::Error> {
        match self {
            Self::Steady(netlist) => netlist.set_voltage(id, volts),
            Self::Transient(run) => run.set_source_voltage(id, volts),
        }
    }

    fn set_resistance(&mut self, id: ElementId, ohms: f64) -> Result<(), litz_analog::Error> {
        match self {
            Self::Steady(netlist) => netlist.set_resistance(id, ohms),
            Self::Transient(run) => run.set_resistance(id, ohms),
        }
    }

    fn solve(&mut self) -> Result<Solution, litz_analog::Error> {
        match self {
            Self::Steady(netlist) => netlist.solve_dc(),
            Self::Transient(run) => run.step(DT),
        }
    }
}

/// The audio network a board carries, if it has one.
pub(crate) struct AudioNetwork {
    solver: Solver,
    /// Node number for each flat net; `None` for a net outside the audio path.
    node_of_net: Vec<Option<usize>>,
    sources: Vec<SourceSlot>,
    chips: Vec<ChipSlot>,
    pots: Vec<PotSlot>,
    config: AnalogConfig,
}

impl AudioNetwork {
    /// Build the network around the board's audio path. `None` when the path
    /// has no passive or op-amp element, which keeps the audio graph on its
    /// cheaper averaging path, or when the circuit cannot be built.
    pub(crate) fn build(
        flat: &FlatBoard,
        parts: &[Box<dyn Part>],
        config: &AnalogConfig,
    ) -> Option<Self> {
        let pin_net = |part: usize, pin: u16| -> Option<usize> {
            flat.endpoint_net
                .get(&Endpoint::Part {
                    part: part as u16,
                    pin,
                })
                .copied()
                .map(usize::from)
        };
        let part_pin = |part: &FlatPart, names: &[&str]| -> Option<u16> {
            names
                .iter()
                .find_map(|name| part.pins.iter().position(|pin| pin == name))
                .map(|pin| pin as u16)
        };

        // The audio path starts at every pin that sources audio and every
        // analog or passive pin of an audio actor. Digital pins are left out:
        // a sound chip's control bus is not an audio net.
        let mut include: BTreeSet<usize> = BTreeSet::new();
        for (index, part) in flat.parts.iter().enumerate() {
            let active = parts.get(index).is_some_and(|part| part.audio_active());
            for (pin, kind) in part.pin_kinds.iter().enumerate() {
                let pin = pin as u16;
                let sources = parts
                    .get(index)
                    .is_some_and(|part| part.audio_source(PinId(pin)).is_some());
                let analog = matches!(
                    kind,
                    litz_diagram::PinKind::AnalogIn
                        | litz_diagram::PinKind::AnalogOut
                        | litz_diagram::PinKind::AnalogIo
                        | litz_diagram::PinKind::Passive
                        | litz_diagram::PinKind::Power
                        | litz_diagram::PinKind::Ground
                );
                if (sources || (active && analog))
                    && let Some(net) = pin_net(index, pin)
                {
                    include.insert(net);
                }
            }
        }

        // A passive or op-amp part reaches the audio path as soon as one of its
        // pins does; then all of its other pins come with it. Repeating until
        // nothing changes follows a chain of feedback and bias resistors.
        let mut changed = true;
        while changed {
            changed = false;
            for (index, part) in flat.parts.iter().enumerate() {
                if !is_network_part(part) {
                    continue;
                }
                let touches = (0..part.pins.len())
                    .filter_map(|pin| pin_net(index, pin as u16))
                    .any(|net| include.contains(&net));
                if !touches {
                    continue;
                }
                for pin in 0..part.pins.len() {
                    if let Some(net) = pin_net(index, pin as u16)
                        && include.insert(net)
                    {
                        changed = true;
                    }
                }
            }
        }

        if include.is_empty() {
            return None;
        }

        // A net is ground when the diagram grounds it. Every other included
        // net gets a node of its own.
        let mut net_rail: Vec<Option<Rail>> = vec![None; flat.nets.len()];
        let mut ground = vec![false; flat.nets.len()];
        for (net, endpoints) in flat.nets.iter().enumerate() {
            if !include.contains(&net) {
                continue;
            }
            for endpoint in endpoints {
                match endpoint {
                    Endpoint::Rail(rail) | Endpoint::BoardRail { rail, .. } => {
                        if *rail == Rail::Gnd {
                            ground[net] = true;
                        } else if net_rail[net].is_none() {
                            net_rail[net] = Some(*rail);
                        }
                    }
                    _ => {}
                }
            }
        }

        let mut node_of_net = vec![None; flat.nets.len()];
        let mut next_node = 1usize;
        for &net in &include {
            if ground[net] {
                node_of_net[net] = Some(0);
            } else {
                node_of_net[net] = Some(next_node);
                next_node += 1;
            }
        }

        // Sources are ideal voltages behind a series resistance; the chip pads
        // are too, but they start disconnected until a backend reports an
        // analog level.
        let mut source_specs: Vec<(usize, u16, usize)> = Vec::new();
        for (index, part) in flat.parts.iter().enumerate() {
            if is_network_part(part) {
                continue;
            }
            for pin in 0..part.pins.len() {
                let pin = pin as u16;
                if parts
                    .get(index)
                    .and_then(|part| part.audio_source(PinId(pin)))
                    .is_none()
                {
                    continue;
                }
                let Some(net) = pin_net(index, pin) else {
                    continue;
                };
                if !include.contains(&net) {
                    continue;
                }
                source_specs.push((index, pin, net));
            }
        }
        let mut chip_specs: Vec<((u16, u8), usize)> = Vec::new();
        for &net in &include {
            for endpoint in &flat.nets[net] {
                if let Some(key) = endpoint.chip_pin()
                    && !chip_specs.iter().any(|(known, _)| *known == key)
                {
                    chip_specs.push((key, net));
                }
            }
        }

        let node_count = next_node + source_specs.len() + chip_specs.len();
        let mut netlist = Netlist::new(node_count);
        let mut add = |element: Element| -> Option<ElementId> { netlist.add(element).ok() };

        // A leakage path to ground for every node, so a net reached only
        // through a capacitor still solves.
        for &net in &include {
            let Some(node) = node_of_net[net] else {
                continue;
            };
            if node == 0 {
                continue;
            }
            add(Element::Resistor {
                a: node,
                b: 0,
                ohms: GMIN_OHMS,
            });
        }

        // Rails are stiff sources at the board's configured voltages.
        for &net in &include {
            let Some(node) = node_of_net[net] else {
                continue;
            };
            let Some(rail) = net_rail[net] else {
                continue;
            };
            if node != 0 {
                add(Element::VoltageSource {
                    p: node,
                    n: 0,
                    volts: audio::rail_volts(rail, config),
                });
            }
        }

        let mut next_internal = next_node;
        let mut alloc = || {
            let node = next_internal;
            next_internal += 1;
            node
        };
        let mut sources = Vec::with_capacity(source_specs.len());
        for (part, pin, net) in source_specs {
            let Some(net_node) = node_of_net[net] else {
                continue;
            };
            let internal = alloc();
            let volts = parts
                .get(part)
                .and_then(|part| part.audio_source(PinId(pin)))
                .map(f64::from)
                .filter(|volts| volts.is_finite())
                .unwrap_or(0.0);
            let Some(voltage) = add(Element::VoltageSource {
                p: internal,
                n: 0,
                volts,
            }) else {
                continue;
            };
            let Some(series) = add(Element::Resistor {
                a: internal,
                b: net_node,
                ohms: SOURCE_OHMS,
            }) else {
                continue;
            };
            sources.push(SourceSlot {
                part,
                pin,
                voltage,
                series,
                connected: true,
            });
        }
        let mut chips = Vec::with_capacity(chip_specs.len());
        for (key, net) in chip_specs {
            let Some(net_node) = node_of_net[net] else {
                continue;
            };
            let internal = alloc();
            let Some(voltage) = add(Element::VoltageSource {
                p: internal,
                n: 0,
                volts: 0.0,
            }) else {
                continue;
            };
            let Some(series) = add(Element::Resistor {
                a: internal,
                b: net_node,
                ohms: OPEN_OHMS,
            }) else {
                continue;
            };
            chips.push(ChipSlot {
                key,
                voltage,
                series,
                connected: false,
            });
        }

        let mut pots = Vec::new();
        let mut passive_elements = 0usize;
        let mut reactive = false;

        for (index, part) in flat.parts.iter().enumerate() {
            let Engine::Builtin(engine) = &part.engine else {
                continue;
            };
            match engine.as_str() {
                "resistor" => {
                    let pins = part_pin(part, &["1"])
                        .zip(part_pin(part, &["2"]))
                        .or_else(|| (part.pins.len() >= 2).then_some((0, 1)));
                    let Some((a, b)) = pins else { continue };
                    let (Some(a), Some(b)) = (pin_net(index, a), pin_net(index, b)) else {
                        continue;
                    };
                    let (Some(a), Some(b)) = (node_of_net[a], node_of_net[b]) else {
                        continue;
                    };
                    if a == b {
                        continue;
                    }
                    let ohms = part
                        .attrs
                        .get("value")
                        .and_then(|text| parse_resistance(text))
                        .unwrap_or(220.0);
                    if add(Element::Resistor {
                        a,
                        b,
                        ohms: ohms.max(MIN_OHMS),
                    })
                    .is_some()
                    {
                        passive_elements += 1;
                    }
                }
                "potentiometer" | "slide-potentiometer" => {
                    let (Some(end1_pin), Some(wiper_pin), Some(end3_pin)) = (
                        part_pin(part, &["1"]),
                        part_pin(part, &["2", "W", "wiper"]),
                        part_pin(part, &["3"]),
                    ) else {
                        continue;
                    };
                    let end1 = pin_net(index, end1_pin);
                    let wiper = pin_net(index, wiper_pin);
                    let end3 = pin_net(index, end3_pin);
                    let Some(wiper) = wiper.and_then(|net| node_of_net[net]) else {
                        continue;
                    };
                    let total_ohms = part
                        .attrs
                        .get("resistance")
                        .or_else(|| part.attrs.get("max"))
                        .and_then(|text| parse_resistance(text))
                        .unwrap_or(config.pot_ohms)
                        .max(MIN_OHMS);
                    let initial = part
                        .attrs
                        .get("value")
                        .map_or(0.5, |text| parse_percent(text));
                    let travel = parts
                        .get(index)
                        .and_then(|part| match part.state() {
                            PartState::Knob { permille } => Some(f64::from(permille) / 1000.0),
                            _ => None,
                        })
                        .unwrap_or(initial)
                        .clamp(0.0, 1.0);
                    let side1 = end1
                        .and_then(|net| node_of_net[net])
                        .filter(|node| *node != wiper)
                        .and_then(|end| {
                            add(Element::Resistor {
                                a: end,
                                b: wiper,
                                ohms: (total_ohms * travel).max(MIN_OHMS),
                            })
                        });
                    let side3 = end3
                        .and_then(|net| node_of_net[net])
                        .filter(|node| *node != wiper)
                        .and_then(|end| {
                            add(Element::Resistor {
                                a: wiper,
                                b: end,
                                ohms: (total_ohms * (1.0 - travel)).max(MIN_OHMS),
                            })
                        });
                    if side1.is_some() || side3.is_some() {
                        passive_elements += 1;
                        pots.push(PotSlot {
                            part: index,
                            total_ohms,
                            side1,
                            side3,
                            initial,
                            travel,
                        });
                    }
                }
                "capacitor" => {
                    let (Some(a_pin), Some(b_pin)) = (
                        part_pin(part, &["1", "A", "+"]),
                        part_pin(part, &["2", "B", "-"]),
                    ) else {
                        continue;
                    };
                    let a = pin_net(index, a_pin);
                    let b = pin_net(index, b_pin);
                    let (Some(a), Some(b)) = (
                        a.and_then(|n| node_of_net[n]),
                        b.and_then(|n| node_of_net[n]),
                    ) else {
                        continue;
                    };
                    if a == b {
                        continue;
                    }
                    let farads = part
                        .attrs
                        .get("value")
                        .or_else(|| part.attrs.get("capacitance"))
                        .and_then(|text| parse_capacitance(text))
                        .unwrap_or(1e-6);
                    if add(Element::Capacitor { a, b, farads }).is_some() {
                        passive_elements += 1;
                        reactive = true;
                    }
                }
                "inductor" => {
                    let (Some(a_pin), Some(b_pin)) =
                        (part_pin(part, &["1", "A"]), part_pin(part, &["2", "B"]))
                    else {
                        continue;
                    };
                    let a = pin_net(index, a_pin);
                    let b = pin_net(index, b_pin);
                    let (Some(a), Some(b)) = (
                        a.and_then(|n| node_of_net[n]),
                        b.and_then(|n| node_of_net[n]),
                    ) else {
                        continue;
                    };
                    if a == b {
                        continue;
                    }
                    let henries = part
                        .attrs
                        .get("value")
                        .or_else(|| part.attrs.get("inductance"))
                        .and_then(|text| parse_inductance(text))
                        .unwrap_or(1e-3);
                    if add(Element::Inductor { a, b, henries }).is_some() {
                        passive_elements += 1;
                        reactive = true;
                    }
                }
                "opamp" | "op-amp" => {
                    let (Some(plus_pin), Some(minus_pin), Some(out_pin)) = (
                        part_pin(part, &["+", "plus", "IN+", "INP", "P"]),
                        part_pin(part, &["-", "minus", "IN-", "INN", "N"]),
                        part_pin(part, &["OUT", "out", "O"]),
                    ) else {
                        continue;
                    };
                    let plus = pin_net(index, plus_pin);
                    let minus = pin_net(index, minus_pin);
                    let out = pin_net(index, out_pin);
                    let (Some(plus), Some(minus), Some(out)) = (
                        plus.and_then(|n| node_of_net[n]),
                        minus.and_then(|n| node_of_net[n]),
                        out.and_then(|n| node_of_net[n]),
                    ) else {
                        continue;
                    };
                    let supply = rail_on(
                        part,
                        &["V+", "VDD", "VCC", "VS+"],
                        index,
                        &pin_net,
                        &net_rail,
                        config,
                    );
                    let ground = rail_on(
                        part,
                        &["V-", "VSS", "VEE", "GND"],
                        index,
                        &pin_net,
                        &net_rail,
                        config,
                    );
                    if add(Element::OpAmp {
                        plus,
                        minus,
                        out,
                        model: opamp_model(part, config, supply, ground),
                    })
                    .is_some()
                    {
                        passive_elements += 1;
                    }
                }
                engine if mcp600x::is_engine(engine) => {
                    let Some(channels) = mcp600x::channels(part) else {
                        continue;
                    };
                    let supply = rail_on(
                        part,
                        &["VDD", "V+", "VCC"],
                        index,
                        &pin_net,
                        &net_rail,
                        config,
                    );
                    let ground = rail_on(
                        part,
                        &["VSS", "V-", "VEE", "GND"],
                        index,
                        &pin_net,
                        &net_rail,
                        config,
                    );
                    let model = opamp_model(part, config, supply, ground);
                    for channel in channels {
                        let (Some(plus), Some(minus), Some(out)) = (
                            pin_net(index, channel.plus).and_then(|n| node_of_net[n]),
                            pin_net(index, channel.minus).and_then(|n| node_of_net[n]),
                            pin_net(index, channel.out).and_then(|n| node_of_net[n]),
                        ) else {
                            continue;
                        };
                        if add(Element::OpAmp {
                            plus,
                            minus,
                            out,
                            model,
                        })
                        .is_some()
                        {
                            passive_elements += 1;
                        }
                    }
                }
                _ => {}
            }
        }

        if passive_elements == 0 {
            return None;
        }

        let solver = if reactive {
            Solver::Transient(Transient::new(&netlist).ok()?)
        } else {
            Solver::Steady(netlist)
        };
        Some(Self {
            solver,
            node_of_net,
            sources,
            chips,
            pots,
            config: *config,
        })
    }

    /// The configuration the network was built with. A changed rail voltage
    /// or potentiometer default needs a rebuild, because those values are
    /// baked into the netlist.
    pub(crate) fn config(&self) -> AnalogConfig {
        self.config
    }

    /// Step the network one audio sample and write the solved voltage on every
    /// net. Returns false when the circuit could not be stepped, in which case
    /// the caller keeps the audio graph's averaging path.
    pub(crate) fn solve(
        &mut self,
        parts: &[Box<dyn Part>],
        chip_analog: &BTreeMap<(u16, u8), f64>,
        nets: &mut [f32],
    ) -> bool {
        self.update(parts, chip_analog);
        let Ok(solution) = self.solver.solve() else {
            return false;
        };
        nets.fill(0.0);
        for (net, node) in self.node_of_net.iter().enumerate() {
            let Some(node) = *node else {
                continue;
            };
            if let Some(volts) = solution.node_volts.get(node) {
                nets[net] = *volts as f32;
            }
        }
        true
    }

    /// Move every source, pot and chip pad to the current sample.
    fn update(&mut self, parts: &[Box<dyn Part>], chip_analog: &BTreeMap<(u16, u8), f64>) {
        for index in 0..self.sources.len() {
            let slot = self.sources[index];
            let value = parts
                .get(slot.part)
                .and_then(|part| part.audio_source(PinId(slot.pin)))
                .filter(|volts| volts.is_finite());
            match value {
                Some(volts) => {
                    let _ = self.solver.set_voltage(slot.voltage, f64::from(volts));
                    if !slot.connected {
                        let _ = self.solver.set_resistance(slot.series, SOURCE_OHMS);
                        self.sources[index].connected = true;
                    }
                }
                None => {
                    if slot.connected {
                        let _ = self.solver.set_resistance(slot.series, OPEN_OHMS);
                        self.sources[index].connected = false;
                    }
                }
            }
        }
        for index in 0..self.chips.len() {
            let slot = self.chips[index];
            match chip_analog.get(&slot.key).copied() {
                Some(volts) if volts.is_finite() => {
                    let _ = self.solver.set_voltage(slot.voltage, volts);
                    if !slot.connected {
                        let _ = self.solver.set_resistance(slot.series, SOURCE_OHMS);
                        self.chips[index].connected = true;
                    }
                }
                _ => {
                    if slot.connected {
                        let _ = self.solver.set_resistance(slot.series, OPEN_OHMS);
                        self.chips[index].connected = false;
                    }
                }
            }
        }
        for index in 0..self.pots.len() {
            let slot = self.pots[index];
            let travel = parts
                .get(slot.part)
                .and_then(|part| match part.state() {
                    PartState::Knob { permille } => Some(f64::from(permille) / 1000.0),
                    _ => None,
                })
                .unwrap_or(slot.initial)
                .clamp(0.0, 1.0);
            if (travel - slot.travel).abs() > 1e-9 {
                if let Some(side1) = slot.side1 {
                    let _ = self
                        .solver
                        .set_resistance(side1, (slot.total_ohms * travel).max(MIN_OHMS));
                }
                if let Some(side3) = slot.side3 {
                    let _ = self
                        .solver
                        .set_resistance(side3, (slot.total_ohms * (1.0 - travel)).max(MIN_OHMS));
                }
                self.pots[index].travel = travel;
            }
        }
    }
}

/// Whether a part contributes an element to the audio network.
fn is_network_part(part: &FlatPart) -> bool {
    match &part.engine {
        Engine::Builtin(engine) => {
            matches!(
                engine.as_str(),
                "resistor"
                    | "potentiometer"
                    | "slide-potentiometer"
                    | "capacitor"
                    | "inductor"
                    | "opamp"
                    | "op-amp"
            ) || mcp600x::is_engine(engine)
        }
        Engine::Wasm(_) => false,
    }
}

/// The voltage of the rail a supply pin sits on, when it is wired to one.
fn rail_on(
    part: &FlatPart,
    names: &[&str],
    index: usize,
    pin_net: &impl Fn(usize, u16) -> Option<usize>,
    net_rail: &[Option<Rail>],
    config: &AnalogConfig,
) -> Option<f64> {
    let pin = names
        .iter()
        .find_map(|name| part.pins.iter().position(|pin| pin == name))? as u16;
    let net = pin_net(index, pin)?;
    net_rail
        .get(net)
        .copied()
        .flatten()
        .map(|rail| audio::rail_volts(rail, config))
}
