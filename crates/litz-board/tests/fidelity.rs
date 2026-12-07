//! The fidelity deck against real board circuits.
//!
//! The small analog solver and the SPICE engine see the same netlist.
//! These tests check that a passive circuit agrees between the two, and
//! that binding a part to a vendor subcircuit replaces its built-in
//! element instead of adding a second driver.

use litz_board::flatten::Endpoint;
use litz_board::{Board, FlatBoard};
use litz_catalog::Registry;
use litz_diagram::Circuit;
use litz_spice::{AcSweep, ModelLibrary, VendorModel};

const BOARD: &str = r#"{"id":"esp","type":"board-esp32-c3-devkitm-1","attrs":{}}"#;

fn board(parts: &[&str], connections: &[&str]) -> Board {
    let json = [
        r#"{"version":1,"parts":["#,
        &parts.join(","),
        r#"],"connections":["#,
        &connections.join(","),
        r#"]}"#,
    ]
    .concat();
    let circuit = Circuit::from_json(&json).unwrap();
    let registry = Registry::builtin();
    Board::new(FlatBoard::build(&circuit, &registry).unwrap()).unwrap()
}

#[test]
fn a_divider_solves_to_the_same_midpoint_as_the_fast_solver() {
    let mut board = board(
        &[
            BOARD,
            r#"{"id":"r1","type":"litz-resistor","attrs":{"value":"10k"}}"#,
            r#"{"id":"r2","type":"litz-resistor","attrs":{"value":"10k"}}"#,
        ],
        &[
            r#"["esp:3V3","r1:1","",[]]"#,
            r#"["r1:2","esp:GPIO0","",[]]"#,
            r#"["esp:GPIO0","r2:1","",[]]"#,
            r#"["r2:2","esp:GND.1","",[]]"#,
        ],
    );
    board.set_analog(true);
    let fast = board.analog_solve().unwrap().node_voltage_gpio(0).unwrap();

    let (deck, solution) = board.fidelity_op().unwrap();
    let net = *board
        .flat()
        .endpoint_net
        .get(&litz_board::flatten::Endpoint::Chip(0))
        .unwrap();
    let spice = deck.node_voltage(&solution, net).unwrap();
    assert!((fast - 1.65).abs() < 1e-6, "fast = {fast}");
    assert!(
        (spice - fast).abs() < 1e-4,
        "spice = {spice}, fast = {fast}"
    );
}

#[test]
fn a_vendor_binding_replaces_the_builtin_opamp() {
    let mut board = board(
        &[
            BOARD,
            r#"{"id":"r1","type":"litz-resistor","attrs":{"value":"1k"}}"#,
            r#"{"id":"u1","type":"litz-opamp","attrs":{}}"#,
            r#"{"id":"r2","type":"litz-resistor","attrs":{"value":"1k"}}"#,
        ],
        &[
            r#"["esp:3V3","r1:1","",[]]"#,
            r#"["r1:2","u1:+","",[]]"#,
            r#"["u1:OUT","r2:1","",[]]"#,
            r#"["r2:2","esp:GND.1","",[]]"#,
            r#"["u1:V+","esp:3V3","",[]]"#,
            r#"["u1:V-","esp:GND.1","",[]]"#,
        ],
    );
    board.set_analog(true);

    let library = ModelLibrary::from_text(
        "gain.lib",
        ".subckt gain IN OUT\nE1 OUT 0 VALUE={V(IN)*2}\n.ends\n",
    )
    .unwrap();
    let model = VendorModel::new(
        "u1",
        library,
        "gain",
        &[
            ("IN".to_string(), "+".to_string()),
            ("OUT".to_string(), "OUT".to_string()),
        ],
    )
    .unwrap();
    board.set_vendor_model(model);

    let (deck, solution) = board.fidelity_op().unwrap();
    let index = board
        .flat()
        .parts
        .iter()
        .position(|part| part.id == "u1")
        .unwrap();
    assert!(deck.text.contains(&format!("X{index}")), "{}", deck.text);
    let out = deck
        .pin_voltage(board.flat(), &solution, "u1", "OUT")
        .unwrap();
    assert!((out - 6.6).abs() < 1e-4, "out = {out}");
}

