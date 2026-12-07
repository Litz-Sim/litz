//! SPICE fidelity for Litz.
//!
//! `litz-analog` is the fast, deterministic solver the board and the
//! 48 kHz audio graph use. This crate is the other half: a full SPICE
//! front end and engine for vendor models and the analyses that need
//! more than a small MNA solve. It is built on Dune, a pure-Rust,
//! wasm-ready rewrite of SPICE3f5 and the ngspice device set, and adds
//! the PSpice dialect translation and vendor model handling that
//! semiconductor libraries need. Dune is built with its `xingo-sparse`
//! LU backend: the sparsity pattern is analysed once, and each Newton
//! iteration or transient step refactors the same pattern, so decks with
//! thousands of nodes do not pay a dense `O(N^3)` factorisation.
//!
//! The crate is deliberately independent of `litz-board`: a caller can
//! load a vendor `.lib`, map its pins, and run a deck without a board,
//! and `litz-board` can use the same API to build a deck from its flat
//! nets.
//!
//! ```no_run
//! use litz_spice::{ModelLibrary, SpiceDeck};
//!
//! let library = ModelLibrary::from_text(
//!     "OPA1641.lib",
//!     std::fs::read_to_string("OPA1641.lib").unwrap(),
//! )
//! .unwrap();
//! assert!(library.subcircuit("OPA1641").is_some());
//!
//! let deck = SpiceDeck::from_text("mixer.cir", r#"
//! mixer
//! V1 in 0 DC 1
//! R1 in out 1k
//! C1 out 0 100n
//! .op
//! .end
//! "#).unwrap();
//! let op = deck.op().unwrap();
//! assert!((SpiceDeck::node_voltage(&op.solution, "out").unwrap() - 1.0).abs() < 1e-6);
//! ```
#![forbid(unsafe_code)]

pub mod deck;
pub mod library;
pub mod pspice;
pub mod vendor;

pub use deck::SpiceDeck;
pub use dune_core::{
    Ac, AcSweep, Dc, DcSweep, Disto, Noise, Op, OutputVar, Pz, PzInput, PzWhich, Sens, SensAc,
    Solution, Tran, VarType,
};
pub use library::{EncryptionMarker, ModelCard, ModelLibrary, Subcircuit, detect_encryption};
pub use pspice::{LogicalLine, Normalization, Unsupported, logical_lines, normalize, split_tokens};
pub use vendor::{VendorModel, VendorRegistry};

