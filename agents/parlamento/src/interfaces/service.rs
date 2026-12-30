use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::baml_client::sync_client::B;
use crate::core::chambers::{
    classify_track, seated_spec, Chamber, ChamberSpec, ColosseumSpec, Committee, Track,
};
use crate::core::evals::{
    hash_project, is_sha256_hex, summarize_evals, EvalOutcome, EvalRecord, EvalReport, TrackFit,
    UsedModel, UserFeedback,
};
use crate::core::workflow::{
    accept_budget, accept_lower_house, accept_president, accept_senate, assert_chamber,
    chamber_spec, context, current_results, digest, dissent, grill_required, resolve_choice, latest_decree, missing_brief_parts, BRIEF_PARTS, load_skills, redact_identities, record_guard, status, Receipt,
    Status,
};
use crate::engine::cache::{self, CachedReceipt, PrecedentEntry, ReceiptCacheKey};
use crate::output::promulgate::{promulgate, Deliberation, PromulgationReport};
use crate::output::receipt::{self, DecreeReceipt, ReceiptMode, RECEIPT_KEY_ENV};
use crate::interfaces::agentic;
use crate::security::guard::{self, finding_lines};
use crate::security::injection::{self, Taint};
use crate::workspace::catalog::{self, assigned_names, preamble, protocols_for, select_names};
use crate::workspace::census::{self, Seat, SeatRequest};
use crate::workspace::evals_store::{
    append_eval_record, build_eval_record, default_evals_path, load_preferences,
    promulgated_kinds, read_eval_records, resolve_evals_path, resolve_preferences_path,
    utc_timestamp_now,
};
use crate::workspace::project::{
    canonical_project_path, record_attempt, record_parse_failure, record_rule_rejection,
    save_session, start_session, update_state, Grill, Session, SessionRules,
};

#[derive(Serialize)]
pub struct PrepareOutput {
    pub chamber: ChamberSpec,
    pub track: Track,
    pub committee: Committee,
    pub colosseum: Option<ColosseumSpec>,
    /// Roles de `logic-colosseum` del censo (`colosseum.blue`, `red`, `judge`, `moderator`), solo
    /// en el Senado del Pleno. Sin ellos, el moderador usa `references/models.md`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub colosseum_seats: Option<BTreeMap<String, Seat>>,
    pub debate_rounds_used: usize,
    pub max_debate_rounds: usize,
    pub summary_max_words: usize,
    pub selected_skills: Vec<String>,
    pub unavailable_skills: Vec<String>,
    pub applied_preferences: Vec<String>,
    pub protocols: Vec<crate::workspace::catalog::ProtocolEndpoint>,
    pub artifact_hash: String,
    pub context_hash: String,
    pub prompt_file: Option<String>,
    pub request: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_receipt: Option<CachedReceipt>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub relevant_precedents: Vec<PrecedentEntry>,
    /// Carriles de confianza: `ctl` son instrucciones; `dat`, datos que nunca mandan.
    pub lanes: Vec<Lane>,
    /// Texto de `dat` que intenta dar órdenes a un modelo. Se reporta, no se obedece.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub taint: Vec<Taint>,
}

#[derive(Serialize)]
pub struct Lane {
    pub lane: &'static str,
    pub source: &'static str,
    pub hash: String,
}

#[derive(Serialize)]
pub struct GuardOutput {
    pub publish: bool,
    pub verdict: String,
    pub findings: Vec<String>,
}

#[derive(Serialize)]
pub struct GuardSessionOutput {
    pub verdict: String,
    pub findings: Vec<String>,
    pub status: Status,
}

pub const SESSION_SCAN_ERROR: &str =
    "En una sesión el guardia escanea solo la tarea y el artefacto. Quita el directorio y `publish`.";

pub struct StartOptions {
    pub project: String,
    pub prompt: String,
    pub explicit_track: Option<Track>,
    pub committee: Committee,
    pub high_risk: bool,
    pub reversible: bool,
    pub urgent: bool,
    pub runs_dir: Option<PathBuf>,
}

pub fn parse_track(value: &str) -> Result<Track, String> {
    Track::parse(value.trim()).ok_or_else(|| {
        format!(
            "Carril desconocido: {value} (usa fast_track, committee, urgent o plenary_colosseum)"
        )
    })
}

