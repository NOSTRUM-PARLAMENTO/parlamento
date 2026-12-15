//! Deterministic trajectory curation & anonymization (`Plan 015` Parte A: D15-01).
//! Produces `(agent_schema, genome_before, diff_op, genome_after, fitness_delta, outcome)` pairs
//! audited with `parlamento-guard` (`0` secrets, `0` PII, `0` private project names).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::budget::contains_api_key_pattern;
use crate::fitness::{score, Run};
use crate::mutate::Variant;
use crate::store::Fossil;
use crate::surrogate::scalar_fitness;
use crate::{Code, Fault, Res};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TrajectoryOutcome {
    Winner,
    Fossil,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrajectoryPair {
    pub agent_schema: String,
    pub genome_before: String,
    pub diff_op: String,
    pub genome_after: String,
    pub fitness_delta: f64,
    pub outcome: TrajectoryOutcome,
}

/// Curates and anonymizes evolutionary transitions from `living`, `fossils`, and `runs`.
/// Every emitted JSON line is verified with `parlamento-guard` + API-key redaction checks;
/// any leak aborts with `Code::Leak` so 0 tainted records can ever be exported.
pub fn curate_trajectories(
    agent_schema: &str,
    living: &[Variant],
    fossils: &[Fossil],
    runs: &[Run],
) -> Res<Vec<TrajectoryPair>> {
    let ranked = score(runs);
    let score_by_h: BTreeMap<&str, f64> = ranked
        .iter()
        .map(|f| (f.h.as_str(), scalar_fitness(f)))
        .collect();

    let mut pairs = Vec::new();
    for v in living {
        if let Some(parent_h) = v.p.first() {
            let before_s = score_by_h.get(parent_h.as_str()).copied().unwrap_or(0.0);
            let after_s = score_by_h.get(v.h.as_str()).copied().unwrap_or(0.0);
            pairs.push(TrajectoryPair {
                agent_schema: agent_schema.to_string(),
                genome_before: parent_h.clone(),
                diff_op: v
                    .o
                    .first()
                    .map(|op| format!("{op:?}").to_ascii_lowercase())
                    .unwrap_or_else(|| "mutate".to_string()),
                genome_after: v.h.clone(),
                fitness_delta: after_s - before_s,
                outcome: TrajectoryOutcome::Winner,
            });
        }
    }
    for f in fossils {
        if let Some(parent_h) = f.v.p.first() {
            let before_s = score_by_h.get(parent_h.as_str()).copied().unwrap_or(0.0);
            let after_s = f
                .f
                .as_ref()
                .map(scalar_fitness)
                .or_else(|| score_by_h.get(f.v.h.as_str()).copied())
                .unwrap_or(0.0);
            pairs.push(TrajectoryPair {
                agent_schema: agent_schema.to_string(),
                genome_before: parent_h.clone(),
                diff_op: f
                    .v
                    .o
                    .first()
                    .map(|op| format!("{op:?}").to_ascii_lowercase())
                    .unwrap_or_else(|| "mutate".to_string()),
                genome_after: f.v.h.clone(),
                fitness_delta: after_s - before_s,
                outcome: TrajectoryOutcome::Fossil,
            });
        }
    }

    for pair in &pairs {
        let line = serde_json::to_string(pair).map_err(|e| Fault::new(Code::Io, e.to_string()))?;
        if parlamento_guard::contains_secret_content(&line)
            || parlamento_guard::contains_personal(&line)
            || contains_api_key_pattern(&line)
        {
            return Err(Fault::new(
                Code::Leak,
                json!({ "at": "curate_trajectories", "genome_after": pair.genome_after }),
            ));
        }
    }
    Ok(pairs)
}
