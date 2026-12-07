//! Binding a board part to a vendor model.
//!
//! A semiconductor vendor's model is a subcircuit with pins in the
//! vendor's order, not the order Litz's part catalog uses. This module
//! holds the binding between the two: the library, the chosen
//! subcircuit, and a model-pin to part-pin map. The board turns a
//! binding into an `X` card once it knows which net each part pin is
//! on.

use std::collections::BTreeMap;

use crate::Error;
use crate::library::ModelLibrary;

/// One part bound to a subcircuit from a vendor library.
#[derive(Clone, Debug)]
pub struct VendorModel {
    /// The flat part id this model replaces, for example `u1`.
    pub target: String,
    /// The subcircuit name inside the library.
    pub subcircuit: String,
    /// Model pin to part pin, in the vendor's pin order.
    pub pins: Vec<(String, String)>,
    /// The library the subcircuit came from.
    pub library: ModelLibrary,
}

impl VendorModel {
    /// Bind `target` to `subcircuit`, mapping the vendor's pins to the
    /// part's pins. `mapping` is `(model pin, part pin)` in the order
    /// the subcircuit declares them.
    ///
    /// An empty mapping is accepted only when `subcircuit` is also
    /// empty; use [`VendorModel::identity`] to map pins by name.
    pub fn new(
        target: impl Into<String>,
        library: ModelLibrary,
        subcircuit: impl Into<String>,
        mapping: &[(String, String)],
    ) -> Result<Self, Error> {
        let target = target.into();
        let subcircuit = subcircuit.into();
        let part = library
            .subcircuit(&subcircuit)
            .ok_or_else(|| Error::Vendor {
                target: target.clone(),
                message: format!("{} has no subcircuit named `{subcircuit}`", library.name),
            })?;
        if mapping.len() != part.pins.len() {
            return Err(Error::Vendor {
                target: target.clone(),
                message: format!(
                    "subcircuit `{}` has {} pin(s) ({}), but the binding names {}",
                    part.name,
                    part.pins.len(),
                    part.pins.join(" "),
                    mapping.len()
                ),
            });
        }
        let mut seen = BTreeMap::new();
        for (model_pin, part_pin) in mapping {
            if seen
                .insert(model_pin.to_ascii_lowercase(), part_pin)
                .is_some()
            {
                return Err(Error::Vendor {
                    target: target.clone(),
                    message: format!("model pin `{model_pin}` is mapped twice"),
                });
            }
        }
        Ok(Self {
            target,
            subcircuit: part.name.clone(),
            pins: mapping.to_vec(),
            library,
        })
    }

    /// Bind the subcircuit's pins to the part pins of the same name.
    pub fn identity(
        target: impl Into<String>,
        library: ModelLibrary,
        subcircuit: impl Into<String>,
    ) -> Result<Self, Error> {
        let target = target.into();
        let subcircuit = subcircuit.into();
        let part = library
            .subcircuit(&subcircuit)
            .ok_or_else(|| Error::Vendor {
                target: target.clone(),
                message: format!("{} has no subcircuit named `{subcircuit}`", library.name),
            })?;
        let mapping: Vec<(String, String)> = part
            .pins
            .iter()
            .map(|pin| (pin.clone(), pin.clone()))
            .collect();
        Self::new(target, library, subcircuit, &mapping)
    }

    /// The `X` card for this binding, given a lookup from part pin to
    /// deck node. A pin with no node is reported instead of silently
    /// grounded.
    pub fn card(
        &self,
        name: &str,
        node_of_pin: impl Fn(&str) -> Option<String>,
    ) -> Result<String, Error> {
        let mut nodes = Vec::with_capacity(self.pins.len());
        for (model_pin, part_pin) in &self.pins {
            let node = node_of_pin(part_pin).ok_or_else(|| Error::Vendor {
                target: self.target.clone(),
                message: format!(
                    "model pin `{model_pin}` maps to part pin `{part_pin}`, which is not on a solved net"
                ),
            })?;
            nodes.push(node);
        }
        Ok(format!("{name} {} {}", nodes.join(" "), self.subcircuit))
    }
}