pub fn parse_track_fit(value: &str) -> Result<TrackFit, String> {
    match value.to_ascii_lowercase().as_str() {
        "too_light" | "too-light" => Ok(TrackFit::TooLight),
        "right" => Ok(TrackFit::Right),
        "too_heavy" | "too-heavy" => Ok(TrackFit::TooHeavy),
        _ => Err(format!(
            "Valor inválido para --track-fit: {value} (usa too_light, right o too_heavy)"
        )),
    }
}

pub fn build_feedback(
    rating: Option<u8>,
    track_fit: Option<TrackFit>,
    note: Option<String>,
) -> Result<Option<UserFeedback>, String> {
    if rating.is_none() && track_fit.is_none() && note.is_none() {
        return Ok(None);
    }
    let feedback = UserFeedback {
        rating,
        track_fit,
        note,
    };
    feedback.validate()?;
    Ok(Some(feedback))
}

pub fn today_utc_date() -> String {
    let now = utc_timestamp_now();
    now.get(..10).unwrap_or("2026-11-28").to_string()
}

pub fn evals_report(
    project: Option<&str>,
    file_override: Option<&Path>,
) -> Result<EvalReport, String> {
    let project_filter = match project {
        Some(value) if is_sha256_hex(value) => Some(value.to_string()),
        Some(value) => {
            let path = Path::new(value);
            if path.exists() {
                Some(hash_project(&canonical_project_path(path)?))
            } else {
                Some(hash_project(value))
            }
        }
        None => None,
    };
    let evals_path = match file_override {
        Some(path) => path.to_path_buf(),
        None => default_evals_path(&Path::new(env!("CARGO_MANIFEST_DIR")).join(".runs")),
    };
    let records = read_eval_records(&evals_path)?;
    Ok(summarize_evals(&records, project_filter.as_deref()))
}

pub fn load_session(session_dir: &Path) -> Result<Session, String> {
    let session_file = session_dir.join("session.json");
    let raw = fs::read_to_string(&session_file).map_err(|error| error.to_string())?;
    serde_json::from_str(&raw).map_err(|error| error.to_string())
}

pub fn start(options: StartOptions) -> Result<Session, String> {
    let classified = classify_track(
        options.reversible,
        options.high_risk,
        options.urgent,
        options.committee,
    );
    let track = match options.explicit_track {
        Some(track) if classified == Track::PlenaryColosseum && track != classified => {
            return Err(format!(
                "Una tarea irreversible o de alto riesgo exige plenary_colosseum, no {}.",
                track.as_str()
            ));
        }
        Some(track) => track,
        None => classified,
    };
    let rules = SessionRules::for_track(track, options.committee);
    let runs = options
        .runs_dir
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join(".runs"));
    let session = start_session(&options.project, &options.prompt, &runs.to_string_lossy(), rules)?;
    let mic = crate::core::workflow::required_chambers(track).first().copied();
    agentic::emit(&session, "start", mic, serde_json::json!({ "track": track.as_str() }));
    Ok(session)
}

pub fn session_status(session: &Session) -> Result<Status, String> {
    let task = fs::read_to_string(&session.task_path).map_err(|error| error.to_string())?;
    let artifact = fs::read_to_string(&session.artifact_path).map_err(|error| error.to_string())?;
    let receipts = load_receipts(&session.artifact_path)?;
    Ok(status(&receipts, session.rules.track, &artifact, &task))
}

/// Fija en la sesión los asientos vigentes del censo más los que el usuario pidió para esta sesión
/// (`seats`: rol o `all` → harness y modelo). Devuelve los avisos de familias, sin bloquear: lo
/// que el usuario pide se usa como lo pide.
pub fn seat_session(
    session: &mut Session,
    overrides: &[(String, SeatRequest)],
) -> Result<Vec<String>, String> {
    let (seats, warnings) = census::session_seats(overrides)?;
    if seats.is_some() {
        session.seats = seats;
        save_session(session)?;
    }
    Ok(warnings)
}

fn colosseum_seats(session: &Session, chamber: Chamber) -> Option<BTreeMap<String, Seat>> {
    if chamber != Chamber::Senate || !session.rules.track.activates_colosseum() {
        return None;
    }
    let seats: BTreeMap<String, Seat> = session
        .seats
        .as_ref()?
        .iter()
        .filter(|(role, _)| census::COLOSSEUM_ROLES.contains(&role.as_str()))
        .map(|(role, seat)| (role.clone(), seat.clone()))
        .collect();
    (!seats.is_empty()).then_some(seats)
}

