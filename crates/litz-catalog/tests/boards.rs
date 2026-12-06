//! Each board manifest we ship parses through the catalog's text entry point.
//!
//! These boards are intentionally not in [`Registry::builtin`]; integration
//! registers them centrally. The test therefore reads the file from disk and
//! inserts it into a fresh registry, which also proves the manifest stands on
//! its own rather than relying on builtin registration.

use std::collections::HashSet;
use std::path::Path;

use litz_catalog::{BoardPinTarget, Registry};

/// `(board id, chip backend, highest GPIO the chip adapter accepts)`.
const BOARDS: &[(&str, &str, u32)] = &[
    ("board-arduino-nano", "atmega328p", 21),
    ("board-arduino-pro-mini", "atmega328p", 21),
    ("board-esp32-s3-devkitc-1-n16r8", "esp32s3", 48),
    ("board-esp32-c6-devkitm-1", "esp32c6", 23),
    ("board-esp32-c3-supermini", "esp32c3", 21),
    ("board-waveshare-p4-lcd35", "esp32p4rev3", 56),
    ("board-esp32-s31-mosaico", "esp32s31", 61),
    ("board-seeed-xiao-esp32c6", "esp32c6", 23),
    ("board-seeed-xiao-rp2040", "rp2040", 29),
    ("board-raspberry-pi-pico-2", "rp2350", 29),
    ("board-stc89c52", "stc89c52", 31),
    ("board-ch32v003", "ch32v003", 17),
    ("board-arduino-mega2560", "atmega2560", 87),
    ("board-arduino-leonardo", "atmega32u4", 39),
    ("board-attiny85", "attiny85", 5),
];

fn load(id: &str) -> (Registry, String) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("builtin")
        .join("boards")
        .join(format!("{id}.toml"));
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("{}: {error}", path.display()));

    let mut catalog = Registry::new();
    let loaded = catalog
        .insert_text(&text)
        .unwrap_or_else(|error| panic!("{id}: {error}"));
    (catalog, loaded)
}

#[test]
fn new_board_manifests_load_and_map_their_pins() {
    for &(id, chip, max_gpio) in BOARDS {
        let (catalog, loaded) = load(id);
        assert_eq!(loaded, id, "{id}: the manifest id must match its file");

        let manifest = catalog
            .get(id)
            .unwrap_or_else(|| panic!("{id} did not load"));
        let info = manifest
            .board
            .as_ref()
            .unwrap_or_else(|| panic!("{id} is not a board"));
        assert_eq!(info.chip.as_deref(), Some(chip), "{id}: chip backend");

        let mut seen = HashSet::new();
        for pin in &info.header {
            let BoardPinTarget::Gpio(gpio) = pin.target else {
                continue;
            };
            assert!(
                gpio <= max_gpio,
                "{id}: pin {:?} is gpio {gpio}, above the adapter's {max_gpio}",
                pin.name
            );
            assert!(
                seen.insert(gpio),
                "{id}: gpio {gpio} is claimed by more than one header pin",
            );
        }
        assert!(!seen.is_empty(), "{id} maps no GPIO pins");
    }
}

/// A board whose parts the chip crate carries records the vendor model name,
/// so the runner can hand it to the backend instead of leaving the board's
/// panel and touch controller out of the run.
#[test]
fn a_vendor_board_names_its_model() {
    let models = [
        ("board-waveshare-p4-lcd35", "waveshare-p4-lcd35"),
        ("board-esp32-s31-mosaico", "mosaico"),
    ];
    for (id, model) in models {
        let (catalog, loaded) = load(id);
        assert_eq!(loaded, id);
        let info = catalog.get(id).and_then(|manifest| manifest.board.as_ref());
        assert_eq!(info.and_then(|info| info.model.as_deref()), Some(model));
    }
}
