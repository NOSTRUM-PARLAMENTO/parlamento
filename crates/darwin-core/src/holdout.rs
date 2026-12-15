use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::budget::Mode;
use crate::fitness::Run;
use crate::genome::Seat;
use crate::{Code, Fault, Res};

pub const DEFAULT_MANIFEST: &str = ".parlamento/holdout/manifest.toml";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HoldoutCase {
    pub id: String,
    pub mode: Mode,
    pub task_type: String,
    pub risk: u8,
    #[serde(default)]
    pub seed_k5: bool,
    #[serde(default)]
    pub description: String,
    /// Optional deterministic fixture expectations (`Plan 023` DK-03).
    #[serde(default)]
    pub expected_track: Option<String>,
    #[serde(default)]
    pub max_summary_words: Option<usize>,
    #[serde(default)]
    pub expected_invariants: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FixtureVerdict {
    pub case_id: String,
    pub passed: bool,
    pub guard_clean: bool,
    pub check_ok: bool,
    pub cov: f64,
    pub reasons: Vec<String>,
}

/// Deterministic Rust fixture evaluation (`Plan 023` DK-03): checks `parlamento-guard`,
/// `parlamento check`, optional summary word limit, and invariant coverage at 0 tokens.
pub fn evaluate_deterministic_fixture(
    case: &HoldoutCase,
    artifact: &str,
    check_ok: bool,
) -> FixtureVerdict {
    let mut reasons = Vec::new();
    let guard_clean = !parlamento_guard::contains_secret_content(artifact)
        && !parlamento_guard::contains_personal(artifact);
    if !guard_clean {
        reasons.push("guard_failed".to_string());
    }
    if !check_ok {
        reasons.push("parlamento_check_failed".to_string());
    }
    if let Some(max_words) = case.max_summary_words {
        let count = artifact.split_whitespace().count();
        if count > max_words {
            reasons.push(format!("word_limit_exceeded:{count}>{max_words}"));
        }
    }
    let cov = if case.expected_invariants.is_empty() {
        if check_ok { 1.0 } else { 0.0 }
    } else {
        let lower = artifact.to_ascii_lowercase();
        let hits = case
            .expected_invariants
            .iter()
            .filter(|inv| lower.contains(&inv.to_ascii_lowercase()))
            .count();
        hits as f64 / case.expected_invariants.len() as f64
    };
    if !case.expected_invariants.is_empty() && cov < 1.0 {
        reasons.push(format!("invariants_partial:{cov:.2}"));
    }
    FixtureVerdict {
        case_id: case.id.clone(),
        passed: reasons.is_empty(),
        guard_clean,
        check_ok,
        cov,
        reasons,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HoldoutManifest {
    pub schema_version: u32,
    #[serde(default)]
    pub genome_h: Option<String>,
    #[serde(default)]
    pub canonical_models: BTreeMap<String, String>,
    #[serde(default)]
    pub cases: Vec<HoldoutCase>,
}

impl HoldoutManifest {
    pub fn load(path: &Path) -> Res<Self> {
        let text = fs::read_to_string(path).map_err(|e| Fault::new(Code::Io, e.to_string()))?;
        Self::parse(&text)
    }

    pub fn parse(text: &str) -> Res<Self> {
        if parlamento_guard::contains_secret_content(text)
            || parlamento_guard::contains_personal(text)
        {
            return Err(Fault::new(Code::Leak, json!({ "at": "holdout.manifest" })));
        }
        let manifest: Self = toml::from_str(text)
            .map_err(|e| Fault::new(Code::Input, json!({ "at": "holdout.manifest", "err": e.to_string() })))?;
        if manifest.schema_version == 0 {
            return Err(Fault::new(
                Code::Input,
                json!({ "at": "holdout.schema_version" }),
            ));
        }
        let mut seen = BTreeSet::new();
        for c in &manifest.cases {
            if c.id.trim().is_empty() || !seen.insert(c.id.as_str()) {
                return Err(Fault::new(
                    Code::Case,
                    json!({ "case": c.id, "reason": "empty_or_duplicate" }),
                ));
            }
            if c.risk == 0 || c.risk > 25 {
                return Err(Fault::new(
                    Code::Input,
                    json!({ "case": c.id, "risk": c.risk }),
                ));
            }
        }
        Ok(manifest)
    }

    pub fn validate_case(&self, id: &str, mode: Mode) -> Res<&HoldoutCase> {
        self.cases
            .iter()
            .find(|c| c.id == id && c.mode == mode)
            .ok_or_else(|| {
                Fault::new(
                    Code::Case,
                    json!({ "case": id, "mode": mode, "reason": "unregistered_holdout_case" }),
                )
            })
    }

    pub fn cases_by_mode(&self, mode: Mode) -> Vec<&HoldoutCase> {
        self.cases.iter().filter(|c| c.mode == mode).collect()
    }

    pub fn seed_k5_cases(&self) -> Vec<&HoldoutCase> {
        self.cases
            .iter()
            .filter(|c| c.mode == Mode::Behavioral && c.seed_k5)
            .collect()
    }
}

/// Validates that the `(harness, model, family)` reported on `run` matches the genome's `seats`.
/// When `require_triplet` is true (strict holdout mode for `Mode::Behavioral`), `model` and `family`
/// must be present; otherwise they are validated whenever provided, while `hn` is always checked on
/// behavioral runs.
pub fn validate_drift(
    run: &Run,
    seats: &BTreeMap<String, Seat>,
    require_triplet: bool,
) -> Res<()> {
    let has_metadata = run.model.is_some() || run.family.is_some() || run.seat.is_some();
    if run.m == Mode::Replay && !has_metadata {
        return Ok(());
    }
    if require_triplet && run.m == Mode::Behavioral && (run.model.is_none() || run.family.is_none())
    {
        return Err(Fault::new(
            Code::Drift,
            json!({
                "h": run.h,
                "case": run.case,
                "reason": "missing_model_or_family"
            }),
        ));
    }

    if let Some(seat_name) = &run.seat {
        let Some(expected) = seats.get(seat_name) else {
            return Err(Fault::new(
                Code::Drift,
                json!({
                    "h": run.h,
                    "case": run.case,
                    "seat": seat_name,
                    "reason": "unknown_seat"
                }),
            ));
        };
        if !seat_matches(expected, run) {
            return Err(drift_fault(run, Some(seat_name), Some(expected)));
        }
        return Ok(());
    }

    if has_metadata {
        if !seats.values().any(|expected| seat_matches(expected, run)) {
            return Err(drift_fault(run, None, None));
        }
        return Ok(());
    }

    // Legacy behavioral runs without model/family: harness must still belong to the genome.
    if run.m == Mode::Behavioral && !seats.values().any(|expected| expected.harness == run.hn) {
        return Err(drift_fault(run, None, None));
    }
    Ok(())
}

fn seat_matches(expected: &Seat, run: &Run) -> bool {
    if expected.harness != run.hn {
        return false;
    }
    if let Some(model) = &run.model {
        if expected.model != *model {
            return false;
        }
    }
    if let Some(family) = &run.family {
        if expected.family != *family {
            return false;
        }
    }
    true
}

fn drift_fault(run: &Run, seat: Option<&str>, expected: Option<&Seat>) -> Fault {
    Fault::new(
        Code::Drift,
        json!({
            "h": run.h,
            "case": run.case,
            "seat": seat,
            "got": { "hn": run.hn, "model": run.model, "family": run.family },
            "want": expected,
        }),
    )
}