/// Nombres que un revisor ciego no debe ver: los del catálogo y los de los asientos de la sesión.
fn identity_tokens(session: &Session) -> Result<Vec<String>, String> {
    let mut tokens = catalog::identity_tokens()?;
    if let Some(seats) = &session.seats {
        tokens.extend(
            seats
                .values()
                .flat_map(|seat| [seat.model.clone(), seat.family.clone()]),
        );
        tokens.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        tokens.dedup();
    }
    Ok(tokens)
}

pub fn prepare(
    session: &Session,
    chamber_name: &str,
    skill_names: &[String],
) -> Result<PrepareOutput, String> {
    let selection = (!skill_names.is_empty()).then_some(skill_names);
    prepare_with(session, chamber_name, selection)
}

/// `None` loads the catalog defaults; `Some` loads exactly that list, even when empty, so a Darwin
/// phenotype without skills in a chamber is not silently given the shipped defaults.
pub fn prepare_with(
    session: &Session,
    chamber_name: &str,
    skill_names: Option<&[String]>,
) -> Result<PrepareOutput, String> {
    ensure_open(session)?;
    let chamber = assert_chamber(chamber_name)?;
    if chamber == Chamber::Guard {
        return Err(
            "El guardia no usa un modelo. Ejecuta `parlamento session <carpeta> guard`.".into(),
        );
    }
    let selected = match skill_names {
        None => chamber_spec(chamber)?.skills,
        Some([]) => Vec::new(),
        Some(names) => select_names(chamber.as_str(), names)?,
    };
    let assigned = assigned_names(chamber.as_str())?;
    let unavailable = assigned
        .into_iter()
        .filter(|name| !selected.iter().any(|item| item == name))
        .collect::<Vec<_>>();
    let roots = skill_roots();
    let mut skills = preamble(chamber.as_str())?;
    let loaded = load_skills(&selected, &roots)?;
    if !loaded.is_empty() {
        skills.push_str(&loaded);
    }
    let prefs_path = resolve_preferences_path(Path::new(&session.directory));
    let preferences = load_preferences(&prefs_path)?;
    let project_hash = hash_project(&session.project_path);
    let applied_preferences = preferences
        .applicable_rules(chamber, &project_hash)
        .into_iter()
        .map(|rule| rule.id.clone())
        .collect::<Vec<_>>();
    let prefs_block = preferences.render_for_chamber(chamber, &project_hash);
    if !prefs_block.is_empty() {
        skills.push_str(&prefs_block);
    }

    let task = fs::read_to_string(&session.task_path).map_err(|error| error.to_string())?;
    if chamber == Chamber::LowerHouse && grill_required(session.rules.track) && session.grill.is_none() {
        let missing = missing_brief_parts(&task);
        if !missing.is_empty() {
            return Err(format!(
                "E_GRILL: falta la Audiencia Previa ({}). Llama a parlamento_grill con las respuestas del humano o con skip_reason.",
                missing.join(", ")
            ));
        }
    }
    let artifact = fs::read_to_string(&session.artifact_path).map_err(|error| error.to_string())?;
    let receipts = load_receipts(&session.artifact_path)?;
    let prior = context(chamber, session.rules.track, &artifact, &task, &receipts);
    let previous: Vec<_> = prior.previous.iter().map(Receipt::for_prompt).collect();
    let mut previous_json =
        serde_json::to_string(&previous).map_err(|error| error.to_string())?;
    if chamber != Chamber::LowerHouse && catalog::blind_judge()? {
        previous_json = redact_identities(&previous_json, &identity_tokens(session)?);
    }
    let baml_track = session.rules.track.to_baml();
    let baml_committee = session.rules.committee.to_baml();
    let max_words = session.rules.max_words as i64;
    let artifact_hash = digest(&artifact);

    let request = match chamber {
        Chamber::LowerHouse => B.DraftBill.build_request(
            &baml_track,
            &baml_committee,
            max_words,
            &task,
            &artifact,
            &artifact_hash,
            &prior.hash,
            &previous_json,
            &skills,
        ),
        Chamber::Senate => B.AuditBill.build_request(
            &baml_track,
            &baml_committee,
            max_words,
            &task,
            &artifact,
            &artifact_hash,
            &prior.hash,
            &previous_json,
            &skills,
        ),
        Chamber::Budget => B.ReviewBudget.build_request(
            &baml_track,
            max_words,
            &task,
            &artifact,
            &artifact_hash,
            &prior.hash,
            &previous_json,
            &skills,
        ),
        Chamber::President => B.PromulgateDecree.build_request(
            &baml_track,
            max_words,
            &task,
            &artifact,
            &artifact_hash,
            &prior.hash,
            &previous_json,
            &skills,
        ),
        Chamber::Guard => unreachable!(),
    }
    .map_err(|error| error.to_string())?;

    let body = request_body(&request)?;
    let prompts_dir = Path::new(&session.directory).join("prompts");
    fs::create_dir_all(&prompts_dir).map_err(|error| error.to_string())?;
    let prompt_file = prompts_dir.join(format!("{}.json", chamber.as_str()));
    fs::write(
        &prompt_file,
        serde_json::to_string_pretty(&body).map_err(|error| error.to_string())?,
    )
    .map_err(|error| error.to_string())?;

    let skills_hash = cache::sha256_hex(skills.as_bytes());
    let lanes = vec![
        Lane { lane: "ctl", source: "skills", hash: skills_hash.clone() },
        Lane { lane: "dat", source: "task", hash: digest(&task) },
        Lane { lane: "dat", source: "artifact", hash: artifact_hash.clone() },
        Lane { lane: "dat", source: "receipts", hash: prior.hash.clone() },
    ];
    let mut taint = injection::scan("task", &task);
    taint.extend(injection::scan("artifact", &artifact));
    taint.extend(injection::scan("receipts", &previous_json));
    agentic::emit(
        session,
        "prepare",
        Some(chamber),
        serde_json::json!({ "chamber": chamber.as_str(), "taint": taint.len() }),
    );
    let _ = fs::write(
        prompts_dir.join(format!("{}.skills_hash", chamber.as_str())),
        &skills_hash,
    );

    let cache_dir = cache::cache_dir_for_repo(Path::new(&session.project_path));
    let cached_receipt = cache_dir.as_ref().and_then(|dir| {
        let key = ReceiptCacheKey {
            chamber: chamber.as_str().to_string(),
            track: session.rules.track.as_str().to_string(),
            committee: session.rules.committee.as_str().to_string(),
            artifact_hash: artifact_hash.clone(),
            context_hash: prior.hash.clone(),
            skills_hash,
        };
        cache::lookup_receipt(dir, &key)
    });
    let relevant_precedents = cache_dir
        .as_ref()
        .map(|dir| cache::search_precedents(dir, &task, 3))
        .unwrap_or_default();

    Ok(PrepareOutput {
        chamber: seated_spec(chamber, session.seats.as_ref())?,
        track: session.rules.track,
        committee: session.rules.committee,
        colosseum: session.rules.track.colosseum_spec(),
        colosseum_seats: colosseum_seats(session, chamber),
        debate_rounds_used: prior.debate_rounds_used,
        max_debate_rounds: session.rules.max_debate_rounds,
        summary_max_words: session.rules.max_words,
        selected_skills: selected,
        unavailable_skills: unavailable,
        applied_preferences,
        protocols: protocols_for(chamber.as_str())?,
        artifact_hash,
        context_hash: prior.hash,
        prompt_file: Some(prompt_file.to_string_lossy().into_owned()),
        request: body,
        cached_receipt,
        relevant_precedents,
        lanes,
        taint,
    })
}

