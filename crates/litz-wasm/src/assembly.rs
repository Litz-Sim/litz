//! Assembly as a host sees it: one source text in, one JSON report out.
//!
//! The bytes travel as lowercase hex rather than a second buffer-and-call
//! pair: the report and the image come from the same run, so a host cannot
//! end up with an image whose symbols belong to a different assembly.

use litz_asm::{Image, assemble};
use serde::Serialize;

#[derive(Serialize)]
struct Report {
    /// The image in lowercase hex, empty when the source did not assemble.
    bytes: String,
    symbols: Vec<Symbol>,
    diagnostics: Vec<Diagnostic>,
}

#[derive(Serialize)]
struct Symbol {
    name: String,
    value: u32,
}

#[derive(Serialize)]
struct Diagnostic {
    line: usize,
    message: String,
}

/// Assemble `source` for the chip `chip` names.
///
/// The failure mode is the chip name: a source that does not assemble is a
/// report with diagnostics, not an error, because the editor shows those on
/// the lines they came from.
pub(crate) fn assemble_json(chip: &str, source: &str) -> Result<String, String> {
    let chip = match litz_asm::Chip::parse(chip) {
        Some(chip) => chip,
        None => return Err(format!("{chip:?} is not a chip this assembler knows")),
    };
    let report = match assemble(chip, source) {
        Ok(Image { bytes, symbols }) => Report {
            bytes: hex(&bytes),
            symbols: symbols
                .into_iter()
                .map(|(name, value)| Symbol { name, value })
                .collect(),
            diagnostics: Vec::new(),
        },
        Err(errors) => Report {
            bytes: String::new(),
            symbols: Vec::new(),
            diagnostics: errors
                .into_iter()
                .map(|error| Diagnostic {
                    line: error.line,
                    message: error.message,
                })
                .collect(),
        },
    };
    serde_json::to_string(&report)
        .map_err(|error| format!("the assembly report could not be written: {error}"))
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}
