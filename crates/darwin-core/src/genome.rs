use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{Code, Fault, Res};

/// Chambers whose seat and skill expression Darwin may mutate. `guard` is Rust and never mutates.
pub const LOCI: [&str; 4] = ["lower_house", "senate", "budget", "president"];

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Seat {
    #[serde(rename = "h")]
    pub harness: String,
    #[serde(rename = "m")]
    pub model: String,
    #[serde(rename = "f")]
    pub family: String,
}

/// Genotype: the seat of each chamber and, for each pinned skill, the chambers that load it by default.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Genome {
    #[serde(rename = "s")]
    pub seats: BTreeMap<String, Seat>,
    #[serde(rename = "x")]
    pub expr: BTreeMap<String, BTreeSet<String>>,
}

/// Where each mutable skill may express itself. Read from the catalog, never mutated.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Niche {
    pub roles: BTreeMap<String, BTreeSet<String>>,
}

impl Genome {
    pub fn read(catalog: &Value) -> Res<(Genome, Niche)> {
        let bad = |what: &str| Fault::new(Code::Genome, json!({ "at": what }));
        let chambers = catalog
            .get("chambers")
            .and_then(Value::as_object)
            .ok_or_else(|| bad("chambers"))?;
        let mut seats = BTreeMap::new();
        for locus in LOCI {
            let raw = chambers.get(locus).ok_or_else(|| bad(locus))?;
            let field = |key: &str| {
                raw.get(key)
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .ok_or_else(|| bad(&format!("{locus}.{key}")))
            };
            seats.insert(
                locus.to_string(),
                Seat {
                    harness: field("harness")?,
                    model: field("model")?,
                    family: field("family")?,
                },
            );
        }
        let mut expr = BTreeMap::new();
        let mut niche = Niche::default();
        for skill in catalog
            .get("skills")
            .and_then(Value::as_array)
            .ok_or_else(|| bad("skills"))?
        {
            if skill.get("origin").and_then(Value::as_str) != Some("plugin") {
                continue;
            }
            let name = skill
                .get("name")
                .and_then(Value::as_str)
                .ok_or_else(|| bad("skills.name"))?;
            let set = |key: &str| -> Res<BTreeSet<String>> {
                Ok(skill
                    .get(key)
                    .and_then(Value::as_array)
                    .ok_or_else(|| bad(&format!("{name}.{key}")))?
                    .iter()
                    .filter_map(Value::as_str)
                    .filter(|chamber| LOCI.contains(chamber))
                    .map(str::to_string)
                    .collect())
            };
            expr.insert(name.to_string(), set("defaults")?);
            niche.roles.insert(name.to_string(), set("roles")?);
        }
        Ok((Genome { seats, expr }, niche))
    }

    /// Phenotype: the base catalog with only the allowlisted slots rewritten.
    pub fn express(&self, base: &Value) -> Res<Value> {
        let mut out = base.clone();
        let bad = |what: &str| Fault::new(Code::Genome, json!({ "at": what }));
        let chambers = out
            .get_mut("chambers")
            .and_then(Value::as_object_mut)
            .ok_or_else(|| bad("chambers"))?;
        for (locus, seat) in &self.seats {
            chambers.insert(
                locus.clone(),
                json!({ "harness": seat.harness, "model": seat.model, "family": seat.family }),
            );
        }
        let skills = out
            .get_mut("skills")
            .and_then(Value::as_array_mut)
            .ok_or_else(|| bad("skills"))?;
        for skill in skills.iter_mut() {
            let Some(name) = skill.get("name").and_then(Value::as_str) else {
                continue;
            };
            if let Some(chambers) = self.expr.get(name) {
                let ordered: Vec<&str> = LOCI
                    .iter()
                    .copied()
                    .filter(|locus| chambers.contains(*locus))
                    .collect();
                skill["defaults"] = json!(ordered);
            }
        }
        Ok(out)
    }

    /// Structural complexity cost (active skill-chamber bindings) used for parsimony tie-breaking.
    pub fn complexity_cost(&self) -> usize {
        self.expr.values().map(BTreeSet::len).sum()
    }

    pub fn hash(&self) -> String {
        crate::archive::hash_genome(self)
    }
}
