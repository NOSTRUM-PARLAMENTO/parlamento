use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::budget::Mode;
use crate::fitness::Run;
use crate::genome::Seat;
use crate::perturb::is_adversarial_case_id;
use crate::{Code, Fault, Res};

pub const DEFAULT_MANIFEST: &str = ".parlamento/holdout/manifest.toml";

/// Split assignment for a holdout case (`Plan 028` S0-SEAL).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaseSplit {
    Dev,
    SealedTest,
}

/// Provenance of a holdout case for anti-contamination enforcement (`Plan 028` S0-SEAL).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaseOrigin {
    PublicPostCutoff,
    PublicPreCutoff,
    PrivateLocal,
    Synthetic,
}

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
    /// Partition assignment (`dev` by default; `sealed_test` is isolated from fitness).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub split: Option<CaseSplit>,
    /// Deterministic hash of the source repository for zero-overlap repo grouping (`S0-SEAL`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_repo_hash: Option<String>,
    /// Provenance tag used to enforce post-cutoff or `private_local` on `sealed_test`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<CaseOrigin>,
    /// ISO date (`YYYY-MM-DD`) of the underlying event for post-cutoff verification.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_date: Option<String>,
    /// Expected verdict (`PASS`, `CHANGES_REQUESTED`, `BLOCKED`) for non-PASS balance (`S2-ADR`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_verdict: Option<String>,
}

/// Summary of `Plan 028` `P1-DK11` static dataset readiness (`>= 30` real cases, `>= 30%` non-PASS,
/// `>= 10` distinct repos in `sealed_test`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Dk11Summary {
    pub real_behavioral_cases: usize,
    pub non_pass_cases: usize,
    pub non_pass_ratio: f64,
    pub sealed_test_repos: usize,
    pub meets_dk11_static: bool,
}

/// Operational revert filter (`Plan 028` S1-ORACLE): excludes CI, dependency bumps, lockfile,
/// formatting, and release-chore reverts so only architectural/multi-module signals enter the oracle.
pub fn is_operational_revert(title: &str) -> bool {
    let lower = title.to_ascii_lowercase();
    const NOISE_MARKERS: &[&str] = &[
        "dependabot",
        "renovate",
        "bump ",
        "lockfile",
        "cargo.lock",
        "package-lock",
        "ci:",
        "ci(",
        "github actions",
        "workflow",
        "release v",
        "chore(release)",
        "chore(deps)",
        "formatting",
        "rustfmt",
    ];
    NOISE_MARKERS.iter().any(|m| lower.contains(m))
}

impl HoldoutCase {
    pub fn effective_split(&self) -> CaseSplit {
        self.split.unwrap_or(CaseSplit::Dev)
    }

    pub fn is_sealed(&self) -> bool {
        self.effective_split() == CaseSplit::SealedTest
    }

