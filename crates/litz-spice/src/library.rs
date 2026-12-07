//! Vendor model library handling.
//!
//! A semiconductor vendor ships a `.lib` (or `.cir`, `.mod`, `.sub`)
//! file holding `.model` cards and `.subckt` definitions, often inside
//! `.lib section` … `.endl` blocks. Litz does not bundle those files:
//! their licences belong to the vendor. What this module does is read
//! one the user supplied, list what it contains, detect encrypted
//! blocks, and hand the normalized text to the Dune deck parser.

use crate::Error;
use crate::pspice::{self, Normalization};

/// One marker that identifies an encrypted vendor model. Encrypted
/// models can only be read by the simulator they were encrypted for;
/// no open-source simulator can decrypt them, so the only honest
/// response is a precise error.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EncryptionMarker {
    /// 1-based line number.
    pub line: usize,
    /// The marker text, for the diagnostic.
    pub marker: String,
}

/// One `.subckt` definition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Subcircuit {
    /// Lowercased name.
    pub name: String,
    /// Pin names in declaration order.
    pub pins: Vec<String>,
    /// Default parameter names, without values.
    pub params: Vec<String>,
    /// 1-based line of the `.subckt` card.
    pub line: usize,
}

/// One `.model` card.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelCard {
    /// Lowercased name.
    pub name: String,
    /// Lowercased model type (`npn`, `d`, `nmos`, ...).
    pub kind: String,
    /// 1-based line of the `.model` card.
    pub line: usize,
}

/// A parsed vendor library.
#[derive(Clone, Debug)]
pub struct ModelLibrary {
    /// The file name the caller supplied.
    pub name: String,
    /// Original text.
    pub text: String,
    /// PSpice-normalized text.
    pub normalization: Normalization,
    /// `.lib section` names, in order.
    pub sections: Vec<String>,
    /// `.subckt` definitions.
    pub subcircuits: Vec<Subcircuit>,
    /// `.model` definitions.
    pub models: Vec<ModelCard>,
}

impl ModelLibrary {
    /// Parse a library from text. Encryption is checked before parsing:
    /// there is no useful partial result for an encrypted block.
    pub fn from_text(name: impl Into<String>, text: impl Into<String>) -> Result<Self, Error> {
        let name = name.into();
        let text = text.into();
        if let Some(marker) = detect_encryption(&text) {
            return Err(Error::Encrypted {
                name,
                line: marker.line,
                marker: marker.marker,
            });
        }
        let normalization = pspice::normalize(&text);
        let mut sections = Vec::new();
        let mut subcircuits = Vec::new();
        let mut models = Vec::new();
        let mut current: Option<Subcircuit> = None;
        for logical in pspice::logical_lines(&normalization.text) {
            let trimmed = logical.text.trim();
            if trimmed.is_empty() || trimmed.starts_with('*') {
                continue;
            }
            let tokens = pspice::split_tokens(trimmed);
            if tokens.is_empty() {
                continue;
            }
            let keyword = tokens[0].to_ascii_lowercase();
            match keyword.as_str() {
                // `.lib <section>` opens a section; `.lib <path>` on the
                // first line of a library names a file, not a section.
                ".lib" if tokens.len() >= 2 && !tokens[1].contains('.') => {
                    sections.push(tokens[1].to_ascii_lowercase());
                }
                ".subckt" => {
                    if tokens.len() < 2 {
                        continue;
                    }
                    let mut pins = Vec::new();
                    let mut params = Vec::new();
                    let mut in_params = false;
                    for token in &tokens[2..] {
                        if token.eq_ignore_ascii_case("params:") {
                            in_params = true;
                            continue;
                        }
                        if in_params {
                            let name = token.split('=').next().unwrap_or(token);
                            if !name.is_empty() {
                                params.push(name.to_ascii_lowercase());
                            }
                        } else {
                            pins.push(token.clone());
                        }
                    }
                    current = Some(Subcircuit {
                        name: tokens[1].to_ascii_lowercase(),
                        pins,
                        params,
                        line: logical.line,
                    });
                }
                ".ends" => {
                    if let Some(done) = current.take() {
                        subcircuits.push(done);
                    }
                }
                ".model" if tokens.len() >= 3 => {
                    models.push(ModelCard {
                        name: tokens[1].to_ascii_lowercase(),
                        kind: model_kind(&tokens[2]),
                        line: logical.line,
                    });
                }
                _ => {}
            }
        }
        if let Some(unclosed) = current {
            subcircuits.push(unclosed);
        }
        Ok(Self {
            name,
            text,
            normalization,
            sections,
            subcircuits,
            models,
        })
    }

