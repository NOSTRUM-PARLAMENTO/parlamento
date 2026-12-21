use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::core::chambers::{Chamber, Committee, Track};
use crate::core::workflow::digest;

pub const EVAL_SCHEMA_VERSION: u16 = 1;
pub const MAX_FEEDBACK_NOTE_CHARS: usize = 160;
pub const MAX_PREFERENCE_RULES: usize = 15;
pub const MAX_PREFERENCE_RULE_CHARS: usize = 140;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EvalRecord {
    pub schema_version: u16,
    pub recorded_at: String,
    pub session_id: String,
    pub project_hash: String,
    pub task_hash: String,
    pub track: Track,
    pub committee: Committee,
    pub outcome: EvalOutcome,
    pub rules: RuleSignals,
    pub chambers: Vec<ChamberEval>,
    #[serde(default)]
    pub artifacts_promulgated: Vec<PromulgatedKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feedback: Option<UserFeedback>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EvalOutcome {
    Promulgated,
    DryRunOnly,
    BlockedByGuard,
    Aborted,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RuleSignals {
    pub debate_rounds_used: usize,
    pub max_debate_rounds: usize,
    pub guillotine_triggered: bool,
    pub positive_silence: bool,
    pub constructive_vote_rejections: usize,
    pub summary_word_limit_rejections: usize,
    pub guard_findings_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChamberEval {
    pub chamber: Chamber,
    pub harness: String,
    pub model: String,
    pub attempts: usize,
    pub parse_failures: usize,
    pub rule_rejections: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_verdict: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_risk_score: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary_words: Option<usize>,
    #[serde(default)]
    pub used: UsedModel,
}

pub const UNKNOWN_MODEL: &str = "unknown";
pub const MAX_MODEL_NAME_CHARS: usize = 64;
pub const MAX_DECLARED_TOKENS: u64 = 10_000_000;

/// The model that answered. Declared by the client; `ChamberEval::model` is the assigned one.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UsedModel {
    pub harness: String,
    pub model: String,
    pub family: String,
    pub self_reported: bool,
    /// Total tokens (input+output) the client reports for this chamber.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<u64>,
}

impl Default for UsedModel {
    fn default() -> Self {
        Self {
            harness: UNKNOWN_MODEL.into(),
            model: UNKNOWN_MODEL.into(),
            family: UNKNOWN_MODEL.into(),
            self_reported: false,
            tokens: None,
        }
    }
}

impl UsedModel {
    pub fn declared(
        harness: Option<&str>,
        model: Option<&str>,
        family: Option<&str>,
        tokens: Option<u64>,
    ) -> Result<Option<Self>, String> {
        if harness.is_none() && model.is_none() && family.is_none() && tokens.is_none() {
            return Ok(None);
        }
        if let Some(count) = tokens.filter(|count| *count > MAX_DECLARED_TOKENS) {
            return Err(format!(
                "used_tokens supera el máximo de {MAX_DECLARED_TOKENS} ({count})"
            ));
        }
        let field = |name: &str, value: Option<&str>| {
            let value = value.unwrap_or(UNKNOWN_MODEL).trim();
            validate_clean_text(name, value, MAX_MODEL_NAME_CHARS)?;
            Ok::<_, String>(value.to_string())
        };
        Ok(Some(Self {
            harness: field("used_harness", harness)?,
            model: field("used_model", model)?,
            family: field("used_family", family)?,
            self_reported: true,
            tokens,
        }))
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PromulgatedKind {
    Plan,
    Adr,
    Goals,
    Roadmap,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UserFeedback {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rating: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track_fit: Option<TrackFit>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TrackFit {
    TooLight,
    Right,
    TooHeavy,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UserPreferences {
    pub schema_version: u16,
    #[serde(default)]
    pub rules: Vec<PreferenceRule>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PreferenceRule {
    pub id: String,
    pub scope: PreferenceScope,
    pub rule: String,
    pub approved_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum PreferenceScope {
    Global,
    ProjectHash(String),
}

pub fn hash_project(canonical_project_path: &str) -> String {
    digest(canonical_project_path)
}

pub fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

pub fn allows_user_preferences(chamber: Chamber) -> bool {
    matches!(chamber, Chamber::LowerHouse | Chamber::President)
}

fn validate_clean_text(field: &str, text: &str, max_chars: usize) -> Result<(), String> {
    if text.trim().is_empty() {
        return Err(format!("{field} no puede estar vacío"));
    }
    if text.contains('\n') || text.contains('\r') {
        return Err(format!("{field} debe ser una sola línea"));
    }
    let count = text.chars().count();
    if count > max_chars {
        return Err(format!(
            "{field} supera el límite de {max_chars} caracteres ({count})"
        ));
    }
    if parlamento_guard::contains_secret_content(text) {
        return Err(format!("{field} contiene un patrón de secreto"));
    }
    if parlamento_guard::contains_personal(text) {
        return Err(format!("{field} contiene datos personales o ruta de usuario"));
    }
    Ok(())
}

impl UserFeedback {
    pub fn validate(&self) -> Result<(), String> {
        if let Some(rating) = self.rating {
            if !(1..=5).contains(&rating) {
                return Err(format!("rating debe estar entre 1 y 5, recibido: {rating}"));
            }
        }
        if let Some(note) = &self.note {
            validate_clean_text("feedback.note", note, MAX_FEEDBACK_NOTE_CHARS)?;
        }
        Ok(())
    }
}

impl EvalRecord {
    pub fn validate(&self) -> Result<(), String> {
        if self.schema_version != EVAL_SCHEMA_VERSION {
            return Err(format!(
                "schema_version no soportado: {} (esperado {})",
                self.schema_version, EVAL_SCHEMA_VERSION
            ));
        }
        if self.recorded_at.trim().is_empty() {
            return Err("recorded_at no puede estar vacío".into());
        }
        if self.session_id.trim().is_empty() {
            return Err("session_id no puede estar vacío".into());
        }
        if !is_sha256_hex(&self.project_hash) {
            return Err("project_hash debe ser un digest SHA-256 hexadecimal de 64 caracteres".into());
        }
        if !is_sha256_hex(&self.task_hash) {
            return Err("task_hash debe ser un digest SHA-256 hexadecimal de 64 caracteres".into());
        }
        if let Some(feedback) = &self.feedback {
            feedback.validate()?;
        }
        Ok(())
    }

    pub fn to_jsonl_line(&self) -> Result<String, String> {
        self.validate()?;
        serde_json::to_string(self).map_err(|error| error.to_string())
    }

    pub fn from_jsonl_line(line: &str) -> Result<Self, String> {
        let record: Self = serde_json::from_str(line).map_err(|error| error.to_string())?;
        record.validate()?;
        Ok(record)
    }
}

impl UserPreferences {
    pub fn empty() -> Self {
        Self {
            schema_version: EVAL_SCHEMA_VERSION,
            rules: Vec::new(),
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.schema_version != EVAL_SCHEMA_VERSION {
            return Err(format!(
                "schema_version no soportado: {} (esperado {})",
                self.schema_version, EVAL_SCHEMA_VERSION
            ));
        }
        if self.rules.len() > MAX_PREFERENCE_RULES {
            return Err(format!(
                "preferences excede el límite de {MAX_PREFERENCE_RULES} reglas ({})",
                self.rules.len()
            ));
        }
        let mut seen = HashSet::new();
        for rule in &self.rules {
            if rule.id.trim().is_empty() {
                return Err("preference.id no puede estar vacío".into());
            }
            if !seen.insert(rule.id.as_str()) {
                return Err(format!("preference.id duplicado: {}", rule.id));
            }
            if rule.approved_at.trim().is_empty() {
                return Err(format!("preference.approved_at vacío en {}", rule.id));
            }
            if let PreferenceScope::ProjectHash(hash) = &rule.scope {
                if !is_sha256_hex(hash) {
                    return Err(format!(
                        "preference.scope.project_hash inválido en {}",
                        rule.id
                    ));
                }
            }
            validate_clean_text("preference.rule", &rule.rule, MAX_PREFERENCE_RULE_CHARS)?;
        }
        Ok(())
    }

    /// Devuelve solo las reglas aplicables a `chamber` y `project_hash`.
    /// En cumplimiento de ADR-0009, nunca devuelve reglas para `senate`, `budget` ni `guard`.
    pub fn applicable_rules(&self, chamber: Chamber, project_hash: &str) -> Vec<&PreferenceRule> {
        if !allows_user_preferences(chamber) {
            return Vec::new();
        }
        self.rules
            .iter()
            .filter(|rule| match &rule.scope {
                PreferenceScope::Global => true,
                PreferenceScope::ProjectHash(hash) => hash == project_hash,
            })
            .collect()
    }

    pub fn render_for_chamber(&self, chamber: Chamber, project_hash: &str) -> String {
        let applicable = self.applicable_rules(chamber, project_hash);
        if applicable.is_empty() {
            return String::new();
        }
        let mut out = String::from("\n\n## Preferencias aprobadas del usuario\n");
        for item in applicable {
            out.push_str(&format!("- [{}] {}\n", item.id, item.rule));
        }
        out
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct OutcomeSummary {
    pub promulgated: usize,
    pub dry_run_only: usize,
    pub blocked_by_guard: usize,
    pub aborted: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct TrackSummary {
    pub sessions: usize,
    pub guillotine_triggered: usize,
    pub positive_silence: usize,
    pub positive_silence_rate: f64,
    pub too_light_feedback: usize,
    pub right_feedback: usize,
    pub too_heavy_feedback: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RuleReportSummary {
    pub constructive_vote_rejections: usize,
    pub summary_word_limit_rejections: usize,
    pub guillotine_triggered: usize,
    pub positive_silence: usize,
    pub guard_blocked_sessions: usize,
    #[serde(default)]
    pub guard_block_events: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ChamberReportSummary {
    pub chamber: Chamber,
    pub model: String,
    pub sessions: usize,
    pub attempts: usize,
    pub parse_failures: usize,
    pub parse_failure_rate: f64,
    pub rule_rejections: usize,
    pub rule_rejection_rate: f64,
    #[serde(default)]
    pub declared_tokens: u64,
    #[serde(default)]
    pub tokens_reported: usize,
}

/// Tokens declared by the client, summed per session over its chambers.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct TokenReportSummary {
    pub sessions_with_tokens: usize,
    pub total_sessions: usize,
    pub total_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mean_per_session: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub median_per_session: Option<f64>,
}

/// Sum of the tokens declared by the chambers of a record; `None` if none declared.
pub fn session_tokens(record: &EvalRecord) -> Option<u64> {
    record
        .chambers
        .iter()
        .filter_map(|item| item.used.tokens)
        .reduce(|total, count| total.saturating_add(count))
}

fn summarize_tokens(per_session: &mut [u64], total_sessions: usize) -> TokenReportSummary {
    per_session.sort_unstable();
    let total_tokens = per_session.iter().fold(0u64, |acc, n| acc.saturating_add(*n));
    let count = per_session.len();
    let round2 = |value: f64| (value * 100.0).round() / 100.0;
    let median_per_session = match count {
        0 => None,
        n if n % 2 == 1 => Some(per_session[n / 2] as f64),
        n => Some(round2((per_session[n / 2 - 1] as f64 + per_session[n / 2] as f64) / 2.0)),
    };
    TokenReportSummary {
        sessions_with_tokens: count,
        total_sessions,
        total_tokens,
        mean_per_session: (count > 0).then(|| round2(total_tokens as f64 / count as f64)),
        median_per_session,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EvalReport {
    pub total_sessions: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_filter_hash: Option<String>,
    pub outcomes: OutcomeSummary,
    pub tracks: BTreeMap<String, TrackSummary>,
    pub rules: RuleReportSummary,
    pub chambers: Vec<ChamberReportSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub average_rating: Option<f64>,
    #[serde(default)]
    pub tokens: TokenReportSummary,
    pub suggestions: Vec<String>,
}

fn rate(numerator: usize, denominator: usize) -> f64 {
    if denominator == 0 {
        0.0
    } else {
        ((numerator as f64 / denominator as f64) * 10_000.0).round() / 10_000.0
    }
}

pub fn summarize_evals(records: &[EvalRecord], project_hash_filter: Option<&str>) -> EvalReport {
    let filtered = records
        .iter()
        .filter(|record| match project_hash_filter {
            Some(hash) => record.project_hash == hash,
            None => true,
        })
        .collect::<Vec<_>>();

    let mut outcomes = OutcomeSummary::default();
    let mut tracks: BTreeMap<String, TrackSummary> = BTreeMap::new();
    let mut rules = RuleReportSummary::default();
    let mut chamber_acc: BTreeMap<(usize, String), ChamberReportSummary> = BTreeMap::new();
    let mut rating_sum = 0usize;
    let mut rating_count = 0usize;
    let mut tokens_per_session = Vec::new();

    let mut last: BTreeMap<&str, &EvalRecord> = BTreeMap::new();
    let mut feedback: BTreeMap<&str, &UserFeedback> = BTreeMap::new();
    let mut blocked: HashSet<&str> = HashSet::new();
    for record in &filtered {
        let id = record.session_id.as_str();
        last.insert(id, record);
        if let Some(note) = &record.feedback {
            feedback.insert(id, note);
        }
        if record.outcome == EvalOutcome::BlockedByGuard {
            rules.guard_block_events += 1;
            blocked.insert(id);
        }
    }

    for (id, record) in &last {
        match record.outcome {
            EvalOutcome::Promulgated => outcomes.promulgated += 1,
            EvalOutcome::DryRunOnly => outcomes.dry_run_only += 1,
            EvalOutcome::BlockedByGuard => outcomes.blocked_by_guard += 1,
            EvalOutcome::Aborted => outcomes.aborted += 1,
        }

        let track_entry = tracks
            .entry(record.track.as_str().to_string())
            .or_default();
        track_entry.sessions += 1;
        if record.rules.guillotine_triggered {
            track_entry.guillotine_triggered += 1;
            rules.guillotine_triggered += 1;
        }
        if record.rules.positive_silence {
            track_entry.positive_silence += 1;
            rules.positive_silence += 1;
        }

        rules.constructive_vote_rejections += record.rules.constructive_vote_rejections;
        rules.summary_word_limit_rejections += record.rules.summary_word_limit_rejections;
        if record.rules.guard_findings_count > 0 || blocked.contains(id) {
            rules.guard_blocked_sessions += 1;
        }

        if let Some(feedback) = feedback.get(id) {
            if let Some(rating) = feedback.rating {
                rating_sum += usize::from(rating);
                rating_count += 1;
            }
            match feedback.track_fit {
                Some(TrackFit::TooLight) => track_entry.too_light_feedback += 1,
                Some(TrackFit::Right) => track_entry.right_feedback += 1,
                Some(TrackFit::TooHeavy) => track_entry.too_heavy_feedback += 1,
                None => {}
            }
        }

        tokens_per_session.extend(session_tokens(record));
        for item in &record.chambers {
            let order = Chamber::ALL
                .iter()
                .position(|c| *c == item.chamber)
                .unwrap_or(Chamber::ALL.len());
            let key = (order, item.used.model.clone());
            let entry = chamber_acc.entry(key).or_insert_with(|| ChamberReportSummary {
                chamber: item.chamber,
                model: item.used.model.clone(),
                sessions: 0,
                attempts: 0,
                parse_failures: 0,
                parse_failure_rate: 0.0,
                rule_rejections: 0,
                rule_rejection_rate: 0.0,
                declared_tokens: 0,
                tokens_reported: 0,
            });
            if let Some(count) = item.used.tokens {
                entry.declared_tokens = entry.declared_tokens.saturating_add(count);
                entry.tokens_reported += 1;
            }
            entry.sessions += 1;
            entry.attempts += item.attempts;
            entry.parse_failures += item.parse_failures;
            entry.rule_rejections += item.rule_rejections;
        }
    }

    for summary in tracks.values_mut() {
        summary.positive_silence_rate = rate(summary.positive_silence, summary.sessions);
    }

    let chambers = chamber_acc
        .into_values()
        .map(|mut summary| {
            summary.parse_failure_rate = rate(summary.parse_failures, summary.attempts);
            summary.rule_rejection_rate = rate(summary.rule_rejections, summary.attempts);
            summary
        })
        .collect::<Vec<_>>();

    let average_rating = if rating_count == 0 {
        None
    } else {
        Some(((rating_sum as f64 / rating_count as f64) * 100.0).round() / 100.0)
    };

    let mut suggestions = Vec::new();
    for (track_name, summary) in &tracks {
        if track_name != "fast_track"
            && summary.sessions >= 3
            && summary.positive_silence_rate >= 0.70
        {
            suggestions.push(format!(
                "Carril {track_name}: {:.0}% cerró por Silencio Positivo ({}/{}). Considera usar --fast-track en tareas similares.",
                summary.positive_silence_rate * 100.0,
                summary.positive_silence,
                summary.sessions
            ));
        }
        if summary.too_heavy_feedback >= 2
            && summary.too_heavy_feedback > summary.too_light_feedback
        {
            suggestions.push(format!(
                "Carril {track_name}: marcado como demasiado pesado en {} sesiones. Revisa cuándo conviene bajar a un carril más ligero.",
                summary.too_heavy_feedback
            ));
        }
        if summary.too_light_feedback >= 2
            && summary.too_light_feedback > summary.too_heavy_feedback
        {
            suggestions.push(format!(
                "Carril {track_name}: marcado como demasiado ligero en {} sesiones. Considera escalar a --committee o --plenary.",
                summary.too_light_feedback
            ));
        }
    }

    for chamber in &chambers {
        if chamber.attempts >= 3 && chamber.parse_failure_rate >= 0.25 {
            suggestions.push(format!(
                "Cámara {} ({}): {:.0}% de fallos de parseo ({}/{} intentos). Revisa el prompt BAML o el modelo asignado en catalog.json.",
                chamber.chamber.as_str(),
                chamber.model,
                chamber.parse_failure_rate * 100.0,
                chamber.parse_failures,
                chamber.attempts
            ));
        }
    }

    if rules.constructive_vote_rejections >= 2 {
        suggestions.push(format!(
            "Voto Constructivo rechazó {} respuestas del Senado. Refuerza el requisito de constructive_alternative y unblock_criteria.",
            rules.constructive_vote_rejections
        ));
    }
    if rules.summary_word_limit_rejections >= 2 {
        suggestions.push(format!(
            "Guillotina de extensión rechazó {} resúmenes. Revisa el límite de palabras o refuerza el formato compacto.",
            rules.summary_word_limit_rejections
        ));
    }
    if rules.guillotine_triggered >= 2 {
        suggestions.push(format!(
            "La Guillotina de rondas se activó en {} sesiones. Considera dividir tareas amplias antes de iniciar sesión.",
            rules.guillotine_triggered
        ));
    }

    EvalReport {
        total_sessions: last.len(),
        project_filter_hash: project_hash_filter.map(str::to_string),
        outcomes,
        tracks,
        rules,
        chambers,
        average_rating,
        tokens: summarize_tokens(&mut tokens_per_session, last.len()),
        suggestions,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_record() -> EvalRecord {
        EvalRecord {
            schema_version: EVAL_SCHEMA_VERSION,
            recorded_at: "2026-11-28T18:30:00Z".into(),
            session_id: "550e8400-e29b-41d4-a716-446655440000".into(),
            project_hash: hash_project("C:/proyectos/ejemplo"),
            task_hash: digest("Definir pasarela de pagos"),
            track: Track::Committee,
            committee: Committee::Ui,
            outcome: EvalOutcome::Promulgated,
            rules: RuleSignals {
                debate_rounds_used: 1,
                max_debate_rounds: 1,
                guillotine_triggered: false,
                positive_silence: true,
                constructive_vote_rejections: 0,
                summary_word_limit_rejections: 0,
                guard_findings_count: 0,
            },
            chambers: vec![
                ChamberEval {
                    chamber: Chamber::LowerHouse,
                    harness: "claude".into(),
                    model: "Opus 5.5".into(),
                    attempts: 1,
                    parse_failures: 0,
                    rule_rejections: 0,
                    final_verdict: Some("PASS".into()),
                    max_risk_score: None,
                    summary_words: Some(142),
                    used: UsedModel::default(),
                },
                ChamberEval {
                    chamber: Chamber::Senate,
                    harness: "codex".into(),
                    model: "GPT-6 Astra".into(),
                    attempts: 1,
                    parse_failures: 0,
                    rule_rejections: 0,
                    final_verdict: Some("PASS".into()),
                    max_risk_score: Some(6),
                    summary_words: Some(95),
                    used: UsedModel::default(),
                },
            ],
            artifacts_promulgated: vec![PromulgatedKind::Plan],
            feedback: Some(UserFeedback {
                rating: Some(5),
                track_fit: Some(TrackFit::TooHeavy),
                note: Some("En cambios pequeños de UI bastaba fast_track".into()),
            }),
        }
    }

    #[test]
    fn eval_record_roundtrip_jsonl() {
        let record = sample_record();
        let line = record.to_jsonl_line().expect("serialize");
        assert!(!line.contains('\n'));
        let parsed = EvalRecord::from_jsonl_line(&line).expect("deserialize");
        assert_eq!(parsed, record);
    }

    #[test]
    fn eval_record_rejects_raw_project_path_instead_of_hash() {
        let mut record = sample_record();
        record.project_hash = "C:/proyectos/ejemplo".into();
        let error = record.to_jsonl_line().unwrap_err();
        assert!(error.contains("project_hash"));
    }

    #[test]
    fn eval_record_rejects_invalid_rating_and_long_note() {
        let mut record = sample_record();
        record.feedback = Some(UserFeedback {
            rating: Some(6),
            track_fit: None,
            note: None,
        });
        assert!(record.validate().is_err());

        record.feedback = Some(UserFeedback {
            rating: Some(4),
            track_fit: Some(TrackFit::Right),
            note: Some("a".repeat(MAX_FEEDBACK_NOTE_CHARS + 1)),
        });
        assert!(record.validate().is_err());
    }

    #[test]
    fn eval_record_blocks_secrets_and_pii_in_feedback_note() {
        let mut record = sample_record();
        record.feedback = Some(UserFeedback {
            rating: Some(3),
            track_fit: None,
            note: Some(concat!("Usar token gh", "p_1234567890abcdef").into()),
        });
        assert!(record.validate().unwrap_err().contains("secreto"));

        record.feedback = Some(UserFeedback {
            rating: Some(3),
            track_fit: None,
            note: Some(concat!("Revisar ruta /", "home/ejemplo/app").into()),
        });
        assert!(record.validate().unwrap_err().contains("datos personales"));
    }

    #[test]
    fn preferences_enforce_limit_and_anti_sycophancy() {
        let project = hash_project("C:/proyectos/ejemplo");
        let other = hash_project("C:/proyectos/otro");
        let prefs = UserPreferences {
            schema_version: EVAL_SCHEMA_VERSION,
            rules: vec![
                PreferenceRule {
                    id: "local-only".into(),
                    scope: PreferenceScope::Global,
                    rule: "Preferir soluciones locales sin APIs pagas".into(),
                    approved_at: "2026-11-28".into(),
                },
                PreferenceRule {
                    id: "proj-ui".into(),
                    scope: PreferenceScope::ProjectHash(project.clone()),
                    rule: "Mantener cambios de UI en fast_track si son reversibles".into(),
                    approved_at: "2026-11-28".into(),
                },
            ],
        };
        prefs.validate().expect("valid preferences");

        assert_eq!(prefs.applicable_rules(Chamber::LowerHouse, &project).len(), 2);
        assert_eq!(prefs.applicable_rules(Chamber::President, &project).len(), 2);
        assert_eq!(prefs.applicable_rules(Chamber::LowerHouse, &other).len(), 1);
        assert!(prefs.applicable_rules(Chamber::Senate, &project).is_empty());
        assert!(prefs.applicable_rules(Chamber::Budget, &project).is_empty());
        assert!(prefs.applicable_rules(Chamber::Guard, &project).is_empty());
    }

    #[test]
    fn preferences_reject_more_than_max_rules() {
        let rules = (0..=MAX_PREFERENCE_RULES)
            .map(|index| PreferenceRule {
                id: format!("rule-{index}"),
                scope: PreferenceScope::Global,
                rule: "Regla válida de ejemplo".into(),
                approved_at: "2026-11-28".into(),
            })
            .collect();
        let prefs = UserPreferences {
            schema_version: EVAL_SCHEMA_VERSION,
            rules,
        };
        assert!(prefs.validate().unwrap_err().contains("límite"));
    }

    #[test]
    fn summarize_evals_aggregates_rates_filters_project_and_generates_suggestions() {
        let proj_a = hash_project("C:/proyectos/alfa");
        let proj_b = hash_project("C:/proyectos/beta");

        let mut r1 = sample_record();
        r1.project_hash = proj_a.clone();
        r1.rules.positive_silence = true;
        r1.rules.constructive_vote_rejections = 1;
        r1.chambers[0].attempts = 2;
        r1.chambers[0].parse_failures = 1;

        let mut r2 = sample_record();
        r2.session_id = "session-2".into();
        r2.project_hash = proj_a.clone();
        r2.rules.positive_silence = true;
        r2.rules.constructive_vote_rejections = 1;
        r2.chambers[0].attempts = 2;
        r2.chambers[0].parse_failures = 1;

        let mut r3 = sample_record();
        r3.session_id = "session-3".into();
        r3.project_hash = proj_a.clone();
        r3.rules.positive_silence = true;
        r3.feedback = Some(UserFeedback {
            rating: Some(3),
            track_fit: Some(TrackFit::Right),
            note: None,
        });

        let mut r4 = sample_record();
        r4.session_id = "session-4".into();
        r4.project_hash = proj_b.clone();
        r4.track = Track::FastTrack;
        r4.outcome = EvalOutcome::Aborted;
        r4.rules.positive_silence = false;

        let all = vec![r1, r2, r3, r4];
        let global = summarize_evals(&all, None);
        assert_eq!(global.total_sessions, 4);
        assert_eq!(global.outcomes.promulgated, 3);
        assert_eq!(global.outcomes.aborted, 1);

        let filtered = summarize_evals(&all, Some(&proj_a));
        assert_eq!(filtered.total_sessions, 3);
        assert_eq!(filtered.project_filter_hash.as_deref(), Some(proj_a.as_str()));
        assert_eq!(filtered.rules.constructive_vote_rejections, 2);
        assert_eq!(filtered.average_rating, Some(4.33));

        let committee = filtered.tracks.get("committee").expect("committee track");
        assert_eq!(committee.sessions, 3);
        assert_eq!(committee.positive_silence_rate, 1.0);
        assert_eq!(committee.too_heavy_feedback, 2);

        let lh = filtered
            .chambers
            .iter()
            .find(|c| c.chamber == Chamber::LowerHouse)
            .expect("lower house");
        assert_eq!(lh.attempts, 5);
        assert_eq!(lh.parse_failures, 2);
        assert_eq!(lh.parse_failure_rate, 0.4);

        assert!(filtered
            .suggestions
            .iter()
            .any(|s| s.contains("Silencio Positivo")));
        assert!(filtered
            .suggestions
            .iter()
            .any(|s| s.contains("demasiado pesado")));
        assert!(filtered
            .suggestions
            .iter()
            .any(|s| s.contains("fallos de parseo")));
        assert!(filtered
            .suggestions
            .iter()
            .any(|s| s.contains("Voto Constructivo")));
    }

    #[test]
    fn used_model_declared_accepts_tokens_alone_and_rejects_excess() {
        let used = UsedModel::declared(None, None, None, Some(1_200))
            .expect("valid")
            .expect("some");
        assert_eq!(used.model, UNKNOWN_MODEL);
        assert_eq!(used.tokens, Some(1_200));
        assert!(UsedModel::declared(None, None, None, None).unwrap().is_none());
        let error = UsedModel::declared(None, None, None, Some(MAX_DECLARED_TOKENS + 1)).unwrap_err();
        assert!(error.contains("used_tokens"));
    }

    #[test]
    fn summarize_evals_reports_declared_tokens_per_session_and_chamber() {
        let with_tokens = |id: &str, lower: Option<u64>, senate: Option<u64>| {
            let mut record = sample_record();
            record.session_id = id.into();
            record.chambers[0].used.tokens = lower;
            record.chambers[1].used.tokens = senate;
            record
        };
        let records = vec![
            with_tokens("a", Some(1_000), Some(2_000)),
            with_tokens("b", Some(4_000), None),
            with_tokens("c", Some(10_000), Some(10_000)),
            with_tokens("d", None, None),
        ];
        let report = summarize_evals(&records, None);
        assert_eq!(report.tokens.sessions_with_tokens, 3);
        assert_eq!(report.tokens.total_sessions, 4);
        assert_eq!(report.tokens.total_tokens, 27_000);
        assert_eq!(report.tokens.mean_per_session, Some(9_000.0));
        assert_eq!(report.tokens.median_per_session, Some(4_000.0));
        let lh = report
            .chambers
            .iter()
            .find(|c| c.chamber == Chamber::LowerHouse)
            .expect("lower house");
        assert_eq!(lh.declared_tokens, 15_000);
        assert_eq!(lh.tokens_reported, 3);
    }
}