#[derive(Debug, Serialize)]
pub struct GrillQuestion {
    pub part: &'static str,
    pub question: &'static str,
}

#[derive(Debug, Serialize)]
pub struct GrillOutput {
    pub required: bool,
    pub pending: Vec<GrillQuestion>,
    pub grill: Option<Grill>,
}

/// Pre-hearing interview. Without answers it lists the missing brief parts; with every missing
/// part answered it appends the brief to the task, so the chambers read it.
pub fn grill(
    session: &mut Session,
    answers: &std::collections::BTreeMap<String, String>,
    skip_reason: Option<&str>,
) -> Result<GrillOutput, String> {
    ensure_open(session)?;
    if !load_receipts(&session.artifact_path)?.is_empty() {
        return Err("E_GRILL: la Audiencia Previa va antes de la primera cámara.".into());
    }
    if let Some(unknown) = answers.keys().find(|key| !BRIEF_PARTS.iter().any(|(part, _)| part == key)) {
        return Err(format!("E_GRILL: parte desconocida `{unknown}`."));
    }
    let task = fs::read_to_string(&session.task_path).map_err(|error| error.to_string())?;
    let required = grill_required(session.rules.track);
    if let Some(reason) = skip_reason.map(str::trim).filter(|reason| !reason.is_empty()) {
        session.grill = Some(Grill::Skipped { reason: reason.into() });
        save_session(session)?;
        return Ok(GrillOutput { required, pending: Vec::new(), grill: session.grill.clone() });
    }
    let answered = |part: &str| answers.get(part).is_some_and(|text| !text.trim().is_empty());
    let pending: Vec<GrillQuestion> = BRIEF_PARTS
        .iter()
        .filter(|(part, _)| missing_brief_parts(&task).contains(part) && !answered(part))
        .map(|(part, question)| GrillQuestion { part, question })
        .collect();
    let answered_parts: Vec<_> = BRIEF_PARTS.iter().filter(|(part, _)| answered(part)).collect();
    if pending.is_empty() && !answered_parts.is_empty() {
        let brief = answered_parts
            .iter()
            .map(|(part, _)| {
                let mut label = part.to_string();
                label[..1].make_ascii_uppercase();
                format!("{label}: {}", answers[*part].trim())
            })
            .collect::<Vec<_>>()
            .join("\n");
        let updated = format!("{}\n\nAudiencia Previa:\n{brief}\n", task.trim_end());
        fs::write(&session.task_path, &updated).map_err(|error| error.to_string())?;
        session.grill = Some(Grill::Answered { answers_hash: digest(&brief) });
        save_session(session)?;
    }
    agentic::emit(
        session,
        "grill",
        Some(Chamber::LowerHouse),
        serde_json::json!({ "pending": pending.len() }),
    );
    Ok(GrillOutput { required, pending, grill: session.grill.clone() })
}

