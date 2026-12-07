//! Running a SPICE deck through the Dune engine.
//!
//! Dune is the fidelity engine: it owns the MNA assembly, the device
//! models, Newton iteration, timestep control and the analyses. This
//! module is the seam Litz uses: normalize the vendor dialect, parse,
//! build, run, and hand back a solution whose columns are addressed by
//! the same node names the deck uses.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use dune_core::{
    Ac, AcSweep, Circuit, Dc, DcSweep, Disto, Noise, Op, Options, OutputVar, Pz, PzInput, PzWhich,
    Sens, SensAc, Solution, Tran,
};
use dune_netlist::deck::IncludeLoader;
use dune_netlist::ir::Netlist;

use crate::Error;
use crate::library::detect_encryption;
use crate::pspice::{self, Normalization, Unsupported};

/// A parsed and built circuit ready to run.
pub struct SpiceDeck {
    /// The deck title (the first line).
    pub title: String,
    /// The normalized deck text, for diagnostics and export.
    pub text: String,
    /// Rewrites and constructs the front end could not lower.
    pub normalization: Normalization,
    /// Parser warnings and elaboration notes.
    pub notes: Vec<String>,
    circuit: Circuit,
    options: Options,
}

impl std::fmt::Debug for SpiceDeck {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SpiceDeck")
            .field("title", &self.title)
            .field("notes", &self.notes)
            .finish_non_exhaustive()
    }
}

impl SpiceDeck {
    /// Build a deck from text, resolving `.include`/`.lib` on the file
    /// system relative to `name`.
    pub fn from_text(name: &str, text: &str) -> Result<Self, Error> {
        let mut loader = FsLoader;
        Self::from_text_with_loader(name, text, &mut loader)
    }

    /// Build a deck from text and an in-memory set of included files.
    /// The keys are the paths the deck names; a key's file name is also
    /// accepted as a fallback so a vendor library can be dropped in
    /// without rewriting every `.include`.
    pub fn from_text_with_files(
        name: &str,
        text: &str,
        files: &[(String, String)],
    ) -> Result<Self, Error> {
        let mut loader = MapLoader {
            files: files
                .iter()
                .map(|(path, body)| (path.clone(), body.clone()))
                .collect(),
        };
        Self::from_text_with_loader(name, text, &mut loader)
    }

    fn from_text_with_loader(
        name: &str,
        text: &str,
        loader: &mut dyn IncludeLoader,
    ) -> Result<Self, Error> {
        if let Some(marker) = detect_encryption(text) {
            return Err(Error::Encrypted {
                name: name.to_string(),
                line: marker.line,
                marker: marker.marker,
            });
        }
        let normalization = pspice::normalize(text);
        let parsed =
            dune_netlist::parse_with_loader(Path::new(name), normalization.text.clone(), loader);
        let mut errors = Vec::new();
        let mut notes = Vec::new();
        for diagnostic in &parsed.diags {
            let rendered = diagnostic.render(&parsed.sources);
            if diagnostic.severity == dune_netlist::Severity::Error {
                errors.push(rendered);
            } else {
                notes.push(rendered);
            }
        }
        if !errors.is_empty() {
            return Err(Error::Parse {
                name: name.to_string(),
                diagnostics: errors,
            });
        }
        notes.extend(normalization.warnings.clone());
        notes.extend(unsupported_notes(&normalization.unsupported));
        let (circuit, elaboration) = Circuit::from_netlist(&parsed.netlist)
            .map_err(|error| Error::Simulation(error.to_string()))?;
        notes.extend(elaboration);
        let mut options = Options::default();
        let mut option_diagnostics = Vec::new();
        options.apply(&parsed.netlist.options, &mut option_diagnostics);
        for diagnostic in option_diagnostics {
            notes.push(diagnostic.render(&parsed.sources));
        }
        Ok(Self {
            title: parsed.netlist.title.clone(),
            text: normalization.text.clone(),
            normalization,
            notes,
            circuit,
            options,
        })
    }

    /// The deck's options, as applied from `.options`.
    pub fn options(&self) -> &Options {
        &self.options
    }

    /// Mutable options for a caller that wants to change tolerances or
    /// temperature before a run.
    pub fn options_mut(&mut self) -> &mut Options {
        &mut self.options
    }

    /// The parsed netlist, for callers that need to inspect elements.
    pub fn netlist(&self) -> Result<Netlist, Error> {
        let parsed = dune_netlist::parse_str("deck", &self.text);
        if !parsed.is_clean() {
            return Err(Error::Parse {
                name: self.title.clone(),
                diagnostics: parsed
                    .diags
                    .iter()
                    .map(|diagnostic| diagnostic.render(&parsed.sources))
                    .collect(),
            });
        }
        Ok(parsed.netlist)
    }

    /// Compute the DC operating point.
    pub fn op(&self) -> Result<Op, Error> {
        self.circuit
            .op(&self.options)
            .map_err(|error| Error::Simulation(error.to_string()))
    }

    /// Run an AC sweep.
    pub fn ac(
        &self,
        sweep: AcSweep,
        points: usize,
        start_hz: f64,
        stop_hz: f64,
    ) -> Result<Ac, Error> {
        self.circuit
            .ac(&self.options, sweep, points, start_hz, stop_hz)
            .map_err(|error| Error::Simulation(error.to_string()))
    }