    /// Returns `source_repo_hash` when set, or a deterministic fallback to `case.id`
    /// for legacy manifest entries prior to full repo-hash migration.
    pub fn effective_repo_hash(&self) -> &str {
        self.source_repo_hash
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(self.id.as_str())
    }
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
    /// Optional ISO cutoff date (`YYYY-MM-DD`); `public_post_cutoff` cases in `sealed_test`
    /// must have `event_date > cutoff_date`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cutoff_date: Option<String>,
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
        manifest.validate_splits()?;
        Ok(manifest)
    }

    /// Enforces `Plan 028` `S0-SEAL`:
    /// 1. `repos(dev) ∩ repos(sealed_test) == ∅` (grouped by `source_repo_hash`).
    /// 2. `sealed_test` only admits `private_local` or verifiable `public_post_cutoff`
    ///    (never `synthetic` or `public_pre_cutoff`).
    pub fn validate_splits(&self) -> Res<()> {
        let mut dev_repos: BTreeSet<&str> = BTreeSet::new();
        let mut sealed_repos: BTreeSet<&str> = BTreeSet::new();

        for c in &self.cases {
            let repo = c.effective_repo_hash();
            match c.effective_split() {
                CaseSplit::Dev => {
                    dev_repos.insert(repo);
                }
                CaseSplit::SealedTest => {
                    match c.origin {
                        Some(CaseOrigin::PrivateLocal) => {}
                        Some(CaseOrigin::PublicPostCutoff) => {
                            let Some(ev) = c
                                .event_date
                                .as_deref()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                            else {
                                return Err(Fault::new(
                                    Code::Case,
                                    json!({
                                        "case": c.id,
                                        "reason": "sealed_test_missing_event_date"
                                    }),
                                ));
                            };
                            if let Some(cutoff) = self
                                .cutoff_date
                                .as_deref()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                            {
                                if ev <= cutoff {
                                    return Err(Fault::new(
                                        Code::Case,
                                        json!({
                                            "case": c.id,
                                            "event_date": ev,
                                            "cutoff_date": cutoff,
                                            "reason": "sealed_test_not_post_cutoff"
                                        }),
                                    ));
                                }
                            }
                        }
                        Some(CaseOrigin::Synthetic) => {
                            return Err(Fault::new(
                                Code::Case,
                                json!({
                                    "case": c.id,
                                    "reason": "synthetic_forbidden_in_sealed_test"
                                }),
                            ));
                        }
                        Some(CaseOrigin::PublicPreCutoff) | None => {
                            return Err(Fault::new(
                                Code::Case,
                                json!({
                                    "case": c.id,
                                    "reason": "sealed_test_requires_post_cutoff_or_private_local"
                                }),
                            ));
                        }
                    }
                    sealed_repos.insert(repo);
                }
            }
        }

        if let Some(overlap) = dev_repos.intersection(&sealed_repos).next() {
            return Err(Fault::new(
                Code::Leak,
                json!({
                    "at": "holdout.split_overlap",
                    "source_repo_hash": overlap
                }),
            ));
        }
        Ok(())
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

    pub fn is_sealed_case(&self, id: &str) -> bool {
        self.cases
            .iter()
            .any(|c| c.id == id && c.is_sealed())
    }

    pub fn cases_by_mode(&self, mode: Mode) -> Vec<&HoldoutCase> {
        self.cases.iter().filter(|c| c.mode == mode).collect()
    }

    /// Returns only `dev` cases for `mode`, excluding `sealed_test` (`S0-SEAL`).
    pub fn dev_cases(&self, mode: Mode) -> Vec<&HoldoutCase> {
        self.cases
            .iter()
            .filter(|c| c.mode == mode && !c.is_sealed())
            .collect()
    }

    /// Returns only `sealed_test` cases for `mode` (`S0-SEAL`).
    pub fn sealed_test_cases(&self, mode: Mode) -> Vec<&HoldoutCase> {
        self.cases
            .iter()
            .filter(|c| c.mode == mode && c.is_sealed())
            .collect()
    }

    /// Deterministic repo-grouped rotating folds `(dev_train, dev_val)` over `dev` cases (`S0-SEAL`).
    /// All cases sharing a `source_repo_hash` stay in the same fold so no repo leaks between train and val.
    pub fn rotating_dev_fold(
        &self,
        mode: Mode,
        k_folds: usize,
        fold_idx: usize,
    ) -> Res<(Vec<&HoldoutCase>, Vec<&HoldoutCase>)> {
        if k_folds < 2 {
            return Err(Fault::new(
                Code::Input,
                json!({ "at": "rotating_dev_fold", "k_folds": k_folds }),
            ));
        }
        let dev = self.dev_cases(mode);
        let repos: Vec<&str> = dev
            .iter()
            .map(|c| c.effective_repo_hash())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if repos.len() < k_folds {
            return Err(Fault::new(
                Code::Case,
                json!({
                    "at": "rotating_dev_fold",
                    "repos": repos.len(),
                    "k_folds": k_folds
                }),
            ));
        }
        let target_fold = fold_idx % k_folds;
        let val_repos: BTreeSet<&str> = repos
            .into_iter()
            .enumerate()
            .filter(|(idx, _)| idx % k_folds == target_fold)
            .map(|(_, repo)| repo)
            .collect();

        let mut train = Vec::new();
        let mut val = Vec::new();
        for c in dev {
            if val_repos.contains(c.effective_repo_hash()) {
                val.push(c);
            } else {
                train.push(c);
            }
        }
        Ok((train, val))
    }

    pub fn seed_k5_cases(&self) -> Vec<&HoldoutCase> {
        self.cases
            .iter()
            .filter(|c| c.mode == Mode::Behavioral && c.seed_k5 && !c.is_sealed())
            .collect()
    }

    /// Evaluates static `P1-DK11` balance (`>= 30` real non-synthetic behavioral cases, `>= 30%`
    /// non-PASS verdict share, and `>= 10` distinct repos in `sealed_test`).
    pub fn dk11_summary(&self) -> Dk11Summary {
        let mut real_behavioral_cases = 0usize;
        let mut non_pass_cases = 0usize;
        let mut sealed_repos: BTreeSet<&str> = BTreeSet::new();
        for c in &self.cases {
            if c.mode == Mode::Behavioral
                && c.origin != Some(CaseOrigin::Synthetic)
                && !is_adversarial_case_id(&c.id)
            {
                real_behavioral_cases += 1;
                if c.expected_verdict
                    .as_deref()
                    .is_some_and(|v| !v.eq_ignore_ascii_case("PASS"))
                {
                    non_pass_cases += 1;
                }
                if c.is_sealed() {
                    sealed_repos.insert(c.effective_repo_hash());
                }
            }
        }
        let non_pass_ratio = if real_behavioral_cases == 0 {
            0.0
        } else {
            non_pass_cases as f64 / real_behavioral_cases as f64
        };
        let sealed_test_repos = sealed_repos.len();
        let meets_dk11_static =
            real_behavioral_cases >= 30 && non_pass_ratio >= 0.30 && sealed_test_repos >= 10;
        Dk11Summary {
            real_behavioral_cases,
            non_pass_cases,
            non_pass_ratio,
            sealed_test_repos,
            meets_dk11_static,
        }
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