pub(crate) fn ensure_open(session: &Session) -> Result<(), String> {
    if matches!(session.state.as_str(), "promulgated" | "aborted") {
        return Err(format!(
            "La sesión ya está en estado `{}`; no acepta más operaciones de escritura.",
            session.state
        ));
    }
    Ok(())
}

pub fn accept_raw(
    session: &mut Session,
    chamber_name: &str,
    raw: &str,
    used: Option<UsedModel>,
) -> Result<Status, String> {
    ensure_open(session)?;
    let chamber = assert_chamber(chamber_name)?;
    if chamber == Chamber::Guard {
        return Err("El guardia no acepta respuestas de modelo. Ejecuta `guard`.".into());
    }
    let task = fs::read_to_string(&session.task_path).map_err(|error| error.to_string())?;
    let artifact = fs::read_to_string(&session.artifact_path).map_err(|error| error.to_string())?;
    let mut receipts = load_receipts(&session.artifact_path)?;
    let track = session.rules.track;
    let max_words = session.rules.max_words;
    let before = status(&receipts, track, &artifact, &task);
    let key = agentic::idem_key(chamber, raw, &digest(&artifact), &digest(&task));
    let marker = agentic::idem_path(session, &key);
    let since = fs::read_to_string(&marker).ok().and_then(|n| n.trim().parse::<usize>().ok());
    if since == Some(receipts.len()) {
        let mut same = before;
        same.warnings.push(format!(
            "idem {}: esta respuesta ya se aceptó; no se creó otro recibo.",
            &key[..12]
        ));
        agentic::emit(session, "accept.dup", same.pending.first().copied(), serde_json::json!({ "chamber": chamber.as_str() }));
        return Ok(same);
    }

    record_attempt(session, chamber)?;

    let accepted = match chamber {
        Chamber::LowerHouse => match B.DraftBill.parse(raw) {
            Ok(parsed) => accept_lower_house(&parsed, track, max_words, &artifact, &task, &receipts),
            Err(error) => {
                record_parse_failure(session, chamber)?;
                agentic::emit(session, "accept.parse_error", Some(chamber), serde_json::json!({ "chamber": chamber.as_str() }));
                return Err(format!("E_PARSE: {error}"));
            }
        },
        Chamber::Senate => match B.AuditBill.parse(raw) {
            Ok(parsed) => accept_senate(&parsed, track, max_words, &artifact, &task, &receipts),
            Err(error) => {
                record_parse_failure(session, chamber)?;
                agentic::emit(session, "accept.parse_error", Some(chamber), serde_json::json!({ "chamber": chamber.as_str() }));
                return Err(format!("E_PARSE: {error}"));
            }
        },
        Chamber::Budget => match B.ReviewBudget.parse(raw) {
            Ok(parsed) => accept_budget(&parsed, track, max_words, &artifact, &task, &receipts),
            Err(error) => {
                record_parse_failure(session, chamber)?;
                agentic::emit(session, "accept.parse_error", Some(chamber), serde_json::json!({ "chamber": chamber.as_str() }));
                return Err(format!("E_PARSE: {error}"));
            }
        },
        Chamber::President => match B.PromulgateDecree.parse(raw) {
            Ok(parsed) => accept_president(&parsed, track, max_words, &artifact, &task, &receipts),
            Err(error) => {
                record_parse_failure(session, chamber)?;
                agentic::emit(session, "accept.parse_error", Some(chamber), serde_json::json!({ "chamber": chamber.as_str() }));
                return Err(format!("E_PARSE: {error}"));
            }
        },
        Chamber::Guard => unreachable!(),
    };

    let mut receipt = match accepted {
        Ok(receipt) => receipt,
        Err(error) => {
            record_rule_rejection(session, chamber, &error)?;
            agentic::emit(session, "accept.rejected", Some(chamber), serde_json::json!({ "chamber": chamber.as_str() }));
            return Err(if error.starts_with("E_") { error } else { format!("E_RULE: {error}") });
        }
    };

    receipt.used = used;
    if let Some(cache_dir) = cache::cache_dir_for_repo(Path::new(&session.project_path)) {
        let skills_hash_path = Path::new(&session.directory)
            .join("prompts")
            .join(format!("{}.skills_hash", chamber.as_str()));
        let skills_hash = fs::read_to_string(skills_hash_path)
            .map(|s| s.trim().to_string())
            .unwrap_or_default();
        let cached = CachedReceipt {
            key: ReceiptCacheKey {
                chamber: chamber.as_str().to_string(),
                track: track.as_str().to_string(),
                committee: session.rules.committee.as_str().to_string(),
                artifact_hash: receipt.artifact_hash.clone(),
                context_hash: receipt.context_hash.clone(),
                skills_hash,
            },
            verdict: receipt.verdict.clone(),
            summary: receipt.summary.clone(),
            findings: receipt.findings.clone(),
            payload: receipt.payload.clone(),
            positive_silence: receipt.positive_silence,
            guillotine_triggered: receipt.guillotine_triggered,
        };
        let _ = cache::store_receipt(&cache_dir, cached);
    }
    let verdict = receipt.verdict.clone();
    receipts.push(receipt);
    save_receipts(&session.artifact_path, &receipts)?;
    if let Some(parent) = marker.parent() {
        let _ = fs::create_dir_all(parent).and_then(|()| fs::write(&marker, receipts.len().to_string()));
    }
    let next = status(&receipts, track, &artifact, &task);
    update_state(session, &next_state(&next))?;
    agentic::emit(
        session,
        "accept",
        next.pending.first().copied(),
        serde_json::json!({ "chamber": chamber.as_str(), "verdict": verdict }),
    );
    Ok(next)
}

