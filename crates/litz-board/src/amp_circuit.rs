//! A circuit-level class-AB amplifier for the audio graph.
//!
//! The behavioural stage in [`crate::amps`] scales a sample and clamps it. That
//! is enough to hear a firmware, but it cannot show an operating point, the
//! harmonics a real output stage adds, or how a supply ripple reaches the
//! speaker. This module solves a small amplifier as a
//! [`litz_analog::Netlist`] once per audio sample: an error amplifier with
//! finite gain, a 1.4 V bias spread between the driver bases (the drop a Vbe
//! multiplier holds), a complementary class-AB output pair with emitter
//! degeneration, and the feedback, compensation, input and output networks an
//! application circuit actually fits. The error amplifier's output rests at
//! the midpoint of its rails and a 0.7 V level shift takes it to the output
//! devices' bases, which is where a real single-supply op-amp sits.
//!
//! The output devices are solved from their exponential junction equations, so
//! the quiescent current, crossover distortion and the way supply ripple
//! reaches the voice coil all come out of the same Newton iterations a
//! discrete circuit would use. The step is the board's 48 kHz sample period;
//! backward Euler at that rate is what the solver already offers, and it is
//! enough to resolve the audio band while keeping the cost to one solve per
//! sample.
//!
//! A class-D output stage cannot be resolved this way: its edges are tens of
//! nanoseconds wide and a 48 kHz step would alias them into noise. Those parts
//! keep the averaged switching model in [`crate::amps`].

use litz_analog::{BjtModel, Element, ElementId, Netlist, Node, OpAmpModel, Transient};

/// The output transistor model. A small-signal audio device carries a
/// milliamp at `Vbe` near 0.65 V; the Early voltage sets how much the supply
/// moves the collector current.
fn output_bjt() -> BjtModel {
    BjtModel {
        beta: 120.0,
        vbe_on: 0.65,
        early_voltage: 60.0,
    }
}

/// The resistors and capacitors around the amplifier, as an application
/// circuit would fit them.
#[derive(Clone, Copy)]
pub(crate) struct AbValues {
    /// Closed-loop voltage gain. The feedback divider is `gain - 1` to 1.
    pub gain: f32,
    /// Positive supply, in volts.
    pub supply: f32,
    /// Whether the output is AC-coupled. A single-supply stage needs this;
    /// a split-supply stage sits at zero and is direct-coupled.
    pub coupled: bool,
    /// Whether the stage runs from symmetric rails around ground. The
    /// `supply` field is then the positive rail, and the negative one mirrors
    /// it.
    pub split: bool,
    /// The load the output stage works into, in ohms.
    pub load_ohms: f32,
}

/// One class-AB channel, solved sample by sample.
pub(crate) struct AbCircuit {
    run: Transient,
    input: ElementId,
    supply: ElementId,
    out_ac: Node,
    out: Node,
    vcc: Node,
    /// The negative rail source, when the stage runs on symmetric rails.
    vee: Option<ElementId>,
    /// Whether the output swings around ground rather than mid-supply.
    split: bool,
    /// True after a failed Newton solve; the caller then falls back to the
    /// behavioural stage for the rest of the run.
    failed: bool,
    clipped: bool,
}

/// The node map, written out so the circuit reads like a schematic.
struct Nodes {
    vcc: usize,
    vref: usize,
    inp: usize,
    inn: usize,
    op_out: usize,
    drive: usize,
    bias_low: usize,
    e_upper: usize,
    e_lower: usize,
    out: usize,
    out_ac: usize,
    vcc_ext: usize,
    src: usize,
    vee: usize,
    vee_ext: usize,
    fb: usize,
    op_bias: usize,
}