#[test]
fn a_builtin_opamp_follower_agrees_between_the_two_engines() {
    let mut board = board(
        &[
            BOARD,
            r#"{"id":"r1","type":"litz-resistor","attrs":{"value":"1k"}}"#,
            r#"{"id":"u1","type":"litz-opamp","attrs":{}}"#,
            r#"{"id":"r2","type":"litz-resistor","attrs":{"value":"1k"}}"#,
        ],
        &[
            r#"["esp:3V3","r1:1","",[]]"#,
            r#"["r1:2","u1:+","",[]]"#,
            r#"["u1:OUT","u1:-","",[]]"#,
            r#"["u1:OUT","r2:1","",[]]"#,
            r#"["r2:2","esp:GND.1","",[]]"#,
            r#"["u1:V+","esp:3V3","",[]]"#,
            r#"["u1:V-","esp:GND.1","",[]]"#,
        ],
    );
    board.set_analog(true);
    let fast = board.node_voltage("u1", "OUT").unwrap();
    let spice = board.fidelity_node_voltage("u1", "OUT").unwrap();
    assert!((fast - 3.3).abs() < 1e-3, "fast = {fast}");
    assert!(
        (spice - fast).abs() < 1e-2,
        "spice = {spice}, fast = {fast}"
    );
}

#[test]
fn an_ac_sweep_sees_the_rc_corner() {
    let mut board = board(
        &[
            BOARD,
            r#"{"id":"pwr","type":"litz-power-supply","attrs":{"voltage":5.0}}"#,
            r#"{"id":"r1","type":"litz-resistor","attrs":{"value":"1k"}}"#,
            r#"{"id":"c1","type":"litz-capacitor","attrs":{"capacitance":"100n"}}"#,
        ],
        &[
            r#"["pwr:+","r1:1","",[]]"#,
            r#"["r1:2","c1:1","",[]]"#,
            r#"["c1:2","esp:GND.1","",[]]"#,
            r#"["pwr:-","esp:GND.1","",[]]"#,
        ],
    );
    board.set_analog(true);
    let deck = board.fidelity_deck().unwrap();
    let flat = board.flat();
    let source = net_of(flat, "pwr", "+");
    let output = net_of(flat, "c1", "1");

    let ac = deck
        .ac_at(source, AcSweep::Decade, 20, 10.0, 100_000.0)
        .unwrap();
    let magnitudes = deck.ac_magnitudes(&ac.solution, output).unwrap();
    // The corner is 1/(2πRC) ≈ 1.59 kHz: flat at 10 Hz, more than
    // 20 dB down at 100 kHz.
    assert!(magnitudes[0] > 0.99, "low = {}", magnitudes[0]);
    assert!(
        magnitudes.last().copied().unwrap_or(1.0) < 0.02,
        "high = {:?}",
        magnitudes.last()
    );
}

#[test]
fn a_board_ac_sweep_drives_one_pin_and_reads_another() {
    let mut board = board(
        &[
            BOARD,
            r#"{"id":"pwr","type":"litz-power-supply","attrs":{"voltage":5.0}}"#,
            r#"{"id":"r1","type":"litz-resistor","attrs":{"value":"1k"}}"#,
            r#"{"id":"c1","type":"litz-capacitor","attrs":{"capacitance":"100n"}}"#,
        ],
        &[
            r#"["pwr:+","r1:1","",[]]"#,
            r#"["r1:2","c1:1","",[]]"#,
            r#"["c1:2","esp:GND.1","",[]]"#,
            r#"["pwr:-","esp:GND.1","",[]]"#,
        ],
    );
    board.set_analog(true);
    let (hz, magnitude) = board
        .fidelity_ac(
            ("pwr", "+"),
            ("c1", "1"),
            AcSweep::Decade,
            20,
            10.0,
            100_000.0,
        )
        .unwrap();
    assert_eq!(hz.len(), magnitude.len());
    assert!(magnitude[0] > 0.99, "low = {}", magnitude[0]);
    assert!(magnitude.last().copied().unwrap_or(1.0) < 0.02);
}

fn net_of(flat: &FlatBoard, part: &str, pin: &str) -> u16 {
    let index = flat
        .parts
        .iter()
        .position(|candidate| candidate.id == part)
        .unwrap() as u16;
    let pin = flat.parts[index as usize]
        .pins
        .iter()
        .position(|name| name == pin)
        .unwrap() as u16;
    *flat
        .endpoint_net
        .get(&Endpoint::Part { part: index, pin })
        .unwrap()
}

#[test]
fn an_encrypted_vendor_library_is_refused() {
    let error = ModelLibrary::from_text("ti.lib", "*$CDNENCSTART\nbinary\n").unwrap_err();
    assert!(error.to_string().contains("encrypted"), "{error}");
}