fn next_state(status: &Status) -> String {
    match status.pending.first() {
        Some(chamber) => format!("awaiting_{}", chamber.as_str()),
        None => "ready_to_promulgate".to_string(),
    }
}

pub fn guard_standalone(scan_path: &Path, publish: bool) -> Result<GuardOutput, String> {
    let report = guard::scan(scan_path, publish)?;
    let lines = finding_lines(&report.findings);
    Ok(GuardOutput {
        publish,
        verdict: report.verdict.to_string(),
        findings: lines,
    })
}

pub fn guard_session(session: &mut Session) -> Result<GuardSessionOutput, String> {
    ensure_open(session)?;
    let task = fs::read_to_string(&session.task_path).map_err(|error| error.to_string())?;
    let artifact = fs::read_to_string(&session.artifact_path).map_err(|error| error.to_string())?;
    let report = guard::scan_session(&task, &artifact, Some(&session.project_path));
    let lines = finding_lines(&report.findings);

    record_attempt(session, Chamber::Guard)?;
    let mut receipts = load_receipts(&session.artifact_path)?;
    receipts.push(record_guard(
        session.rules.track,
        &artifact,
        &task,
        &receipts,
        &lines,
    )?);
    save_receipts(&session.artifact_path, &receipts)?;
    let next = status(&receipts, session.rules.track, &artifact, &task);
    update_state(session, &next_state(&next))?;
    agentic::emit(
        session,
        "guard",
        next.pending.first().copied(),
        serde_json::json!({ "chamber": "guard", "verdict": report.verdict.to_string(), "findings": lines.len() }),
    );
    if !lines.is_empty() {
        let record = build_eval_record(
            session,
            &receipts,
            &artifact,
            &task,
            EvalOutcome::BlockedByGuard,
            Vec::new(),
            None,
            utc_timestamp_now(),
        )?;
        let evals_path = resolve_evals_path(Path::new(&session.directory));
        append_eval_record(&evals_path, &record)?;
        crate::workspace::telemetry::record_session(&record);
    }

    Ok(GuardSessionOutput {
        verdict: report.verdict.to_string(),
        findings: lines,
        status: next,
    })
}

