use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::core::chambers::{seated_spec, Chamber};
use crate::core::evals::{
    hash_project, ChamberEval, EvalOutcome, EvalRecord, PromulgatedKind, RuleSignals,
    UsedModel, UserFeedback, UserPreferences, EVAL_SCHEMA_VERSION,
};
use crate::core::workflow::{current_results, digest, status, Receipt};
use crate::output::promulgate::PromulgationReport;
use crate::workspace::project::Session;

pub const EVALS_PATH_ENV: &str = "PARLAMENTO_EVALS_PATH";
pub const PREFERENCES_PATH_ENV: &str = "PARLAMENTO_PREFERENCES_PATH";

pub fn default_evals_path(runs_root: &Path) -> PathBuf {
    if let Ok(raw) = std::env::var(EVALS_PATH_ENV) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    runs_root.join("evals.jsonl")
}

pub fn resolve_evals_path(session_dir: &Path) -> PathBuf {
    default_evals_path(session_dir.parent().unwrap_or(session_dir))
}

pub fn default_preferences_path(runs_root: &Path) -> PathBuf {
    if let Ok(raw) = std::env::var(PREFERENCES_PATH_ENV) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    runs_root.join("preferences.json")
}

pub fn resolve_preferences_path(session_dir: &Path) -> PathBuf {
    default_preferences_path(session_dir.parent().unwrap_or(session_dir))
}

pub fn load_preferences(path: &Path) -> Result<UserPreferences, String> {
    if !path.is_file() {
        return Ok(UserPreferences::empty());
    }
    let content = fs::read_to_string(path).map_err(|error| error.to_string())?;
    let prefs: UserPreferences =
        serde_json::from_str(&content).map_err(|error| error.to_string())?;
    prefs.validate()?;
    Ok(prefs)
}

pub fn utc_timestamp_now() -> String {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    format_unix_utc(seconds)
}

fn format_unix_utc(total_seconds: u64) -> String {
    let secs_of_day = total_seconds % 86_400;
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let second = secs_of_day % 60;
    let (year, month, day) = civil_from_days((total_seconds / 86_400) as i64);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Howard Hinnant's civil_from_days algorithm (UTC, proleptic Gregorian).
pub(crate) fn civil_from_days(days_since_epoch: i64) -> (i64, u64, u64) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if month <= 2 { 1 } else { 0 };
    (year, month, day)
}

pub fn promulgated_kinds(report: &PromulgationReport) -> Vec<PromulgatedKind> {
    let mut kinds = Vec::new();
    for file in &report.files {
        let kind = match file.kind.as_str() {
            "plan" => Some(PromulgatedKind::Plan),
            "adr" => Some(PromulgatedKind::Adr),
            "goals" => Some(PromulgatedKind::Goals),
            "roadmap" => Some(PromulgatedKind::Roadmap),
            _ => None,
        };
        if let Some(kind) = kind {
            if !kinds.contains(&kind) {
                kinds.push(kind);
            }
        }
    }
    kinds
}

