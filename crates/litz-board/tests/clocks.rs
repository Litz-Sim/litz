//! Clock parts through a real board: the powered oscillator drives a pin, and
//! the passive crystal is an electrical resonator rather than a clock by
//! itself.

use litz_board::{Board, FlatBoard};
use litz_catalog::Registry;
use litz_core::PartState;
use litz_diagram::Circuit;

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
    let flat = FlatBoard::build(&circuit, &Registry::builtin()).expect("the diagram flattens");
    Board::new(flat).expect("the board builds")
}

#[test]
fn an_active_oscillator_clocks_an_led() {
    let mut board = board(
        &[
            BOARD,
            r#"{"id":"osc","type":"litz-oscillator","attrs":{"frequency":"1m","startup":"0"}}"#,
            r#"{"id":"led","type":"litz-led","attrs":{}}"#,
        ],
        &[
            r#"["esp:3V3","osc:VCC","",[]]"#,
            r#"["esp:3V3","osc:EN","",[]]"#,
            r#"["esp:GND.1","osc:GND","",[]]"#,
            r#"["osc:OUT","led:A","",[]]"#,
            r#"["led:C","esp:GND.1","",[]]"#,
        ],
    );
    board.advance_to(1);
    assert_eq!(
        board.state("led"),
        Some(PartState::Led { lit: true }),
        "the first edge drives the LED high"
    );
    board.advance_to(500);
    assert_eq!(
        board.state("led"),
        Some(PartState::Led { lit: false }),
        "the low half of the 1 MHz period"
    );
    board.advance_to(1_000);
    assert_eq!(
        board.state("led"),
        Some(PartState::Led { lit: true }),
        "the next high half"
    );
}

#[test]
fn an_oscillator_with_its_enable_pin_low_stays_quiet() {
    let mut board = board(
        &[
            BOARD,
            r#"{"id":"osc","type":"litz-oscillator","attrs":{"frequency":"1m","startup":"0"}}"#,
            r#"{"id":"led","type":"litz-led","attrs":{}}"#,
        ],
        &[
            r#"["esp:3V3","osc:VCC","",[]]"#,
            r#"["esp:GND.1","osc:EN","",[]]"#,
            r#"["esp:GND.1","osc:GND","",[]]"#,
            r#"["osc:OUT","led:A","",[]]"#,
            r#"["led:C","esp:GND.1","",[]]"#,
        ],
    );
    board.advance_to(1);
    assert_eq!(
        board.state("led"),
        Some(PartState::Led { lit: false }),
        "the part is active high and EN is grounded, so it never starts"
    );
}

#[test]
fn a_crystal_is_open_at_dc() {
    let mut board = board(
        &[
            BOARD,
            r#"{"id":"xtal","type":"litz-crystal","attrs":{"frequency":"16m"}}"#,
            r#"{"id":"pull","type":"litz-resistor","attrs":{"value":"10k"}}"#,
        ],
        &[
            r#"["esp:3V3","pull:1","",[]]"#,
            r#"["pull:2","xtal:1","",[]]"#,
            r#"["xtal:1","esp:GPIO0","",[]]"#,
            r#"["xtal:2","esp:GND.1","",[]]"#,
        ],
    );
    board.set_analog(true);
    let solution = board.analog_solve().expect("the crystal circuit solves");
    assert!(
        (solution.node_voltage_gpio(0).unwrap() - 3.3).abs() < 1e-6,
        "the pull-up reaches the crystal terminal"
    );
    assert_eq!(solution.node_voltage("xtal", "2"), Some(0.0));
    let current = solution.current("xtal").expect("the crystal current");
    assert!(
        current.abs() < 1e-12,
        "a crystal is an open circuit at DC, measured {current:e} A"
    );
}