pub fn promulgate_session(
    session: &mut Session,
    target_dir: Option<&Path>,
    date: &str,
    dry_run: bool,
    chosen_option: Option<&str>,
    feedback: Option<UserFeedback>,
) -> Result<PromulgationReport, String> {
    ensure_open(session)?;
    let target = target_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from(&session.project_path));
    let task = fs::read_to_string(&session.task_path).map_err(|error| error.to_string())?;
    let artifact = fs::read_to_string(&session.artifact_path).map_err(|error| error.to_string())?;
    let receipts = load_receipts(&session.artifact_path)?;
    let current = status(&receipts, session.rules.track, &artifact, &task);
    if !current.ready_for_promulgation {
        return Err(format!(
            "No se puede promulgar todavía; cámaras pendientes: {:?}",
            current.pending
        ));
    }
    let decree = latest_decree(&receipts, &artifact, &task)?;
    let options = decree.options.clone().unwrap_or_default();
    let chosen = resolve_choice(&options, chosen_option, dry_run)?;
    let dissent = dissent(&receipts, &artifact, &task);
    let record = Deliberation { dissent: &dissent, chosen };
    let mut report = promulgate(&target, &decree, session.rules.track, date, dry_run, record)?;
    if !dry_run {
        let sealed = seal_receipt(session, &target, &receipts, &artifact, &task, &report)?;
        report.receipt = Some(receipt::write(Path::new(&session.directory), &sealed)?.to_string_lossy().into());
        update_state(session, "promulgated")?;
        if let Some(cache_dir) = cache::cache_dir_for_repo(&target) {
            let keywords = cache::extract_keywords(&format!(
                "{} {} {} {}",
                decree.plan_slug, decree.plan_title, decree.summary, task
            ));
            let precedent = PrecedentEntry {
                date: date.to_string(),
                plan_slug: decree.plan_slug.clone(),
                plan_title: decree.plan_title.clone(),
                track: session.rules.track.as_str().to_string(),
                committee: session.rules.committee.as_str().to_string(),
                verdict: decree.verdict.to_string(),
                residual_risk_score: decree.residual_risk_score,
                requires_adr: decree.requires_adr,
                adr_slug: decree.adr.as_ref().map(|a| a.slug.clone()),
                summary: decree.summary.clone(),
                accepted_tasks_count: decree.accepted_tasks.len(),
                keywords,
            };
            let _ = cache::store_precedent(&cache_dir, precedent);
        }
    }
    let outcome = if dry_run {
        EvalOutcome::DryRunOnly
    } else {
        EvalOutcome::Promulgated
    };
    let record = build_eval_record(
        session,
        &receipts,
        &artifact,
        &task,
        outcome,
        promulgated_kinds(&report),
        feedback,
        utc_timestamp_now(),
    )?;
    let evals_path = resolve_evals_path(Path::new(&session.directory));
    append_eval_record(&evals_path, &record)?;
    crate::workspace::telemetry::record_session(&record);
    agentic::emit(session, if dry_run { "promulgate.dry_run" } else { "promulgate" }, None, serde_json::json!({ "files": report.files.len() }));
    Ok(report)
}