/// The vendor models a run knows about, keyed by flat part id.
#[derive(Clone, Debug, Default)]
pub struct VendorRegistry {
    models: Vec<VendorModel>,
}

impl VendorRegistry {
    /// An empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a binding, replacing any earlier binding for the same part.
    pub fn insert(&mut self, model: VendorModel) {
        if let Some(slot) = self
            .models
            .iter_mut()
            .find(|candidate| candidate.target == model.target)
        {
            *slot = model;
        } else {
            self.models.push(model);
        }
    }

    /// The binding for a part, if any.
    pub fn get(&self, target: &str) -> Option<&VendorModel> {
        self.models.iter().find(|model| model.target == target)
    }

    /// Drop a part's binding. Returns whether one existed.
    pub fn remove(&mut self, target: &str) -> bool {
        let before = self.models.len();
        self.models.retain(|model| model.target != target);
        self.models.len() != before
    }

    /// Every binding, in insertion order.
    pub fn iter(&self) -> impl Iterator<Item = &VendorModel> {
        self.models.iter()
    }

    /// How many parts are bound.
    pub fn len(&self) -> usize {
        self.models.len()
    }

    /// Whether no part is bound.
    pub fn is_empty(&self) -> bool {
        self.models.is_empty()
    }

    /// The normalized library text for every distinct library, ready to
    /// append to a deck. A library used by several parts is emitted
    /// once.
    pub fn library_text(&self) -> String {
        let mut emitted = Vec::new();
        let mut text = String::new();
        for model in &self.models {
            if emitted
                .iter()
                .any(|name: &String| name == &model.library.name)
            {
                continue;
            }
            emitted.push(model.library.name.clone());
            text.push_str(&model.library.normalization.text);
            if !text.ends_with('\n') {
                text.push('\n');
            }
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn library() -> ModelLibrary {
        ModelLibrary::from_text(
            "opa.lib",
            ".subckt OPA IN+ IN- VCC VEE OUT\nE1 OUT 0 VALUE={V(IN+)-V(IN-)}\n.ends\n",
        )
        .unwrap()
    }

    #[test]
    fn a_binding_orders_the_nodes_the_way_the_subcircuit_declares_them() {
        let model = VendorModel::new(
            "u1",
            library(),
            "OPA",
            &[
                ("IN+".to_string(), "3".to_string()),
                ("IN-".to_string(), "2".to_string()),
                ("VCC".to_string(), "8".to_string()),
                ("VEE".to_string(), "4".to_string()),
                ("OUT".to_string(), "1".to_string()),
            ],
        )
        .unwrap();
        let card = model.card("XU1", |pin| Some(format!("n{pin}"))).unwrap();
        assert_eq!(card, "XU1 n3 n2 n8 n4 n1 opa");
    }

    #[test]
    fn a_pin_with_no_net_is_an_error() {
        let model = VendorModel::identity("u1", library(), "OPA").unwrap();
        let error = model
            .card("XU1", |pin| (pin == "OUT").then(|| "n1".to_string()))
            .unwrap_err();
        assert!(error.to_string().contains("not on a solved net"));
    }

    #[test]
    fn a_rebinding_replaces_the_old_model() {
        let mut registry = VendorRegistry::new();
        registry.insert(VendorModel::identity("u1", library(), "OPA").unwrap());
        registry.insert(VendorModel::identity("u1", library(), "OPA").unwrap());
        assert_eq!(registry.len(), 1);
    }

    #[test]
    fn a_shared_library_is_emitted_once() {
        let mut registry = VendorRegistry::new();
        registry.insert(VendorModel::identity("u1", library(), "OPA").unwrap());
        registry.insert(VendorModel::identity("u2", library(), "OPA").unwrap());
        assert_eq!(registry.library_text().matches(".subckt OPA").count(), 1);
    }
}
