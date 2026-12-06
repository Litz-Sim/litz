//! A board manifest's `model` puts the chip crate's own model of the
//! development board beside the diagram's wires.
//!
//! The panel and touch controller live in the vendor crate, not in the
//! manifest, so the only way to reach them is the name the manifest records.
//! These tests build a board with no diagram wires at all: anything the chip
//! answers comes from the vendor model.

#![cfg(any(feature = "esp32p4", feature = "esp32s31"))]

use litz_board::{Board as LitzBoard, Chip, FlatBoard};
use litz_catalog::Registry;
use litz_diagram::Circuit;
use std::cell::RefCell;
use std::rc::Rc;

const MAC: [u8; 6] = [0x24, 0x0a, 0xc4, 0x00, 0x01, 0x10];
const FLASH: usize = 4 << 20;

fn board(part: &str) -> Rc<RefCell<LitzBoard>> {
    let registry = Registry::builtin();
    let circuit = Circuit::from_json(&format!(
        r#"{{"version": 1, "parts": [{{"id": "esp", "type": "{part}", "attrs": {{}}}}], "connections": []}}"#
    ))
    .unwrap();
    let flat = FlatBoard::build(&circuit, &registry).unwrap();
    Rc::new(RefCell::new(LitzBoard::new(flat).unwrap()))
}

/// The Waveshare P4 board's ST7796 panel is 320 by 480 and the vendor model
/// answers with it even before a pixel is written.
#[cfg(feature = "esp32p4")]
#[test]
fn the_p4_board_model_supplies_its_panel() {
    let mut chip = litz_esp::backend::P4Rev3::new(MAC, FLASH).with_shared_board_model(
        board("board-waveshare-p4-lcd35"),
        0,
        Some("waveshare-p4-lcd35"),
    );
    let (width, height, pixels, _) = chip.display().expect("the vendor board has a panel");
    assert_eq!((width, height), (320, 480));
    assert_eq!(pixels.len(), 320 * 480);
}

/// A manifest with no model leaves the diagram alone, so a board with no
/// display parts on its buses has no display to show.
#[cfg(feature = "esp32p4")]
#[test]
fn a_board_without_a_model_has_only_the_diagram() {
    let mut chip = litz_esp::backend::P4Rev3::new(MAC, FLASH)
        .with_shared_board(board("board-esp32-p4-function-ev"), 0);
    assert!(chip.display().is_none());
}

/// The ESP-Mosaico's CO5300 is a square 480 by 480 AMOLED.
#[cfg(feature = "esp32s31")]
#[test]
fn the_s31_board_model_supplies_its_panel() {
    let mut chip = litz_esp::backend::S31::new(MAC, FLASH).with_shared_board_model(
        board("board-esp32-s31-mosaico"),
        0,
        Some("mosaico"),
    );
    let (width, height, pixels, _) = chip.display().expect("the vendor board has a panel");
    assert_eq!((width, height), (480, 480));
    assert_eq!(pixels.len(), 480 * 480);
}
