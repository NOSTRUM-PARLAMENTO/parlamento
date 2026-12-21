//! Opt-in local telemetry (Go telemetry model).
//!
//! - Off by default: nothing is counted until `parlamento telemetry on`.
//! - Nothing leaves the machine: there is no network code; `export` only writes a file
//!   the user may decide to share.
//! - Only fixed whitelisted counters: no prompts, paths, repo names, project or task
//!   hashes, code, user names or stable identifiers. `install_id` rotates every week.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::core::chambers::Chamber;
use crate::core::evals::{session_tokens, EvalOutcome, EvalRecord, UNKNOWN_MODEL};
use crate::workspace::evals_store::{civil_from_days, utc_timestamp_now};

pub const TELEMETRY_DIR_ENV: &str = "PARLAMENTO_TELEMETRY_DIR";
const SCHEMA_VERSION: u16 = 1;
const EPSILON: f64 = 1.0;
const CONSENT_FILE: &str = "consent.json";
const OUTBOX_DIR: &str = "outbox";

pub const ALLOWED_KEYS: &[&str] = &[
    "sessions",
    "track.fast_track",
    "track.committee",
    "track.urgent",
    "track.plenary_colosseum",
    "outcome.promulgated",
    "outcome.dry_run_only",
    "outcome.blocked_by_guard",
    "outcome.aborted",
    "guard.findings_any",
    "rules.guillotine",
    "rules.positive_silence",
    "rules.constructive_vote_rejections",
    "rules.summary_word_limit_rejections",
    "chamber.parse_failures",
    "debate.rounds.0",
    "debate.rounds.1",
    "debate.rounds.2",
    "debate.rounds.3plus",
    "family.anthropic",
    "family.google",
    "family.openai",
    "family.xai",
    "family.other",
    "family.unknown",
    "tokens.session.unknown",
    "tokens.session.lt5k",
    "tokens.session.5k_20k",
    "tokens.session.20k_50k",
    "tokens.session.50k_100k",
    "tokens.session.gt100k",
    "feedback.useful",
    "feedback.not_useful",
];

#[derive(Debug, Serialize, Deserialize)]
struct Consent {
    schema_version: u16,
    enabled: bool,
    since: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct WeeklyCounters {
    schema_version: u16,
    week: String,
    install_id: String,
    counters: BTreeMap<String, u64>,
}

#[derive(Debug, Serialize)]
struct ExportPayload<'a> {
    schema_version: u16,
    parlamento_version: &'static str,
    week: &'a str,
    install_id: &'a str,
    counters: BTreeMap<String, u64>,
}

pub fn telemetry_dir() -> Result<PathBuf, String> {
    let env = |name: &str| {
        std::env::var(name)
            .ok()
            .map(|raw| raw.trim().to_string())
            .filter(|raw| !raw.is_empty())
            .map(PathBuf::from)
    };
    let dir = if let Some(dir) = env(TELEMETRY_DIR_ENV) {
        dir
    } else if cfg!(windows) {
        env("APPDATA")
            .ok_or("No se encontró %APPDATA% para la telemetría")?
            .join("parlamento")
            .join("telemetry")
    } else {
        env("XDG_CONFIG_HOME")
            .or_else(|| env("HOME").map(|home| home.join(".config")))
            .ok_or("No se encontró $XDG_CONFIG_HOME ni $HOME para la telemetría")?
            .join("parlamento")
            .join("telemetry")
    };
    if dir.ancestors().any(|ancestor| ancestor.join(".git").exists()) {
        return Err(format!(
            "El directorio de telemetría no puede estar dentro de un repositorio: {}",
            dir.display()
        ));
    }
    Ok(dir)
}

/// Counts one eval record if the user opted in. Errors are ignored on purpose.
pub fn record_session(record: &EvalRecord) {
    if let Ok(dir) = telemetry_dir() {
        let _ = record_session_in(&dir, record, &current_week());
    }
}

fn record_session_in(dir: &Path, record: &EvalRecord, week: &str) -> Result<(), String> {
    if !is_enabled(dir) {
        return Ok(());
    }
    let mut weekly = load_or_new_week(dir, week)?;
    tally(&mut weekly.counters, record);
    save_json(&counters_path(dir, week), &weekly)
}