/// Errors from model loading, deck parsing or simulation.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The model library or deck carries an encrypted vendor block.
    /// No open-source simulator can read it; the caller should tell the
    /// user to ask the vendor for a plain-text model.
    #[error(
        "{name}:{line}: encrypted vendor model ({marker}); only the simulator it was encrypted for can read it"
    )]
    Encrypted {
        /// File or deck name.
        name: String,
        /// 1-based line of the marker.
        line: usize,
        /// The marker that identified the block.
        marker: String,
    },
    /// The deck did not parse.
    #[error("{name}: {diagnostics:?}")]
    Parse {
        /// File or deck name.
        name: String,
        /// Rendered parser diagnostics.
        diagnostics: Vec<String>,
    },
    /// The engine could not build or solve the circuit.
    #[error("simulation failed: {0}")]
    Simulation(String),
    /// A vendor model could not be bound to a part.
    #[error("{target}: {message}")]
    Vendor {
        /// The flat part id.
        target: String,
        /// What is wrong with the binding.
        message: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use dune_core::AcSweep;

    fn rc_deck() -> SpiceDeck {
        SpiceDeck::from_text(
            "rc.cir",
            "rc low pass\nV1 in 0 DC 1 AC 1\nR1 in out 1k\nC1 out 0 100n\n.op\n.ac dec 10 10 100k\n.tran 1u 5m\n.end\n",
        )
        .unwrap()
    }

    #[test]
    fn a_deck_runs_its_operating_point() {
        let deck = rc_deck();
        let op = deck.op().unwrap();
        let out = SpiceDeck::node_voltage(&op.solution, "out").unwrap();
        assert!((out - 1.0).abs() < 1e-6, "out = {out}");
    }

    #[test]
    fn an_ac_sweep_reaches_the_low_pass_corner() {
        let deck = rc_deck();
        let ac = deck.ac(AcSweep::Decade, 10, 10.0, 100_000.0).unwrap();
        let magnitude = ac.solution.column_complex("v(out)").unwrap();
        // At 10 Hz the 1.59 kHz corner is still flat.
        assert!((magnitude[0].norm() - 1.0).abs() < 0.02);
        // Well above the corner the output is more than 20 dB down.
        assert!(magnitude.last().unwrap().norm() < 0.1);
    }

    #[test]
    fn a_transient_settles_on_the_dc_value() {
        let deck = rc_deck();
        let tran = deck.tran(1e-6, 5e-3, 0.0, None, false).unwrap();
        let out = SpiceDeck::node_waveform(&tran.solution, "out").unwrap();
        let last = *out.last().unwrap();
        assert!((last - 1.0).abs() < 1e-3, "last = {last}");
    }

    #[test]
    fn an_pspice_e_source_value_is_lowered_and_runs() {
        let deck = SpiceDeck::from_text(
            "abm.cir",
            "abm\nV1 in 0 DC 1\nE1 out 0 VALUE={V(in)*2}\nR1 out 0 1k\n.op\n.end\n",
        )
        .unwrap();
        let op = deck.op().unwrap();
        let out = SpiceDeck::node_voltage(&op.solution, "out").unwrap();
        assert!((out - 2.0).abs() < 1e-6, "out = {out}");
    }

    #[test]
    fn a_pspice_poly_source_is_lowered_and_runs() {
        let deck = SpiceDeck::from_text(
            "poly.cir",
            "poly\nV1 in 0 DC 1.5\nE1 out 0 POLY(1) in 0 0 2\nR1 out 0 1k\n.op\n.end\n",
        )
        .unwrap();
        let op = deck.op().unwrap();
        let out = SpiceDeck::node_voltage(&op.solution, "out").unwrap();
        assert!((out - 3.0).abs() < 1e-6, "out = {out}");
    }

    #[test]
    fn an_pspice_table_is_lowered_to_uramp_segments() {
        let deck = SpiceDeck::from_text(
            "table.cir",
            "table\nV1 in 0 DC 1.5\nE1 out 0 TABLE {V(in)} = (0,0) (1,2) (2,0)\nR1 out 0 1k\n.op\n.end\n",
        )
        .unwrap();
        let op = deck.op().unwrap();
        let out = SpiceDeck::node_voltage(&op.solution, "out").unwrap();
        assert!((out - 1.0).abs() < 1e-6, "out = {out}");
    }

    #[test]
    fn a_dc_sweep_traces_the_divider() {
        let deck = SpiceDeck::from_text(
            "divider.cir",
            "divider\nV1 in 0 DC 0\nR1 in out 1k\nR2 out 0 1k\n.end\n",
        )
        .unwrap();
        let dc = deck
            .dc(&[DcSweep {
                src: "v1".to_string(),
                start: 0.0,
                stop: 2.0,
                step: 1.0,
            }])
            .unwrap();
        let out = dc.solution.column("v(out)").unwrap();
        assert_eq!(out.len(), 3);
        assert!((out[1] - 0.5).abs() < 1e-9, "{out:?}");
        assert!((out[2] - 1.0).abs() < 1e-9, "{out:?}");
    }

    #[test]
    fn a_pole_zero_analysis_finds_the_rc_pole() {
        let deck = SpiceDeck::from_text(
            "rcpz.cir",
            "rc pole\nV1 in 0 DC 1 AC 1\nR1 in out 1k\nC1 out 0 100n\n.end\n",
        )
        .unwrap();
        let pz = deck
            .pz(["in", "0", "out", "0"], PzInput::Voltage, PzWhich::Poles)
            .unwrap();
        assert!(pz.solution.num_points() > 0);
    }

    #[test]
    fn a_noise_analysis_reads_the_rc_output() {
        let deck = SpiceDeck::from_text(
            "rcnoise.cir",
            "rc noise\nV1 in 0 DC 1 AC 1\nR1 in out 1k\nC1 out 0 100n\n.end\n",
        )
        .unwrap();
        let noise = deck
            .noise(
                &OutputVar::Voltage {
                    node: "out".to_string(),
                    reference: None,
                },
                "v1",
                AcSweep::Decade,
                10,
                10.0,
                10_000.0,
                None,
            )
            .unwrap();
        assert!(noise.density.num_points() > 0);
    }

    #[test]
    fn an_encrypted_deck_is_refused_before_parsing() {
        let error =
            SpiceDeck::from_text("ti.cir", "ti model\n*$CDNENCSTART\nbinary\n.end\n").unwrap_err();
        assert!(matches!(error, Error::Encrypted { .. }));
    }

    #[test]
    fn an_in_memory_include_resolves_without_a_filesystem() {
        let deck = SpiceDeck::from_text_with_files(
            "root.cir",
            "root\n.include gain.lib\nV1 in 0 DC 1\nX1 in out gain\nR1 out 0 1k\n.op\n.end\n",
            &[(
                "gain.lib".to_string(),
                ".subckt gain in out\nE1 out 0 VALUE={V(in)*3}\n.ends\n".to_string(),
            )],
        )
        .unwrap();
        let op = deck.op().unwrap();
        let out = SpiceDeck::node_voltage(&op.solution, "out").unwrap();
        assert!((out - 3.0).abs() < 1e-6, "out = {out}");
    }
}