    /// Run a transient analysis. `tmax` bounds the internal step.
    pub fn tran(
        &self,
        tstep: f64,
        tstop: f64,
        tstart: f64,
        tmax: Option<f64>,
        uic: bool,
    ) -> Result<Tran, Error> {
        self.circuit
            .tran(&self.options, tstep, tstop, tstart, tmax, uic)
            .map_err(|error| Error::Simulation(error.to_string()))
    }

    /// Run a DC transfer-curve analysis over one or two sources,
    /// resistors or the temperature.
    pub fn dc(&self, sweeps: &[DcSweep]) -> Result<Dc, Error> {
        self.circuit
            .dc(&self.options, sweeps)
            .map_err(|error| Error::Simulation(error.to_string()))
    }

    /// Run a pole-zero analysis on the four named nodes.
    pub fn pz(&self, nodes: [&str; 4], input: PzInput, which: PzWhich) -> Result<Pz, Error> {
        self.circuit
            .pz(&self.options, nodes, input, which)
            .map_err(|error| Error::Simulation(error.to_string()))
    }

    /// Run a small-signal noise analysis from `input_source` to
    /// `output`.
    #[allow(clippy::too_many_arguments)]
    pub fn noise(
        &self,
        output: &OutputVar,
        input_source: &str,
        sweep: AcSweep,
        points: usize,
        start_hz: f64,
        stop_hz: f64,
        points_per_summary: Option<usize>,
    ) -> Result<Noise, Error> {
        self.circuit
            .noise(
                &self.options,
                output,
                input_source,
                sweep,
                points,
                start_hz,
                stop_hz,
                points_per_summary,
            )
            .map_err(|error| Error::Simulation(error.to_string()))
    }

    /// Run a sensitivity analysis. An empty `filters` list perturbs
    /// every parameter.
    pub fn sens(
        &self,
        output: &OutputVar,
        filters: &[String],
        ac: Option<SensAc>,
    ) -> Result<Sens, Error> {
        self.circuit
            .sens(&self.options, output, filters, ac)
            .map_err(|error| Error::Simulation(error.to_string()))
    }

    /// Run a distortion analysis.
    pub fn disto(
        &self,
        sweep: AcSweep,
        points: usize,
        start_hz: f64,
        stop_hz: f64,
        f2_over_f1: Option<f64>,
    ) -> Result<Disto, Error> {
        self.circuit
            .disto(&self.options, sweep, points, start_hz, stop_hz, f2_over_f1)
            .map_err(|error| Error::Simulation(error.to_string()))
    }

    /// The voltage of `node` in the first (or only) point of a
    /// solution. Node names are case-insensitive, like the deck.
    pub fn node_voltage(solution: &Solution, node: &str) -> Option<f64> {
        let column = solution.column(&format!("v({node})"))?;
        column.first().copied()
    }

    /// All voltages of `node` over a solution's points.
    pub fn node_waveform<'a>(solution: &'a Solution, node: &str) -> Option<&'a [f64]> {
        solution.column(&format!("v({node})"))
    }
}

fn unsupported_notes(constructs: &[Unsupported]) -> Vec<String> {
    constructs
        .iter()
        .map(|item| {
            format!(
                "line {}: {} is not lowered yet: {}",
                item.line, item.construct, item.card
            )
        })
        .collect()
}

struct FsLoader;

impl IncludeLoader for FsLoader {
    fn load(&mut self, path: &Path, limit: u64) -> Result<String, String> {
        use std::io::Read;
        let metadata = std::fs::metadata(path).map_err(|error| error.to_string())?;
        if !metadata.is_file() {
            return Err("not a regular file".to_string());
        }
        let file = std::fs::File::open(path).map_err(|error| error.to_string())?;
        let mut text = String::new();
        file.take(limit.saturating_add(1))
            .read_to_string(&mut text)
            .map_err(|error| error.to_string())?;
        if text.len() as u64 > limit {
            return Err(format!(
                "larger than the deck's remaining {limit}-byte budget"
            ));
        }
        prepare_include(text)
    }
}

/// Normalize a file the deck includes. Vendor libraries reach the
/// parser through the loader, so the PSpice dialect translation has to
/// happen here as well as on the root deck.
fn prepare_include(text: String) -> Result<String, String> {
    if let Some(marker) = detect_encryption(&text) {
        return Err(format!(
            "line {}: encrypted vendor model ({}); only the simulator it was encrypted for can read it",
            marker.line, marker.marker
        ));
    }
    Ok(pspice::normalize(&text).text)
}

struct MapLoader {
    files: HashMap<String, String>,
}

impl MapLoader {
    fn lookup(&self, path: &Path) -> Option<&String> {
        let key = path.to_string_lossy();
        if let Some(text) = self.files.get(key.as_ref()) {
            return Some(text);
        }
        let stripped = key.strip_prefix("./").unwrap_or(&key);
        if let Some(text) = self.files.get(stripped) {
            return Some(text);
        }
        let file_name = path.file_name()?.to_string_lossy();
        self.files
            .iter()
            .find(|(candidate, _)| {
                PathBuf::from(candidate)
                    .file_name()
                    .is_some_and(|name| name == file_name.as_ref())
            })
            .map(|(_, text)| text)
    }
}

impl IncludeLoader for MapLoader {
    fn load(&mut self, path: &Path, limit: u64) -> Result<String, String> {
        let text = self
            .lookup(path)
            .cloned()
            .ok_or_else(|| format!("no in-memory file named {}", path.display()))?;
        if text.len() as u64 > limit {
            return Err(format!(
                "larger than the deck's remaining {limit}-byte budget"
            ));
        }
        prepare_include(text)
    }
}