    /// Find a subcircuit by name, case-insensitively.
    pub fn subcircuit(&self, name: &str) -> Option<&Subcircuit> {
        self.subcircuits
            .iter()
            .find(|part| part.name.eq_ignore_ascii_case(name))
    }

    /// Find a model by name, case-insensitively.
    pub fn model(&self, name: &str) -> Option<&ModelCard> {
        self.models
            .iter()
            .find(|model| model.name.eq_ignore_ascii_case(name))
    }

    /// A short, human-readable inventory for `litz model list`.
    pub fn summary(&self) -> String {
        let mut out = format!(
            "{}: {} subcircuit(s), {} model(s), {} section(s)\n",
            self.name,
            self.subcircuits.len(),
            self.models.len(),
            self.sections.len()
        );
        for part in &self.subcircuits {
            out.push_str(&format!(
                "  subckt {} ({})\n",
                part.name,
                part.pins.join(" ")
            ));
        }
        for model in &self.models {
            out.push_str(&format!("  model {} ({})\n", model.name, model.kind));
        }
        out
    }
}

fn model_kind(token: &str) -> String {
    let lower = token.to_ascii_lowercase();
    match lower.find('(') {
        Some(index) => lower[..index].to_string(),
        None => lower,
    }
}

/// Detect the markers PSpice and LTspice use for encrypted blocks.
pub fn detect_encryption(text: &str) -> Option<EncryptionMarker> {
    for (index, line) in text.lines().enumerate() {
        let upper = line.to_ascii_uppercase();
        for marker in [
            "$CDNENCSTART",
            "**$ENCRYPTED_LIB",
            "*$ENCRYPTED_LIB",
            "$ENCRYPTED_LIB",
        ] {
            if upper.contains(marker) {
                return Some(EncryptionMarker {
                    line: index + 1,
                    marker: marker.to_string(),
                });
            }
        }
        if upper.trim().eq_ignore_ascii_case(".PROT") {
            return Some(EncryptionMarker {
                line: index + 1,
                marker: ".PROT".to_string(),
            });
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plain_text_library_lists_its_subcircuits_and_models() {
        let library = ModelLibrary::from_text(
            "opamp.lib",
            "* OPA1641\n.subckt OPA1641 IN+ IN- VCC VEE OUT\nQ1 out in+ vcc npn\n.ends\n.model npn NPN(BF=100)\n",
        )
        .unwrap();
        let part = library.subcircuit("opa1641").unwrap();
        assert_eq!(part.pins, ["IN+", "IN-", "VCC", "VEE", "OUT"]);
        assert!(library.model("NPN").is_some());
    }

    #[test]
    fn an_encrypted_library_is_refused_with_the_line() {
        let error =
            ModelLibrary::from_text("ti.lib", "* power model\n*$CDNENCSTART\nsome binary\n")
                .unwrap_err();
        match error {
            Error::Encrypted { line, .. } => assert_eq!(line, 2),
            other => panic!("unexpected error: {other}"),
        }
    }

    #[test]
    fn subcircuit_parameters_are_separated_from_pins() {
        let library = ModelLibrary::from_text(
            "gain.lib",
            ".subckt gain in out PARAMS: r=1k c=1n\nR1 in out {r}\n.ends\n",
        )
        .unwrap();
        let part = library.subcircuit("gain").unwrap();
        assert_eq!(part.pins, ["in", "out"]);
        assert_eq!(part.params, ["r", "c"]);
    }
}