impl AbCircuit {
    /// Build and solve the operating point. `None` when the Newton solve does
    /// not converge, which a caller treats as "no circuit model".
    pub(crate) fn new(values: &AbValues) -> Option<Self> {
        let supply = values.supply.max(1.0) as f64;
        let load = values.load_ohms.max(1.0) as f64;
        let gain = values.gain.max(1.0) as f64;
        // The error amplifier is a real one with gain, not an ideal servomechanism:
        // the closed-loop error, output impedance and loop roll-off all come from
        // it. A strapped gain of 200 needs more open-loop gain than the low-gain
        // parts, but 2000 is as far as Newton settles without jumping between the
        // output stage's two halves.
        let op_gain = if gain > 30.0 { 2_000.0 } else { 200.0 };
        let r_g = 1_000.0;
        // The feedback divider is chosen so the closed loop, not the
        // divider alone, lands on `gain`: beta = 1/gain - 1/A.
        let beta = 1.0 / gain - 1.0 / op_gain;
        let r_f = if beta > 0.0 {
            (1.0 / beta - 1.0) * r_g
        } else {
            (gain - 1.0) * r_g
        };
        let n = Nodes {
            vcc: 1,
            vref: 2,
            inp: 3,
            inn: 4,
            op_out: 5,
            drive: 6,
            bias_low: 7,
            e_upper: 8,
            e_lower: 9,
            out: 10,
            out_ac: 11,
            vcc_ext: 12,
            src: 13,
            vee: if values.split { 14 } else { 0 },
            vee_ext: if values.split { 15 } else { 0 },
            fb: if values.split { 16 } else { 0 },
            op_bias: if values.split { 17 } else { 14 },
        };
        let mut net = Netlist::new(if values.split { 18 } else { 15 });

        let supply_source = net
            .add(Element::VoltageSource {
                p: n.vcc_ext,
                n: 0,
                volts: supply,
            })
            .ok()?;
        // A supply pin has some lead resistance and a bulk capacitor; a half
        // ohm and 100 µF are a reasonable module's lead and bypass.
        add(
            &mut net,
            Element::Resistor {
                a: n.vcc_ext,
                b: n.vcc,
                ohms: 0.5,
            },
        )?;
        add(
            &mut net,
            Element::Capacitor {
                a: n.vcc,
                b: 0,
                farads: 100e-6,
            },
        )?;
        let mut negative_source = None;
        if values.split {
            // The negative rail is the positive one mirrored. Its return is
            // ground, so the source is written with the polarity reversed.
            negative_source = Some(
                net.add(Element::VoltageSource {
                    p: 0,
                    n: n.vee_ext,
                    volts: supply,
                })
                .ok()?,
            );
            add(
                &mut net,
                Element::Resistor {
                    a: n.vee_ext,
                    b: n.vee,
                    ohms: 0.5,
                },
            )?;
            add(
                &mut net,
                Element::Capacitor {
                    a: n.vee,
                    b: 0,
                    farads: 100e-6,
                },
            )?;
            // The reference is ground in a split supply; a milliohm keeps the
            // node defined without changing where the feedback returns.
            add(
                &mut net,
                Element::Resistor {
                    a: n.vref,
                    b: 0,
                    ohms: 1e-3,
                },
            )?;
        } else {
            // Mid-supply reference: the input divider and feedback return here.
            add(
                &mut net,
                Element::Resistor {
                    a: n.vcc,
                    b: n.vref,
                    ohms: 1_000.0,
                },
            )?;
            add(
                &mut net,
                Element::Resistor {
                    a: n.vref,
                    b: 0,
                    ohms: 1_000.0,
                },
            )?;
            add(
                &mut net,
                Element::Capacitor {
                    a: n.vref,
                    b: 0,
                    farads: 100e-6,
                },
            )?;
        }

        // Input coupling and bias.
        let input = net
            .add(Element::VoltageSource {
                p: n.src,
                n: 0,
                volts: 0.0,
            })
            .ok()?;
        add(
            &mut net,
            Element::Capacitor {
                a: n.src,
                b: n.inp,
                farads: 10e-6,
            },
        )?;
        add(
            &mut net,
            Element::Resistor {
                a: n.inp,
                b: n.vref,
                ohms: 100_000.0,
            },
        )?;

        // The error amplifier. Finite gain leaves the closed-loop error and
        // the output impedance that the behavioural stage does not have; its
        // rails are the supply's, less the output stage's saturation.
        let (rail_low, rail_high) = if values.split {
            (-(supply - 0.15), supply - 0.15)
        } else {
            (0.15, (supply - 0.15).max(0.15))
        };
        add(
            &mut net,
            Element::OpAmp {
                plus: n.inp,
                minus: n.inn,
                out: n.op_out,
                model: OpAmpModel {
                    gain: op_gain,
                    rail_low,
                    rail_high,
                },
            },
        )?;
        // The error amplifier's own output rests at its supply midpoint, and
        // the output devices sit one base-emitter drop above it. Shifting the
        // two makes the feedback loop consistent at that operating point: an
        // input at the reference leaves the amplifier's output there too. It
        // also starts Newton in the output stage's conducting region.
        add(
            &mut net,
            Element::VoltageSource {
                p: n.op_bias,
                n: n.op_out,
                volts: 0.7,
            },
        )?;
        // The error amplifier drives the output stage through a small
        // resistor and a compensation capacitor. This is the pole that makes
        // loop gain, and supply rejection, fall with frequency.
        add(
            &mut net,
            Element::Resistor {
                a: n.op_bias,
                b: n.drive,
                ohms: 100.0,
            },
        )?;
        add(
            &mut net,
            Element::Capacitor {
                a: n.drive,
                b: 0,
                farads: 1e-6,
            },
        )?;

        // The output-stage bias is the 1.4 V a Vbe multiplier holds between
        // the driver bases. A fixed spread keeps both output devices just on
        // at any supply; the output junctions themselves still set the
        // standing current, so the class-AB operating point is solved.
        let npn = output_bjt();
        add(
            &mut net,
            Element::VoltageSource {
                p: n.drive,
                n: n.bias_low,
                volts: 1.4,
            },
        )?;

        // Complementary output pair with emitter degeneration.
        add(
            &mut net,
            Element::Bjt {
                collector: n.vcc,
                base: n.drive,
                emitter: n.e_upper,
                model: npn,
            },
        )?;
        add(
            &mut net,
            Element::Pnp {
                collector: n.vee,
                base: n.bias_low,
                emitter: n.e_lower,
                model: npn,
            },
        )?;
        add(
            &mut net,
            Element::Resistor {
                a: n.e_upper,
                b: n.out,
                ohms: 1.0,
            },
        )?;
        add(
            &mut net,
            Element::Resistor {
                a: n.e_lower,
                b: n.out,
                ohms: 1.0,
            },
        )?;

        // Feedback around the whole amplifier. A split-supply power amplifier
        // blocks the feedback divider at DC with a capacitor, so its output
        // offset does not reach a direct-coupled speaker. The single-supply
        // circuits leave the divider intact: the level-shifted error amplifier
        // already rests at the reference, so the closed loop is consistent
        // there without giving up the DC gain that settles Newton.
        add(
            &mut net,
            Element::Resistor {
                a: n.out,
                b: n.inn,
                ohms: r_f,
            },
        )?;
        if values.split {
            add(
                &mut net,
                Element::Resistor {
                    a: n.inn,
                    b: n.fb,
                    ohms: r_g,
                },
            )?;
            add(
                &mut net,
                Element::Capacitor {
                    a: n.fb,
                    b: n.vref,
                    farads: 100e-6,
                },
            )?;
            // The capacitor leaves `fb` without a DC path; a large resistor
            // keeps the node defined and returns it to the reference.
            add(
                &mut net,
                Element::Resistor {
                    a: n.fb,
                    b: n.vref,
                    ohms: 10e6,
                },
            )?;
        } else {
            add(
                &mut net,
                Element::Resistor {
                    a: n.inn,
                    b: n.vref,
                    ohms: r_g,
                },
            )?;
        }

        // Output coupling and load.
        if values.coupled {
            add(
                &mut net,
                Element::Capacitor {
                    a: n.out,
                    b: n.out_ac,
                    farads: 220e-6,
                },
            )?;
        } else {
            // A split supply has no output capacitor; a milliohm ties the
            // two nodes so the same reader works for both.
            add(
                &mut net,
                Element::Resistor {
                    a: n.out,
                    b: n.out_ac,
                    ohms: 0.1,
                },
            )?;
        }
        // A direct-coupled bridge half sees the other half through the
        // speaker, so its load returns to the mid-supply reference rather
        // than ground; that is the virtual ground the differential load
        // presents, and it keeps a standing current out of the voice coil.
        let load_return = if values.coupled { 0 } else { n.vref };
        add(
            &mut net,
            Element::Resistor {
                a: n.out_ac,
                b: load_return,
                ohms: load,
            },
        )?;

        let run = Transient::new(&net).ok()?;
        Some(Self {
            run,
            input,
            supply: supply_source,
            out_ac: n.out_ac,
            out: n.out,
            vcc: n.vcc,
            vee: negative_source,
            split: values.split,
            failed: false,
            clipped: false,
        })
    }