pub fn build_eval_record(
    session: &Session,
    receipts: &[Receipt],
    artifact: &str,
    task: &str,
    outcome: EvalOutcome,
    artifacts_promulgated: Vec<PromulgatedKind>,
    feedback: Option<UserFeedback>,
    recorded_at: String,
) -> Result<EvalRecord, String> {
    let current = status(receipts, session.rules.track, artifact, task);
    let latest = current_results(receipts, artifact, task);

    let guard_findings_count = latest
        .get(&Chamber::Guard)
        .map(|receipt| receipt.findings.len())
        .unwrap_or_else(|| {
            receipts
                .iter()
                .rev()
                .find(|receipt| receipt.chamber == Chamber::Guard)
                .map(|receipt| receipt.findings.len())
                .unwrap_or(0)
        });

    let mut chambers = Vec::new();
    for chamber in Chamber::ALL {
        let counters = session.metrics.chambers.get(chamber.as_str());
        let receipt = latest.get(&chamber).or_else(|| {
            receipts
                .iter()
                .rev()
                .find(|item| item.chamber == chamber)
        });
        if counters.is_none() && receipt.is_none() {
            continue;
        }
        let spec = seated_spec(chamber, session.seats.as_ref())?;
        let attempts = counters
            .map(|c| c.attempts)
            .unwrap_or_else(|| {
                receipts
                    .iter()
                    .filter(|item| item.chamber == chamber)
                    .count()
            });
        let parse_failures = counters.map(|c| c.parse_failures).unwrap_or(0);
        let rule_rejections = counters.map(|c| c.rule_rejections).unwrap_or(0);
        let final_verdict = receipt.map(|item| item.verdict.clone());
        let max_risk_score = if chamber == Chamber::Senate {
            receipt.and_then(extract_max_risk_score)
        } else {
            None
        };
        let summary_words = if chamber == Chamber::Guard {
            None
        } else {
            receipt.map(|item| item.summary.split_whitespace().count())
        };

        let used = if chamber == Chamber::Guard {
            UsedModel {
                harness: spec.harness.clone(),
                model: spec.model.clone(),
                family: spec.family.clone(),
                self_reported: false,
                tokens: None,
            }
        } else {
            receipt
                .and_then(|item| item.used.clone())
                .unwrap_or_default()
        };

        chambers.push(ChamberEval {
            chamber,
            harness: spec.harness.clone(),
            model: spec.model.clone(),
            attempts,
            parse_failures,
            rule_rejections,
            final_verdict,
            max_risk_score,
            summary_words,
            used,
        });
    }

    let record = EvalRecord {
        schema_version: EVAL_SCHEMA_VERSION,
        recorded_at,
        session_id: session.id.clone(),
        project_hash: hash_project(&session.project_path),
        task_hash: digest(task),
        track: session.rules.track,
        committee: session.rules.committee,
        outcome,
        rules: RuleSignals {
            debate_rounds_used: current.debate_rounds_used,
            max_debate_rounds: current.max_debate_rounds,
            guillotine_triggered: current.guillotine_triggered,
            positive_silence: current.positive_silence,
            constructive_vote_rejections: session.metrics.constructive_vote_rejections,
            summary_word_limit_rejections: session.metrics.summary_word_limit_rejections,
            guard_findings_count,
        },
        chambers,
        artifacts_promulgated,
        feedback,
    };
    record.validate()?;
    Ok(record)
}

fn extract_max_risk_score(receipt: &Receipt) -> Option<i64> {
    let objections = receipt.payload.get("objections")?.as_array()?;
    let mut max_score = 0i64;
    for obj in objections {
        let p = obj.get("probability").and_then(|v| v.as_i64()).unwrap_or(0);
        let i = obj.get("impact").and_then(|v| v.as_i64()).unwrap_or(0);
        let score = p * i;
        if score > max_score {
            max_score = score;
        }
    }
    Some(max_score)
}

pub fn append_eval_record(path: &Path, record: &EvalRecord) -> Result<(), String> {
    let line = record.to_jsonl_line()?;
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
    }
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|error| error.to_string())?;
    writeln!(file, "{line}").map_err(|error| error.to_string())
}

pub fn read_eval_records(path: &Path) -> Result<Vec<EvalRecord>, String> {
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let content = fs::read_to_string(path).map_err(|error| error.to_string())?;
    let mut records = Vec::new();
    for (index, line) in content.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let record = EvalRecord::from_jsonl_line(trimmed)
            .map_err(|error| format!("Línea {} inválida en evals.jsonl: {error}", index + 1))?;
        records.push(record);
    }
    Ok(records)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_unix_epoch_and_known_date() {
        assert_eq!(format_unix_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_unix_utc(1_795_890_600), "2026-11-28T18:30:00Z");
    }
}