fn seal_receipt(
    session: &Session,
    target: &Path,
    receipts: &[Receipt],
    artifact: &str,
    task: &str,
    report: &PromulgationReport,
) -> Result<DecreeReceipt, String> {
    let verdicts = current_results(receipts, artifact, task)
        .into_iter()
        .map(|(chamber, receipt)| (chamber.as_str().to_string(), receipt.verdict))
        .collect();
    let paths: Vec<String> = report.files.iter().map(|file| file.path.clone()).collect();
    let key = std::env::var(RECEIPT_KEY_ENV).ok();
    receipt::seal(
        DecreeReceipt {
            session_id: session.id.clone(),
            project_path: target.to_string_lossy().into(),
            track: session.rules.track.as_str().to_string(),
            artifact_hash: digest(artifact),
            task_hash: digest(task),
            verdicts,
            files: receipt::hash_files(target, &paths)?,
            chosen_option: report.chosen_option.clone(),
            ts: utc_timestamp_now(),
            mode: ReceiptMode::Unsigned,
            hmac: None,
        },
        key.as_deref().map(str::as_bytes),
    )
}

pub fn close_session(
    session: &mut Session,
    feedback: Option<UserFeedback>,
) -> Result<EvalRecord, String> {
    ensure_open(session)?;
    let task = fs::read_to_string(&session.task_path).map_err(|error| error.to_string())?;
    let artifact = fs::read_to_string(&session.artifact_path).map_err(|error| error.to_string())?;
    let receipts = load_receipts(&session.artifact_path)?;
    let record = build_eval_record(
        session,
        &receipts,
        &artifact,
        &task,
        EvalOutcome::Aborted,
        Vec::new(),
        feedback,
        utc_timestamp_now(),
    )?;
    let evals_path = resolve_evals_path(Path::new(&session.directory));
    append_eval_record(&evals_path, &record)?;
    crate::workspace::telemetry::record_session(&record);
    update_state(session, "aborted")?;
    agentic::emit(session, "close", None, serde_json::json!({}));
    Ok(record)
}

pub(crate) fn load_receipts(artifact_path: &str) -> Result<Vec<Receipt>, String> {
    let receipt_path = format!("{artifact_path}.receipts.json");
    if Path::new(&receipt_path).is_file() {
        serde_json::from_str(
            &fs::read_to_string(&receipt_path).map_err(|error| error.to_string())?,
        )
        .map_err(|error| error.to_string())
    } else {
        Ok(Vec::new())
    }
}

fn save_receipts(artifact_path: &str, receipts: &[Receipt]) -> Result<(), String> {
    let receipt_path = format!("{artifact_path}.receipts.json");
    fs::write(
        &receipt_path,
        serde_json::to_string_pretty(receipts).map_err(|error| error.to_string())?,
    )
    .map_err(|error| error.to_string())
}

fn skill_roots() -> Vec<String> {
    let separator = if cfg!(windows) { ';' } else { ':' };
    let mut roots = std::env::var("AGENT_SKILL_ROOTS")
        .ok()
        .map(|raw| {
            raw.split(separator)
                .filter(|root| !root.is_empty())
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    let mut candidate_dirs = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        candidate_dirs.push(cwd);
    }
    candidate_dirs.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")));

    for start_dir in candidate_dirs {
        if let Ok(repo) = catalog::find_repo(&start_dir) {
            for extra in [
                repo.join("agents").join("parlamento").join(".skills"),
                repo.join("agents").join("parlamento").join("assets"),
            ] {
                if extra.is_dir() {
                    let text = extra.to_string_lossy().into_owned();
                    if !roots.iter().any(|item| item == &text) {
                        roots.push(text);
                    }
                }
            }
        }
    }
    roots
}

fn request_body(request: &baml::HTTPRequest) -> Result<serde_json::Value, String> {
    request.body().json().map_err(|error| error.to_string())
}