    /// The voltage presented at the input pin pair.
    pub(crate) fn set_input(&mut self, volts: f32) {
        if self.failed {
            return;
        }
        if self
            .run
            .set_source_voltage(self.input, volts as f64)
            .is_err()
        {
            self.failed = true;
        }
    }

    /// The positive supply the part's V+ pin holds.
    pub(crate) fn set_supply(&mut self, volts: f32) {
        if self.failed {
            return;
        }
        if volts.is_finite() && volts > 0.5 {
            let mut failed = self
                .run
                .set_source_voltage(self.supply, volts as f64)
                .is_err();
            if let Some(vee) = self.vee {
                failed |= self.run.set_source_voltage(vee, volts as f64).is_err();
            }
            self.failed = failed;
        }
    }

    /// Advance one audio sample and return the output voltage.
    pub(crate) fn step(&mut self, dt: f64) -> Option<f32> {
        if self.failed {
            return None;
        }
        match self.run.step(dt) {
            Ok(solution) => {
                let out = solution.node_volts.get(self.out).copied().unwrap_or(0.0);
                let supply = solution.node_volts.get(self.vcc).copied().unwrap_or(0.0);
                // The output cannot usefully sit within the output devices'
                // saturation voltage of either rail.
                let low = if self.split { -supply + 0.18 } else { 0.18 };
                let high = if self.split {
                    supply - 0.18
                } else {
                    (supply - 0.18).max(0.18)
                };
                self.clipped = out < low || out > high;
                Some(solution.node_volts.get(self.out_ac).copied().unwrap_or(0.0) as f32)
            }
            Err(_) => {
                self.failed = true;
                None
            }
        }
    }