fn tally(counters: &mut BTreeMap<String, u64>, record: &EvalRecord) {
    let mut bump = |key: &str, amount: u64| bump(counters, key, amount);
    bump("sessions", 1);
    bump(&format!("track.{}", record.track.as_str()), 1);
    let outcome = match record.outcome {
        EvalOutcome::Promulgated => "promulgated",
        EvalOutcome::DryRunOnly => "dry_run_only",
        EvalOutcome::BlockedByGuard => "blocked_by_guard",
        EvalOutcome::Aborted => "aborted",
    };
    bump(&format!("outcome.{outcome}"), 1);
    let rules = &record.rules;
    if rules.guard_findings_count > 0 || record.outcome == EvalOutcome::BlockedByGuard {
        bump("guard.findings_any", 1);
    }
    if rules.guillotine_triggered {
        bump("rules.guillotine", 1);
    }
    if rules.positive_silence {
        bump("rules.positive_silence", 1);
    }
    bump("rules.constructive_vote_rejections", rules.constructive_vote_rejections as u64);
    bump("rules.summary_word_limit_rejections", rules.summary_word_limit_rejections as u64);
    let parse_failures = record.chambers.iter().map(|c| c.parse_failures as u64).sum();
    bump("chamber.parse_failures", parse_failures);
    let rounds = match rules.debate_rounds_used {
        0 => "0",
        1 => "1",
        2 => "2",
        _ => "3plus",
    };
    bump(&format!("debate.rounds.{rounds}"), 1);
    for item in record.chambers.iter().filter(|c| c.chamber != Chamber::Guard) {
        bump(&format!("family.{}", family_bucket(&item.used.family)), 1);
    }
    bump(&format!("tokens.session.{}", tokens_bucket(session_tokens(record))), 1);
    match record.feedback.as_ref().and_then(|f| f.rating) {
        Some(4..=5) => bump("feedback.useful", 1),
        Some(1..=2) => bump("feedback.not_useful", 1),
        _ => {}
    }
}

fn bump(counters: &mut BTreeMap<String, u64>, key: &str, amount: u64) {
    if amount == 0 || !ALLOWED_KEYS.contains(&key) {
        return;
    }
    let slot = counters.entry(key.to_string()).or_insert(0);
    *slot = slot.saturating_add(amount);
}

fn family_bucket(family: &str) -> &'static str {
    match family.trim().to_lowercase().as_str() {
        "anthropic" => "anthropic",
        "google" => "google",
        "openai" => "openai",
        "xai" => "xai",
        "" | UNKNOWN_MODEL => "unknown",
        _ => "other",
    }
}

fn tokens_bucket(tokens: Option<u64>) -> &'static str {
    match tokens {
        None => "unknown",
        Some(n) if n < 5_000 => "lt5k",
        Some(n) if n < 20_000 => "5k_20k",
        Some(n) if n < 50_000 => "20k_50k",
        Some(n) if n <= 100_000 => "50k_100k",
        Some(_) => "gt100k",
    }
}

/// ISO 8601 week (`YYYY-Www`) of a day counted from the Unix epoch.
fn iso_week(days_since_epoch: i64) -> String {
    let weekday = (days_since_epoch + 3).rem_euclid(7);
    let thursday = days_since_epoch - weekday + 3;
    let (year, _, _) = civil_from_days(thursday);
    let week = (thursday - jan1_days(year)) / 7 + 1;
    format!("{year:04}-W{week:02}")
}

fn jan1_days(year: i64) -> i64 {
    let y = year - 1;
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + 306 - 719_468
}

fn current_week() -> String {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    iso_week((seconds / 86_400) as i64)
}

fn counters_path(dir: &Path, week: &str) -> PathBuf {
    dir.join(format!("counters-{week}.json"))
}

fn read_consent(dir: &Path) -> Option<Consent> {
    let raw = fs::read_to_string(dir.join(CONSENT_FILE)).ok()?;
    serde_json::from_str(&raw).ok()
}

fn is_enabled(dir: &Path) -> bool {
    read_consent(dir).is_some_and(|consent| consent.enabled)
}

fn load_week(dir: &Path, week: &str) -> Result<Option<WeeklyCounters>, String> {
    let path = counters_path(dir, week);
    if !path.is_file() {
        return Ok(None);
    }
    let raw = fs::read_to_string(&path).map_err(|error| error.to_string())?;
    let mut weekly: WeeklyCounters =
        serde_json::from_str(&raw).map_err(|error| format!("{}: {error}", path.display()))?;
    weekly.counters.retain(|key, _| ALLOWED_KEYS.contains(&key.as_str()));
    Ok(Some(weekly))
}

