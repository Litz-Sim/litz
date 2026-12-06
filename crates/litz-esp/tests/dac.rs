//! The classic ESP32's own DAC reaches the board's analog netlist.
//!
//! Firmware programmes DAC channel 1 through the RTC_IO register IDF uses
//! (`dac_ll.h`: `RTC_IO_DAC1_REG` at offset 0x84). The adapter reads the
//! registers after each run and hands the pad voltage to the board, so the
//! analog solve sees a programmed source behind the driver instead of a
//! digital level.

#![cfg(feature = "esp32")]

use litz_board::{Board as LitzBoard, Chip, FlatBoard};
use litz_catalog::Registry;
use litz_diagram::Circuit;
use std::cell::RefCell;
use std::rc::Rc;

const DIAGRAM: &str = r#"{
  "version": 1,
  "parts": [
    {"id": "esp", "type": "board-esp32-devkit-c-v4", "attrs": {}},
    {"id": "r1", "type": "litz-resistor", "attrs": {"value": "1k"}}
  ],
  "connections": [
    ["esp:GPIO25", "r1:1", "", []],
    ["r1:2", "esp:GND.1", "", []]
  ]
}"#;

/// RTC_IO_DAC1_REG, RTC_IO offset 0x84 on GPIO25.
const DAC1: u32 = 0x3ff4_8484;

fn boot() -> (litz_esp::backend::Esp32, Rc<RefCell<LitzBoard>>) {
    let registry = Registry::builtin();
    let circuit = Circuit::from_json(DIAGRAM).unwrap();
    let mut board = LitzBoard::new(FlatBoard::build(&circuit, &registry).unwrap()).unwrap();
    board.set_analog(true);
    let board = Rc::new(RefCell::new(board));
    let chip = litz_esp::backend::Esp32::new([0x24, 0x0a, 0xc4, 0x12, 0x34, 0x56], 4 << 20)
        .with_shared_board(Rc::clone(&board), 0);
    (chip, board)
}

/// Write one DAC code the way `dac_ll` does: power the pad and the DAC, select
/// the DAC function in the pad's mux (bit 17), and put the 8-bit code in
/// bits 26:19.
fn program(chip: &mut litz_esp::backend::Esp32, code: u8) {
    let value = (u32::from(code) << 19) | (1 << 18) | (1 << 17) | (1 << 10);
    chip.load_script(&format!("0 poke {DAC1:#x} {value:#x}"))
        .unwrap();
    Chip::run(chip, 1);
}

fn node(board: &Rc<RefCell<LitzBoard>>) -> f64 {
    board
        .borrow()
        .node_voltage_gpio(25)
        .expect("GPIO25 is in the analog netlist")
}

#[test]
fn a_firmware_dac_code_sets_the_analog_node() {
    let (mut chip, board) = boot();
    assert_eq!(
        node(&board),
        0.0,
        "no DAC code means the resistor holds 0 V"
    );

    // Code 128 is 1.656 V; the 50 Ω driver into 1 kΩ loses a twentieth.
    program(&mut chip, 128);
    let volts = node(&board);
    let expected = 1.656 * 1_000.0 / 1_050.0;
    assert!(
        (volts - expected).abs() < 0.01,
        "code 128 gave {volts} V, expected {expected}"
    );

    // Full scale follows the code rather than saturating at a logic level.
    program(&mut chip, 255);
    let volts = node(&board);
    assert!(
        (volts - 3.3 * 1_000.0 / 1_050.0).abs() < 0.01,
        "code 255 gave {volts} V"
    );
}

#[test]
fn an_unpowered_dac_stops_sourcing_the_node() {
    let (mut chip, board) = boot();
    program(&mut chip, 200);
    assert!(node(&board) > 1.5);

    // Clear the pad's DAC mux: the output stage is off, so the pin is only the
    // load, and the resistor returns the node to ground.
    chip.load_script(&format!("0 poke {DAC1:#x} {}", 1 << 10))
        .unwrap();
    Chip::run(&mut chip, 1);
    assert_eq!(node(&board), 0.0);
}
