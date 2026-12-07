//! Decks with thousands of unknowns exercise the sparse LU backend, its
//! symbolic reuse across Newton iterations and its complex 2n embedding.
//!
//! The circuits are synthetic on purpose: a ladder has a known analytic answer
//! and a narrow bandwidth, so a factorisation that silently goes dense or
//! reorders the wrong way shows up as a slow test rather than a wrong one.

use litz_spice::{AcSweep, SpiceDeck};

/// A series chain of `n` equal resistors from a 1 V source to ground.
fn linear_ladder(n: usize) -> String {
    let mut deck = format!("* linear ladder {n}\nV1 n1 0 DC 1\n");
    for i in 1..n {
        deck.push_str(&format!("R{i} n{i} n{} 1k\n", i + 1));
    }
    deck.push_str(&format!("R{n} n{n} 0 1k\n.op\n.end\n"));
    deck
}

/// Every node has a diode to ground, fed through the same resistor chain.
fn diode_ladder(n: usize) -> String {
    let mut deck =
        format!("* diode ladder {n}\nV1 in 0 DC 5\nR0 in n1 1k\n.model DM D(IS=1e-14 N=1)\n");
    for i in 1..n {
        deck.push_str(&format!("R{i} n{i} n{} 1k\n", i + 1));
    }
    for i in 1..=n {
        deck.push_str(&format!("D{i} n{i} 0 DM\n"));
    }
    deck.push_str(".op\n.end\n");
    deck
}

/// The same chain with a capacitor to ground on every node.
fn rc_ladder(n: usize, source: &str, analysis: &str) -> String {
    let mut deck = format!("* rc ladder {n}\nV1 in 0 {source}\nR0 in n1 1k\n");
    for i in 1..n {
        deck.push_str(&format!("R{i} n{i} n{} 1k\n", i + 1));
    }
    deck.push_str(&format!("R{n} n{n} 0 1k\n"));
    for i in 1..=n {
        deck.push_str(&format!("C{i} n{i} 0 1p\n"));
    }
    deck.push_str(analysis);
    deck.push_str(".end\n");
    deck
}

#[test]
fn a_two_thousand_node_ladder_solves() {
    let n = 2_000;
    let deck = SpiceDeck::from_text("ladder.cir", &linear_ladder(n)).unwrap();
    let op = deck.op().unwrap();
    for node in [1, n / 2, n] {
        let expected = (n - node + 1) as f64 / n as f64;
        let actual = SpiceDeck::node_voltage(&op.solution, &format!("n{node}")).unwrap();
        assert!(
            (actual - expected).abs() < 1e-6,
            "n{node}: {actual} != {expected}"
        );
    }
}

#[test]
fn a_thousand_node_diode_ladder_converges() {
    let n = 1_000;
    let deck = SpiceDeck::from_text("diodes.cir", &diode_ladder(n)).unwrap();
    let op = deck.op().unwrap();

    let first = SpiceDeck::node_voltage(&op.solution, "n1").unwrap();
    assert!((0.5..0.8).contains(&first), "n1 = {first}");
    let last = SpiceDeck::node_voltage(&op.solution, &format!("n{n}")).unwrap();
    assert!((0.0..first).contains(&last), "n{n} = {last}");
    for node in 1..=n {
        let volts = SpiceDeck::node_voltage(&op.solution, &format!("n{node}")).unwrap();
        assert!(volts.is_finite(), "n{node} = {volts}");
    }
}

#[test]
fn a_five_hundred_node_transient_takes_steps() {
    let n = 500;
    let source = "PULSE(0 1 0 1n 1n 10u 20u)";
    let deck = SpiceDeck::from_text("rc.cir", &rc_ladder(n, source, ".tran 1u 20u\n")).unwrap();
    let tran = deck.tran(1e-6, 20e-6, 0.0, None, false).unwrap();
    let wave = SpiceDeck::node_waveform(&tran.solution, &format!("n{n}")).unwrap();
    assert!(wave.len() > 1);
    let first = wave[0];
    let last = *wave.last().unwrap();
    assert!(first.is_finite() && last.is_finite());
    assert!(last > first, "n{n} did not charge: {first} -> {last}");
    assert!(last <= 1.0, "n{n} = {last}");
}

#[test]
fn a_five_hundred_node_ac_sweep_stays_finite() {
    let n = 500;
    let source = "DC 1 AC 1";
    let deck =
        SpiceDeck::from_text("rc.cir", &rc_ladder(n, source, ".ac dec 2 10 100k\n")).unwrap();
    let ac = deck.ac(AcSweep::Decade, 2, 10.0, 100_000.0).unwrap();
    let magnitude = ac.solution.column_complex("v(n1)").unwrap();
    let first = magnitude.first().unwrap().norm();
    let last = magnitude.last().unwrap().norm();
    assert!(first.is_finite() && last.is_finite());
    assert!(first <= 1.01, "n1 at 10 Hz = {first}");
    assert!(last < first, "n1 did not roll off: {first} -> {last}");
}