fn load_or_new_week(dir: &Path, week: &str) -> Result<WeeklyCounters, String> {
    Ok(load_week(dir, week)?.unwrap_or_else(|| WeeklyCounters {
        schema_version: SCHEMA_VERSION,
        week: week.to_string(),
        install_id: uuid::Uuid::new_v4().to_string(),
        counters: BTreeMap::new(),
    }))
}

fn save_json<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let text = serde_json::to_string_pretty(value).map_err(|error| error.to_string())?;
    fs::write(path, text + "\n").map_err(|error| error.to_string())
}

/// Uniform in (0, 1] from the low 53 bits of the source.
fn uniform(next: &mut impl FnMut() -> u64) -> f64 {
    const MASK: u64 = (1 << 53) - 1;
    ((next() & MASK) as f64 + 1.0) / (MASK as f64 + 1.0)
}

/// Geometric with P(k) = (1-p) p^k and p = exp(-EPSILON).
fn geometric(next: &mut impl FnMut() -> u64) -> i64 {
    (uniform(next).ln() / -EPSILON).floor() as i64
}

fn two_sided_geometric(next: &mut impl FnMut() -> u64) -> i64 {
    geometric(next) - geometric(next)
}

/// Local differential privacy over every whitelisted key, including the zeros.
fn noisy_counters(
    counters: &BTreeMap<String, u64>,
    next: &mut impl FnMut() -> u64,
) -> BTreeMap<String, u64> {
    ALLOWED_KEYS
        .iter()
        .map(|key| {
            let value = counters.get(*key).copied().unwrap_or(0);
            let noisy = i64::try_from(value)
                .unwrap_or(i64::MAX)
                .saturating_add(two_sided_geometric(next))
                .max(0);
            (key.to_string(), noisy as u64)
        })
        .collect()
}

/// Randomness from the OS: `Uuid::new_v4` draws from the operating system RNG.
/// Bytes 9..16 avoid the fixed version and variant bits.
fn os_random() -> u64 {
    let bytes = uuid::Uuid::new_v4().into_bytes();
    let mut buffer = [0u8; 8];
    buffer[1..].copy_from_slice(&bytes[9..16]);
    u64::from_be_bytes(buffer)
}

fn export_payload<'a>(
    weekly: &'a WeeklyCounters,
    next: &mut impl FnMut() -> u64,
) -> ExportPayload<'a> {
    ExportPayload {
        schema_version: SCHEMA_VERSION,
        parlamento_version: env!("CARGO_PKG_VERSION"),
        week: &weekly.week,
        install_id: &weekly.install_id,
        counters: noisy_counters(&weekly.counters, next),
    }
}

const COUNTED: &str = "Se cuenta (por semana ISO, solo en este equipo): sesiones, carril, resultado, \
si el guardia halló algo, reglas activadas (guillotina, silencio positivo, voto constructivo, \
límite de palabras), fallos de parseo, rondas de debate, familia del modelo por cámara, \
tramo de tokens por sesión y valoración útil/no útil.";
const NOT_COUNTED: &str = "No se guarda: prompts, respuestas, código, rutas, nombres de repositorio, \
hashes de proyecto o tarea, id de sesión, usuario ni ningún identificador estable. \
Nada sale del equipo: no hay envío por red.";

pub fn status(dir: &Path) -> String {
    let state = match read_consent(dir) {
        Some(consent) if consent.enabled => format!("activada desde {}", consent.since),
        Some(consent) => format!("desactivada desde {}", consent.since),
        None => "desactivada (por defecto)".to_string(),
    };
    format!(
        "Telemetría: {state}\nDirectorio: {}\nSemana actual: {}\nNada sale del equipo: `export` solo escribe un archivo local.",
        dir.display(),
        current_week()
    )
}

pub fn set_enabled(dir: &Path, enabled: bool) -> Result<String, String> {
    let consent = Consent {
        schema_version: SCHEMA_VERSION,
        enabled,
        since: utc_timestamp_now().get(..10).unwrap_or_default().to_string(),
    };
    save_json(&dir.join(CONSENT_FILE), &consent)?;
    Ok(if enabled {
        format!("Telemetría activada en {}.\n{COUNTED}\n{NOT_COUNTED}", dir.display())
    } else {
        "Telemetría desactivada. Los contadores existentes se conservan; usa `parlamento telemetry purge` para borrarlos.".to_string()
    })
}

pub fn show(dir: &Path) -> Result<String, String> {
    let week = current_week();
    let path = counters_path(dir, &week);
    if !path.is_file() {
        return Ok(format!("Sin contadores para la semana {week}."));
    }
    fs::read_to_string(&path).map_err(|error| error.to_string())
}