    /// The quiescent supply current, in amperes.
    #[allow(dead_code)] // Read by the amplifier tests and a future report.
    pub(crate) fn supply_current(&self) -> f64 {
        self.run
            .probe_current(self.supply)
            .map(|amps| -amps)
            .unwrap_or(0.0)
    }

    /// Whether the last step drove the output into saturation.
    pub(crate) fn clipped(&self) -> bool {
        self.clipped
    }

    /// The last solved voltage on an internal node, for tests.
    #[cfg(test)]
    fn node(&self, node: Node) -> f64 {
        self.run
            .solution()
            .and_then(|solution| solution.node_volts.get(node).copied())
            .unwrap_or(0.0)
    }
}

fn add(net: &mut Netlist, element: Element) -> Option<ElementId> {
    net.add(element).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn circuit(gain: f32) -> AbCircuit {
        AbCircuit::new(&AbValues {
            gain,
            supply: 5.0,
            coupled: true,
            split: false,
            load_ohms: 8.0,
        })
        .expect("the class-AB operating point solves")
    }

    /// The LM1875-class stage runs from symmetric rails and has no output
    /// capacitor: its quiescent output is zero and it swings both ways from
    /// there.
    #[test]
    fn a_split_supply_stage_rests_at_zero_and_swings_both_ways() {
        let mut circuit = AbCircuit::new(&AbValues {
            gain: 20.0,
            supply: 25.0,
            coupled: false,
            split: true,
            load_ohms: 8.0,
        })
        .expect("the split-supply operating point solves");
        assert!(
            circuit.node(10).abs() < 0.1,
            "output rests at {:.3} V",
            circuit.node(10)
        );
        let dt = 1.0 / 48_000.0;
        let mut high = 0.0f64;
        let mut low = 0.0f64;
        for index in 0..48_000 {
            let input = 0.05 * (core::f64::consts::TAU * 1_000.0 * index as f64 * dt).sin();
            circuit.set_input(input as f32);
            if let Some(out) = circuit.step(dt)
                && index > 24_000
            {
                high = high.max(out as f64);
                low = low.min(out as f64);
            }
        }
        assert!(high > 0.5, "positive peak {high:.3} V");
        assert!(low < -0.5, "negative peak {low:.3} V");
        assert!(
            (high + low).abs() < 0.2,
            "the swing should be symmetric: {low:.3} to {high:.3}"
        );
    }

    /// Each class-AB part's application values have to reach a real
    /// operating point; a failure would silently fall back to the linear
    /// stage, and the audio would stop showing the part's behaviour.
    #[test]
    fn every_class_ab_part_has_an_operating_point() {
        for (name, values) in [
            (
                "LM386",
                AbValues {
                    gain: 20.0,
                    supply: 5.0,
                    coupled: true,
                    split: false,
                    load_ohms: 8.0,
                },
            ),
            (
                "LM386 at 200",
                AbValues {
                    gain: 200.0,
                    supply: 5.0,
                    coupled: true,
                    split: false,
                    load_ohms: 8.0,
                },
            ),
            (
                "TDA2822M",
                AbValues {
                    gain: 90.0,
                    supply: 9.0,
                    coupled: true,
                    split: false,
                    load_ohms: 8.0,
                },
            ),
            (
                "LM4871 half",
                AbValues {
                    gain: 5.0,
                    supply: 5.0,
                    coupled: false,
                    split: false,
                    load_ohms: 16.0,
                },
            ),
            (
                "LM1875",
                AbValues {
                    gain: 20.0,
                    supply: 25.0,
                    coupled: false,
                    split: true,
                    load_ohms: 8.0,
                },
            ),
        ] {
            assert!(
                AbCircuit::new(&values).is_some(),
                "{name} has no class-AB operating point"
            );
        }
    }

    #[test]
    fn a_bridge_half_solves() {
        let circuit = AbCircuit::new(&AbValues {
            gain: 5.0,
            supply: 3.3,
            coupled: false,
            split: false,
            load_ohms: 16.0,
        });
        assert!(circuit.is_some(), "the bridge half has an operating point");
        let mut circuit = circuit.unwrap();
        for index in 0..1_000 {
            let input = 0.01 * (core::f64::consts::TAU * 440.0 * index as f64 / 48_000.0).sin();
            circuit.set_input(input as f32);
            assert!(circuit.step(1.0 / 48_000.0).is_some(), "step {index}");
        }
    }

    #[test]
    fn the_operating_point_has_the_expected_bias() {
        let circuit = circuit(20.0);
        // The output sits at the mid-supply reference and the output devices
        // carry a quiescent current through their emitter resistors.
        assert!(
            (2.2..2.8).contains(&circuit.node(10)),
            "output rests at {:.3} V",
            circuit.node(10)
        );
        let amps = circuit.supply_current();
        assert!(
            (0.001..0.12).contains(&amps),
            "quiescent supply current {amps:.4} A"
        );
    }

    #[test]
    fn a_one_kilohertz_tone_emerges_with_the_feedback_gain() {
        let mut circuit = circuit(20.0);
        let dt = 1.0 / 48_000.0;
        let mut output = Vec::new();
        // Let the coupling capacitors settle.
        for index in 0..4_800 {
            let input = 0.02 * (core::f64::consts::TAU * 1_000.0 * index as f64 * dt).sin();
            circuit.set_input(input as f32);
            if let Some(out) = circuit.step(dt)
                && index > 2_400
            {
                output.push(out as f64);
            }
        }
        let peak = output
            .iter()
            .fold(0.0f64, |peak, sample| peak.max(sample.abs()));
        assert!(
            (0.34..0.46).contains(&peak),
            "20 mV times 20 gives about 0.4 V, measured {peak:.3}"
        );
    }

    /// The second and third harmonics of a 1 kHz tone are what the exponential
    /// junctions and the push-pull crossover actually produce; a linear stage
    /// would leave them at the numerical floor.
    /// The LM386's strapped gain of 200 still lands near its feedback value;
    /// the error amplifier's open-loop gain has to rise with it for that.
    #[test]
    fn a_high_gain_stage_keeps_its_feedback_gain() {
        let mut circuit = AbCircuit::new(&AbValues {
            gain: 200.0,
            supply: 5.0,
            coupled: true,
            split: false,
            load_ohms: 8.0,
        })
        .expect("the high-gain operating point solves");
        let dt = 1.0 / 48_000.0;
        let mut output = Vec::new();
        for index in 0..24_000 {
            let input = 0.005 * (core::f64::consts::TAU * 1_000.0 * index as f64 * dt).sin();
            circuit.set_input(input as f32);
            if let Some(out) = circuit.step(dt)
                && index > 12_000
            {
                output.push(out as f64);
            }
        }
        let peak = output
            .iter()
            .fold(0.0f64, |peak, sample| peak.max(sample.abs()));
        assert!(
            (0.8..1.2).contains(&peak),
            "5 mV times 200 is about 1 V, measured {peak:.3}"
        );
    }

    #[test]
    fn the_output_carries_harmonic_distortion() {
        let mut circuit = circuit(20.0);
        let dt = 1.0 / 48_000.0;
        let mut output = Vec::new();
        for index in 0..48_000 {
            let input = 0.02 * (core::f64::consts::TAU * 1_000.0 * index as f64 * dt).sin();
            circuit.set_input(input as f32);
            if let Some(out) = circuit.step(dt) {
                output.push(out as f64);
            }
        }
        // Skip the start-up transient and analyse one whole period count.
        let samples = &output[24_000..];
        let harmonic = |multiple: f64| {
            let mut re = 0.0;
            let mut im = 0.0;
            for (index, sample) in samples.iter().enumerate() {
                let phase = core::f64::consts::TAU * 1_000.0 * multiple * index as f64 * dt;
                re += sample * phase.cos();
                im -= sample * phase.sin();
            }
            2.0 * (re * re + im * im).sqrt() / samples.len() as f64
        };
        let fundamental = harmonic(1.0);
        let second = harmonic(2.0);
        let third = harmonic(3.0);
        let thd = (second * second + third * third).sqrt() / fundamental;
        assert!(
            fundamental > 0.1,
            "fundamental {fundamental:.4} V is too small to analyse"
        );
        assert!(
            thd > 1e-5,
            "THD {:.2e} is at the numerical floor; the stage is linear",
            thd
        );
    }

    /// Supply ripple reaches the output through the reference divider. The
    /// 100 µF bypass across the lower leg shunts more of it as the frequency
    /// rises, so rejection improves above the divider's corner; a behavioural
    /// stage has no such curve at all.
    #[test]
    fn supply_ripple_rejection_improves_with_frequency() {
        let dt = 1.0 / 48_000.0;
        let rejection = |hz: f64| {
            let mut circuit = circuit(20.0);
            let mut output = Vec::new();
            for index in 0..24_000 {
                let ripple = 0.05 * (core::f64::consts::TAU * hz * index as f64 * dt).sin();
                circuit.set_supply((5.0 + ripple) as f32);
                circuit.set_input(0.0);
                if let Some(out) = circuit.step(dt) {
                    output.push(out as f64);
                }
            }
            let samples = &output[12_000..];
            let mut re = 0.0;
            let mut im = 0.0;
            for (index, sample) in samples.iter().enumerate() {
                let phase = core::f64::consts::TAU * hz * index as f64 * dt;
                re += sample * phase.cos();
                im -= sample * phase.sin();
            }
            let amplitude = 2.0 * (re * re + im * im).sqrt() / samples.len() as f64;
            amplitude / 0.05
        };
        let low = rejection(100.0);
        let mid = rejection(1_000.0);
        let high = rejection(20_000.0);
        assert!(
            low > mid && mid > high,
            "rejection should improve with frequency: {low:.4}, {mid:.4}, {high:.4}"
        );
        assert!(
            high < 0.001,
            "20 kHz ripple should be shunted, leaked {high:.5}"
        );
    }
}
