//! A small PSpice-dialect corpus.
//!
//! The files under `tests/corpus` are written for this test, not taken
//! from a vendor. They exercise the constructs a real library uses:
//! `AKO:` inheritance, `VSWITCH` thresholds and a behavioural op-amp
//! whose expression is a PSpice `VALUE`.

use litz_spice::{ModelLibrary, SpiceDeck};

const LIBRARY: &str = include_str!("corpus/pspice-opamp.lib");

#[test]
fn the_corpus_inventory_is_read_through_the_dialect() {
    let library = ModelLibrary::from_text("pspice-opamp.lib", LIBRARY).unwrap();
    let part = library.subcircuit("opa").unwrap();
    assert_eq!(part.pins, ["INP", "INN", "VCC", "VEE", "OUT"]);
    let fast = library.model("qn_fast").unwrap();
    assert_eq!(fast.kind, "npn");
    assert!(library.model("swv").is_some());
}

#[test]
fn a_bound_behavioural_opamp_closes_a_follower() {
    let deck = SpiceDeck::from_text_with_files(
        "follower.cir",
        "follower\n.include pspice-opamp.lib\nV1 inp 0 DC 1\nVCC vcc 0 DC 5\nVEE vee 0 DC -5\nX1 inp out vcc vee out opa\nR1 out 0 1k\n.op\n.end\n",
        &[("pspice-opamp.lib".to_string(), LIBRARY.to_string())],
    )
    .unwrap();
    let op = deck.op().unwrap();
    let out = SpiceDeck::node_voltage(&op.solution, "out").unwrap();
    assert!((out - 1.0).abs() < 1e-3, "out = {out}");
}

#[test]
fn the_switch_thresholds_took_the_spice3_form() {
    let library = ModelLibrary::from_text("pspice-opamp.lib", LIBRARY).unwrap();
    assert!(
        library
            .normalization
            .text
            .contains("SW(RON=10 ROFF=1G VT=0.75 VH=0.10000000000000009)"),
        "{}",
        library.normalization.text
    );
}