pub fn export(dir: &Path) -> Result<String, String> {
    let week = current_week();
    let weekly = match load_week(dir, &week)? {
        Some(weekly) => weekly,
        None if is_enabled(dir) => {
            let weekly = load_or_new_week(dir, &week)?;
            save_json(&counters_path(dir, &week), &weekly)?;
            weekly
        }
        None => {
            return Err(format!(
                "Telemetría desactivada y sin contadores para la semana {week}."
            ))
        }
    };
    let payload = export_payload(&weekly, &mut os_random);
    let path = dir.join(OUTBOX_DIR).join(format!("{week}.json"));
    save_json(&path, &payload)?;
    let text = serde_json::to_string_pretty(&payload).map_err(|error| error.to_string())?;
    Ok(format!(
        "{text}\nArchivo: {}\nNo se envió nada. Los contadores llevan ruido de privacidad diferencial (epsilon = {EPSILON}). Compártelo solo si quieres.",
        path.display()
    ))
}

pub fn purge(dir: &Path) -> Result<String, String> {
    let mut removed = 0usize;
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with("counters-") && name.ends_with(".json") {
                fs::remove_file(entry.path()).map_err(|error| error.to_string())?;
                removed += 1;
            }
        }
    }
    let outbox = dir.join(OUTBOX_DIR);
    if outbox.is_dir() {
        removed += fs::read_dir(&outbox).map(|entries| entries.count()).unwrap_or(0);
        fs::remove_dir_all(&outbox).map_err(|error| error.to_string())?;
    }
    Ok(format!(
        "Borrados {removed} archivos de contadores y exportaciones en {}. El consentimiento no cambia.",
        dir.display()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::chambers::{Committee, Track};
    use crate::core::evals::{
        hash_project, ChamberEval, RuleSignals, UsedModel, UserFeedback, EVAL_SCHEMA_VERSION,
    };
    use crate::core::workflow::digest;

    fn temp_dir(prefix: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "{prefix}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    fn chamber(chamber: Chamber, family: &str, tokens: Option<u64>) -> ChamberEval {
        ChamberEval {
            chamber,
            harness: "claude".into(),
            model: "modelo".into(),
            attempts: 1,
            parse_failures: 1,
            rule_rejections: 0,
            final_verdict: Some("PASS".into()),
            max_risk_score: None,
            summary_words: None,
            used: UsedModel {
                family: family.into(),
                tokens,
                ..UsedModel::default()
            },
        }
    }

    fn record() -> EvalRecord {
        EvalRecord {
            schema_version: EVAL_SCHEMA_VERSION,
            recorded_at: "2026-12-16T10:00:00Z".into(),
            session_id: "550e8400-e29b-41d4-a716-446655440000".into(),
            project_hash: hash_project("C:/proyectos/ejemplo"),
            task_hash: digest("Tarea de ejemplo"),
            track: Track::Committee,
            committee: Committee::Tech,
            outcome: EvalOutcome::Promulgated,
            rules: RuleSignals {
                debate_rounds_used: 4,
                positive_silence: true,
                constructive_vote_rejections: 2,
                ..RuleSignals::default()
            },
            chambers: vec![
                chamber(Chamber::LowerHouse, "Anthropic", Some(3_000)),
                chamber(Chamber::Senate, "Google", Some(4_000)),
                chamber(Chamber::Guard, "Anthropic", None),
            ],
            artifacts_promulgated: Vec::new(),
            feedback: Some(UserFeedback {
                rating: Some(5),
                track_fit: None,
                note: None,
            }),
        }
    }

    fn enable(dir: &Path) {
        set_enabled(dir, true).expect("enable");
    }

    #[test]
    fn whitelist_ignores_unknown_keys() {
        let mut counters = BTreeMap::new();
        bump(&mut counters, "sessions", 1);
        bump(&mut counters, "task_hash.abc", 1);
        bump(&mut counters, "family.mistral", 1);
        assert_eq!(counters.len(), 1);
        assert_eq!(counters.get("sessions"), Some(&1));

        let dir = temp_dir("parlamento-telemetry-whitelist");
        let weekly = WeeklyCounters {
            schema_version: SCHEMA_VERSION,
            week: "2026-W51".into(),
            install_id: "id".into(),
            counters: BTreeMap::from([("sessions".into(), 2), ("project_hash".into(), 9)]),
        };
        save_json(&counters_path(&dir, "2026-W51"), &weekly).expect("save");
        let loaded = load_week(&dir, "2026-W51").expect("load").expect("some");
        assert_eq!(loaded.counters.keys().collect::<Vec<_>>(), vec!["sessions"]);
    }

    #[test]
    fn tally_produces_only_whitelisted_keys() {
        let mut counters = BTreeMap::new();
        tally(&mut counters, &record());
        assert!(counters.keys().all(|key| ALLOWED_KEYS.contains(&key.as_str())));
        assert_eq!(counters.get("track.committee"), Some(&1));
        assert_eq!(counters.get("debate.rounds.3plus"), Some(&1));
        assert_eq!(counters.get("family.anthropic"), Some(&1));
        assert_eq!(counters.get("family.google"), Some(&1));
        assert_eq!(counters.get("chamber.parse_failures"), Some(&3));
        assert_eq!(counters.get("rules.constructive_vote_rejections"), Some(&2));
        assert_eq!(counters.get("tokens.session.5k_20k"), Some(&1));
        assert_eq!(counters.get("feedback.useful"), Some(&1));
    }

    #[test]
    fn record_session_without_consent_creates_no_files() {
        let dir = temp_dir("parlamento-telemetry-off");
        record_session_in(&dir, &record(), "2026-W51").expect("noop");
        assert_eq!(fs::read_dir(&dir).expect("read").count(), 0);

        set_enabled(&dir, false).expect("disable");
        record_session_in(&dir, &record(), "2026-W51").expect("noop");
        assert!(!counters_path(&dir, "2026-W51").exists());

        enable(&dir);
        record_session_in(&dir, &record(), "2026-W51").expect("record");
        assert!(counters_path(&dir, "2026-W51").is_file());
    }

    #[test]
    fn tokens_buckets() {
        assert_eq!(tokens_bucket(None), "unknown");
        assert_eq!(tokens_bucket(Some(0)), "lt5k");
        assert_eq!(tokens_bucket(Some(4_999)), "lt5k");
        assert_eq!(tokens_bucket(Some(5_000)), "5k_20k");
        assert_eq!(tokens_bucket(Some(20_000)), "20k_50k");
        assert_eq!(tokens_bucket(Some(50_000)), "50k_100k");
        assert_eq!(tokens_bucket(Some(100_000)), "50k_100k");
        assert_eq!(tokens_bucket(Some(100_001)), "gt100k");

        let mut without = record();
        for item in &mut without.chambers {
            item.used.tokens = None;
        }
        let mut counters = BTreeMap::new();
        tally(&mut counters, &without);
        assert_eq!(counters.get("tokens.session.unknown"), Some(&1));
    }

    #[test]
    fn export_payload_has_no_project_task_or_session_identifiers() {
        let dir = temp_dir("parlamento-telemetry-export");
        enable(&dir);
        let sample = record();
        record_session_in(&dir, &sample, "2026-W51").expect("record");
        let weekly = load_week(&dir, "2026-W51").expect("load").expect("some");
        let payload = export_payload(&weekly, &mut || u64::MAX);
        let json = serde_json::to_string(&payload).expect("json");
        for forbidden in [
            "task_hash",
            "project_hash",
            "session_id",
            sample.task_hash.as_str(),
            sample.project_hash.as_str(),
            sample.session_id.as_str(),
        ] {
            assert!(!json.contains(forbidden), "{forbidden} en el payload");
        }
        assert_eq!(payload.counters.len(), ALLOWED_KEYS.len());
    }

    #[test]
    fn noise_is_deterministic_with_injected_source() {
        let counters = BTreeMap::from([("sessions".to_string(), 7u64)]);
        let exact = noisy_counters(&counters, &mut || u64::MAX);
        assert_eq!(exact.get("sessions"), Some(&7));
        assert_eq!(exact.get("family.xai"), Some(&0));

        let lcg = |seed: u64| {
            let mut state = seed;
            move || {
                state = state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                state >> 11
            }
        };
        let first = noisy_counters(&counters, &mut lcg(42));
        let second = noisy_counters(&counters, &mut lcg(42));
        assert_eq!(first, second);
        assert_ne!(first, exact);
    }

    #[test]
    fn iso_week_matches_known_dates() {
        assert_eq!(iso_week(0), "1970-W01");
        assert_eq!(iso_week(18_628), "2020-W53");
        assert_eq!(iso_week(20_087), "2025-W01");
        assert_eq!(iso_week(20_803), "2026-W51");
    }
}
