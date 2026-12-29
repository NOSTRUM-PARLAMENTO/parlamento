use std::borrow::Cow;
use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::baml_client::types::{
    BillDraft, BudgetReview, DecisionOption, HumanBrief, PresidentialDecree, RiskObjection, SenateReview, Verdict,
};
use crate::core::chambers::{spec, Chamber, ChamberSpec, Track};
use crate::core::evals::{UsedModel, UNKNOWN_MODEL};

pub const DEFAULT_SUMMARY_MAX_WORDS: usize = 200;
pub const HUMAN_BRIEF_MAX_WORDS: usize = 80;
pub const HUMAN_BRIEF_MAX_TRADEOFFS: usize = 3;
pub const POSITIVE_SILENCE_THRESHOLD: i64 = 10;
pub const VETO_RISK_THRESHOLD: i64 = 15;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Receipt {
    pub chamber: Chamber,
    pub track: Track,
    pub context_hash: String,
    pub artifact_hash: String,
    pub verdict: String,
    pub summary: String,
    pub findings: Vec<String>,
    pub payload: serde_json::Value,
    pub round: usize,
    pub positive_silence: bool,
    pub guillotine_triggered: bool,
    pub task_hash: String,
    pub receipt_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used: Option<UsedModel>,
}

impl Receipt {
    /// `payload` already carries the summary and findings of the response.
    pub fn for_prompt(&self) -> serde_json::Value {
        serde_json::json!({
            "chamber": self.chamber,
            "verdict": self.verdict,
            "round": self.round,
            "positive_silence": self.positive_silence,
            "guillotine_triggered": self.guillotine_triggered,
            "payload": self.payload,
        })
    }
}

pub const BLIND_MARK: &str = "[modelo]";
pub const OPTIONS_MIN: usize = 2;
pub const OPTIONS_MAX: usize = 4;

/// A menu is optional; when present it offers a real choice with unique ids and at most one
/// recommendation.
pub fn validate_options(options: &[DecisionOption]) -> Result<(), String> {
    if options.is_empty() {
        return Ok(());
    }
    if !(OPTIONS_MIN..=OPTIONS_MAX).contains(&options.len()) {
        return Err(format!(
            "E_CHOICE: options necesita entre {OPTIONS_MIN} y {OPTIONS_MAX} opciones; trae {}.",
            options.len()
        ));
    }
    let mut seen = [""; OPTIONS_MAX];
    let mut recommended_count = 0usize;
    for (seen_len, option) in options.iter().enumerate() {
        let id = option.id.trim();
        if id.is_empty() || option.label.trim().is_empty() || seen[..seen_len].contains(&id) {
            return Err(format!("E_CHOICE: cada opción necesita id único y label; revisa `{id}`."));
        }
        seen[seen_len] = id;
        if option.recommended == Some(true) {
            recommended_count += 1;
        }
    }
    if recommended_count > 1 {
        return Err("E_CHOICE: como máximo una opción puede ser recommended.".into());
    }
    Ok(())
}

/// Resolves the human's pick against the decree menu before anything is written.
pub fn resolve_choice<'a>(
    options: &'a [DecisionOption],
    chosen: Option<&str>,
    dry_run: bool,
) -> Result<Option<&'a DecisionOption>, String> {
    let ids = || options.iter().map(|o| o.id.as_str()).collect::<Vec<_>>().join(", ");
    match (options.is_empty(), chosen.map(str::trim).filter(|c| !c.is_empty())) {
        (true, None) => Ok(None),
        (true, Some(_)) => Err("E_CHOICE: el Decreto no trae options; omite chosen_option.".into()),
        (false, None) if dry_run => Ok(None),
        (false, None) => Err(format!("E_CHOICE: elige una opción antes de promulgar ({}).", ids())),
        (false, Some(id)) => options
            .iter()
            .find(|option| option.id == id)
            .map(Some)
            .ok_or_else(|| format!("E_CHOICE: `{id}` no está entre las opciones ({}).", ids())),
    }
}

/// The five-part brief of the pre-hearing (`ADR-0016`): label and the question the human answers.
pub const BRIEF_PARTS: [(&str, &str); 5] = [
    ("objetivo", "¿Qué debe lograr el resultado?"),
    ("intocable", "¿Qué restricciones no se pueden cambiar?"),
    ("libre", "¿Qué puede decidir el Parlamento por su cuenta?"),
    ("vara", "¿Qué referencia de calidad define que quedó bien?"),
    ("entrega", "¿En qué formato exacto quieres la entrega?"),
];

/// Deliberative tracks interview the human first; fast and urgent tracks never block on it.
pub fn grill_required(track: Track) -> bool {
    matches!(track, Track::Committee | Track::PlenaryColosseum)
}

/// Brief parts the task does not state as a `Parte:` line.
pub fn missing_brief_parts(task: &str) -> Vec<&'static str> {
    let mut found_mask: u8 = 0;
    for line in task.lines() {
        let trimmed =
            line.trim_start_matches(|c: char| c.is_whitespace() || matches!(c, '-' | '*' | '#'));
        for (idx, (part, _)) in BRIEF_PARTS.iter().enumerate() {
            if (found_mask & (1 << idx)) != 0 {
                continue;
            }
            if trimmed.len() > part.len()
                && trimmed.is_char_boundary(part.len())
                && trimmed[..part.len()].eq_ignore_ascii_case(part)
            {
                let rest = trimmed[part.len()..].trim_start_matches('*');
                if rest.starts_with(':') {
                    found_mask |= 1 << idx;
                }
            }
        }
        if found_mask == 0b1_1111 {
            return Vec::new();
        }
    }
    let mut missing = Vec::with_capacity(BRIEF_PARTS.len());
    for (idx, (part, _)) in BRIEF_PARTS.iter().enumerate() {
        if (found_mask & (1 << idx)) == 0 {
            missing.push(*part);
        }
    }
    missing
}
pub const DISSENT_MAX_ITEMS: usize = 5;
pub const DISSENT_MAX_CHARS: usize = 160;

fn flatten_and_bound(prefix: &str, body: &str) -> String {
    let mut flat = String::with_capacity(prefix.len() + 1 + body.len().min(DISSENT_MAX_CHARS + 16));
    let mut first = true;
    for word in prefix.split_whitespace().chain(body.split_whitespace()) {
        if !first {
            flat.push(' ');
        }
        first = false;
        flat.push_str(word);
    }
    if flat.chars().count() <= DISSENT_MAX_CHARS {
        flat
    } else {
        let mut cut: String = flat.chars().take(DISSENT_MAX_CHARS - 1).collect();
        cut.push('…');
        cut
    }
}

/// Objections of reviewing chambers that did not PASS, copied literally and bounded so an ADR
/// never exceeds its line limit. No LLM summarizes them.
pub fn dissent(receipts: &[Receipt], artifact: &str, task: &str) -> Vec<String> {
    let state = SessionState::scan(receipts, artifact, task);
    let mut items = Vec::with_capacity(DISSENT_MAX_ITEMS);
    for chamber in [Chamber::Senate, Chamber::Budget] {
        if items.len() >= DISSENT_MAX_ITEMS {
            break;
        }
        let Some(receipt) = state.get(chamber).filter(|r| r.verdict != "PASS") else {
            continue;
        };
        let mut added_obj = false;
        if let Some(objs) = receipt.payload["objections"].as_array() {
            for o in objs {
                if let (Some(tid), Some(def)) = (o["task_id"].as_str(), o["defect"].as_str()) {
                    added_obj = true;
                    if items.len() < DISSENT_MAX_ITEMS {
                        let body = format!("`{tid}`: {def}");
                        items.push(flatten_and_bound(chamber.as_str(), &body));
                    }
                }
            }
        }
        if !added_obj {
            for finding in &receipt.findings {
                if items.len() >= DISSENT_MAX_ITEMS {
                    break;
                }
                items.push(flatten_and_bound(chamber.as_str(), finding));
            }
        }
    }
    items
}

/// Hides model identity from previous results so a reviewer judges the content, not the author.
pub fn redact_identities(text: &str, tokens: &[String]) -> String {
    let mut out = Cow::Borrowed(text);
    for token in tokens {
        if !token.is_empty() && out.contains(token.as_str()) {
            out = Cow::Owned(out.replace(token.as_str(), BLIND_MARK));
        }
    }
    out.into_owned()
}

#[derive(Debug, Serialize)]
struct HashInput<'a> {
    chamber: &'a str,
    track: &'a str,
    artifact: &'a str,
    task: &'a str,
    previous: &'a [Receipt],
}

#[derive(Debug, Serialize)]
pub struct PreparedContext {
    pub hash: String,
    pub previous: Vec<Receipt>,
    pub debate_rounds_used: usize,
    pub guillotine_triggered: bool,
}

#[derive(Debug, Serialize)]
pub struct Status {
    pub track: Track,
    pub activates_colosseum: bool,
    pub debate_rounds_used: usize,
    pub max_debate_rounds: usize,
    pub guillotine_triggered: bool,
    pub positive_silence: bool,
    pub pending: Vec<Chamber>,
    pub ready_for_promulgation: bool,
    pub ready_for_human_review: bool,
    pub publication_authorized: bool,
    pub warnings: Vec<String>,
}

pub fn digest(value: &str) -> String {
    crate::engine::cache::sha256_hex(value.as_bytes())
}

pub fn required_chambers(track: Track) -> Vec<Chamber> {
    required_chambers_slice(track).to_vec()
}

fn required_chambers_slice(track: Track) -> &'static [Chamber] {
    match track {
        Track::FastTrack => &[Chamber::LowerHouse, Chamber::Guard, Chamber::President],
        Track::Committee | Track::Urgent => &[
            Chamber::LowerHouse,
            Chamber::Senate,
            Chamber::Guard,
            Chamber::President,
        ],
        Track::PlenaryColosseum => &[
            Chamber::LowerHouse,
            Chamber::Senate,
            Chamber::Budget,
            Chamber::Guard,
            Chamber::President,
        ],
    }
}

fn prerequisites_slice(chamber: Chamber, track: Track) -> &'static [Chamber] {
    match chamber {
        Chamber::LowerHouse => &[],
        Chamber::Senate | Chamber::Budget => &[Chamber::LowerHouse],
        Chamber::Guard => match track {
            Track::FastTrack => &[Chamber::LowerHouse],
            Track::Committee | Track::Urgent => &[Chamber::LowerHouse, Chamber::Senate],
            Track::PlenaryColosseum => &[Chamber::LowerHouse, Chamber::Senate, Chamber::Budget],
        },
        Chamber::President => match track {
            Track::FastTrack => &[Chamber::LowerHouse, Chamber::Guard],
            Track::Committee | Track::Urgent => {
                &[Chamber::LowerHouse, Chamber::Senate, Chamber::Guard]
            }
            Track::PlenaryColosseum => &[
                Chamber::LowerHouse,
                Chamber::Senate,
                Chamber::Budget,
                Chamber::Guard,
            ],
        },
    }
}

fn invalidates(chamber: Chamber) -> &'static [Chamber] {
    match chamber {
        Chamber::LowerHouse => &[
            Chamber::Senate,
            Chamber::Budget,
            Chamber::Guard,
            Chamber::President,
        ],
        Chamber::Senate | Chamber::Budget => &[Chamber::Guard, Chamber::President],
        Chamber::Guard => &[Chamber::President],
        Chamber::President => &[],
    }
}

struct SessionState<'a> {
    artifact_hash: String,
    task_hash: String,
    latest: [Option<&'a Receipt>; 5],
    debate_rounds_used: usize,
}

impl<'a> SessionState<'a> {
    fn scan(receipts: &'a [Receipt], artifact: &str, task: &str) -> Self {
        let artifact_hash = digest(artifact);
        let task_hash = digest(task);
        let mut latest = [None; 5];
        let mut debate_rounds_used = 0usize;
        for receipt in receipts {
            if receipt.artifact_hash != artifact_hash || receipt.task_hash != task_hash {
                continue;
            }
            if receipt.chamber == Chamber::Senate {
                debate_rounds_used += 1;
            }
            for &downstream in invalidates(receipt.chamber) {
                latest[downstream.index()] = None;
            }
            latest[receipt.chamber.index()] = Some(receipt);
        }
        Self {
            artifact_hash,
            task_hash,
            latest,
            debate_rounds_used,
        }
    }

    #[inline]
    fn get(&self, chamber: Chamber) -> Option<&'a Receipt> {
        self.latest[chamber.index()]
    }

    fn context_hash(&self, chamber: Chamber, track: Track, artifact: &str, task: &str) -> String {
        struct PrevSeq<'b> {
            items: [Option<&'b Receipt>; 4],
            len: usize,
        }
        impl Serialize for PrevSeq<'_> {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                use serde::ser::SerializeSeq;
                let mut seq = serializer.serialize_seq(Some(self.len))?;
                for item in &self.items[..self.len] {
                    if let Some(r) = item {
                        seq.serialize_element(r)?;
                    }
                }
                seq.end()
            }
        }
        #[derive(Serialize)]
        struct RefHashInput<'b> {
            chamber: &'b str,
            track: &'b str,
            artifact: &'b str,
            task: &'b str,
            previous: PrevSeq<'b>,
        }
        let mut items = [None; 4];
        let mut len = 0usize;
        for &key in prerequisites_slice(chamber, track) {
            if let Some(r) = self.get(key) {
                items[len] = Some(r);
                len += 1;
            }
        }
        digest(
            &serde_json::to_string(&RefHashInput {
                chamber: chamber.as_str(),
                track: track.as_str(),
                artifact,
                task,
                previous: PrevSeq { items, len },
            })
            .expect("context hash"),
        )
    }
}

pub fn current_results(
    receipts: &[Receipt],
    artifact: &str,
    task: &str,
) -> HashMap<Chamber, Receipt> {
    let state = SessionState::scan(receipts, artifact, task);
    let mut latest = HashMap::with_capacity(5);
    for chamber in Chamber::ALL {
        if let Some(receipt) = state.get(chamber) {
            latest.insert(chamber, receipt.clone());
        }
    }
    latest
}

pub fn debate_rounds_used(receipts: &[Receipt], artifact: &str, task: &str) -> usize {
    let artifact_hash = digest(artifact);
    let task_hash = digest(task);
    receipts
        .iter()
        .filter(|receipt| {
            receipt.chamber == Chamber::Senate
                && receipt.artifact_hash == artifact_hash
                && receipt.task_hash == task_hash
        })
        .count()
}

pub fn context(
    chamber: Chamber,
    track: Track,
    artifact: &str,
    task: &str,
    receipts: &[Receipt],
) -> PreparedContext {
    let state = SessionState::scan(receipts, artifact, task);
    let previous = prerequisites_slice(chamber, track)
        .iter()
        .filter_map(|&key| state.get(key).cloned())
        .collect::<Vec<_>>();
    let used = state.debate_rounds_used;
    let guillotine_triggered = used >= track.max_debate_rounds() && track.max_debate_rounds() > 0;
    let hash = digest(
        &serde_json::to_string(&HashInput {
            chamber: chamber.as_str(),
            track: track.as_str(),
            artifact,
            task,
            previous: &previous,
        })
        .expect("context hash"),
    );
    PreparedContext {
        hash,
        previous,
        debate_rounds_used: used,
        guillotine_triggered,
    }
}

pub fn assert_chamber(value: &str) -> Result<Chamber, String> {
    Chamber::parse(value).ok_or_else(|| format!("Cámara desconocida: {value}"))
}

pub fn chamber_spec(chamber: Chamber) -> Result<ChamberSpec, String> {
    spec(chamber)
}

pub fn load_skills(names: &[String], roots: &[String]) -> Result<String, String> {
    let mut blocks = Vec::new();
    for name in names {
        if name.is_empty()
            || !name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        {
            return Err("Nombre de skill inválido".into());
        }
        let path = roots
            .iter()
            .map(|root| std::path::Path::new(root).join(name).join("SKILL.md"))
            .find(|path| path.is_file());
        let body = if let Some(path) = path {
            std::fs::read_to_string(&path).map_err(|error| error.to_string())?
        } else if name == "logic-colosseum" {
            include_str!("../../assets/colosseum/SKILL.md").to_string()
        } else {
            return Err(format!("Skill no disponible: {name}"));
        };
        blocks.push(format!("### {name}\n{body}"));
    }
    Ok(blocks.join("\n\n"))
}

fn check_common(
    state: &SessionState<'_>,
    chamber: Chamber,
    track: Track,
    artifact_hash: &str,
    context_hash: &str,
    summary: &str,
    verdict: &Verdict,
    findings: &[String],
    max_words: usize,
    artifact: &str,
    task: &str,
) -> Result<(), String> {
    if !required_chambers_slice(track).contains(&chamber) {
        return Err(format!(
            "La cámara {} no participa en el carril {}",
            chamber.as_str(),
            track.as_str()
        ));
    }
    if artifact_hash != state.artifact_hash {
        return Err("El hash del expediente no corresponde".into());
    }
    let expected_hash = state.context_hash(chamber, track, artifact, task);
    if context_hash != expected_hash {
        return Err("Respuesta para otra tarea o contexto anterior".into());
    }
    if summary.trim().is_empty() {
        return Err("Resultado sin resumen".into());
    }
    let words = summary.split_whitespace().count();
    if max_words > 0 && words > max_words {
        return Err(format!(
            "Guillotina de extensión: el resumen tiene {words} palabras (máximo {max_words})"
        ));
    }
    if *verdict != Verdict::PASS && findings.is_empty() {
        return Err("Faltan hallazgos para el bloqueo o corrección".into());
    }
    Ok(())
}

fn check_prerequisites(
    state: &SessionState<'_>,
    chamber: Chamber,
    track: Track,
) -> Result<(), String> {
    let guillotine =
        state.debate_rounds_used >= track.max_debate_rounds() && track.max_debate_rounds() > 0;
    for &prereq in prerequisites_slice(chamber, track) {
        let Some(receipt) = state.get(prereq) else {
            return Err(format!(
                "Transición bloqueada: falta la cámara {} para este expediente",
                prereq.as_str()
            ));
        };
        if receipt.verdict == "PASS" || receipt.positive_silence {
            continue;
        }
        if guillotine
            && matches!(chamber, Chamber::Guard | Chamber::President)
            && prereq == Chamber::Senate
            && receipt.verdict == "CHANGES_REQUESTED"
        {
            continue;
        }
        return Err(format!(
            "Transición bloqueada: la cámara {} no está aprobada (estado: {})",
            prereq.as_str(),
            receipt.verdict
        ));
    }
    Ok(())
}

pub fn accept_lower_house(
    draft: &BillDraft,
    track: Track,
    max_words: usize,
    artifact: &str,
    task: &str,
    receipts: &[Receipt],
) -> Result<Receipt, String> {
    let state = SessionState::scan(receipts, artifact, task);
    if let Some(senate) = state.get(Chamber::Senate) {
        let max = track.max_debate_rounds();
        if max > 0 && state.debate_rounds_used >= max {
            let next = if senate.verdict == "BLOCKED" {
                "close"
            } else {
                status_from_state(&state, track)
                    .pending
                    .first()
                    .map_or("promulgate", |chamber| chamber.as_str())
            };
            return Err(format!(
                "Guillotina activada: sin rondas para revisar otra propuesta. Sigue con {next}."
            ));
        }
    }
    check_common(
        &state,
        Chamber::LowerHouse,
        track,
        &draft.artifact_hash,
        &draft.context_hash,
        &draft.summary,
        &draft.verdict,
        &draft.findings,
        max_words,
        artifact,
        task,
    )?;
    if draft.verdict == Verdict::PASS && draft.tasks.is_empty() {
        return Err("Cámara Baja debe proponer al menos una tarea para aprobar".into());
    }
    if track == Track::FastTrack && draft.verdict == Verdict::PASS {
        let modules = count_distinct_modules(&draft.tasks);
        if modules >= 3 {
            return Err(format!(
                "FAST_TRACK bloqueado (P22-01): affected_paths cruza {modules} módulos (>= 3). Escala a carril committee o plenary_colosseum."
            ));
        }
    }
    Ok(Receipt {
        chamber: Chamber::LowerHouse,
        track,
        context_hash: draft.context_hash.clone(),
        artifact_hash: draft.artifact_hash.clone(),
        verdict: draft.verdict.to_string(),
        summary: draft.summary.clone(),
        findings: draft.findings.clone(),
        payload: serde_json::to_value(draft).map_err(|error| error.to_string())?,
        round: 1,
        positive_silence: false,
        guillotine_triggered: false,
        task_hash: state.task_hash,
        receipt_id: Uuid::new_v4().to_string(),
        used: None,
    })
}

/// Counts distinct workspace modules touched by `affected_paths` across tasks (`Plan 022` P22-01).
pub fn count_distinct_modules(tasks: &[crate::baml_client::types::TaskProposal]) -> usize {
    let mut modules: Vec<(&str, Option<&str>)> = Vec::with_capacity(8);
    let mut owned_fallback: Vec<String> = Vec::new();
    for task in tasks {
        if let Some(paths) = &task.affected_paths {
            for raw in paths {
                let trimmed = raw.trim();
                if !trimmed.contains('\\') {
                    let norm = trimmed.trim_start_matches("./").trim_start_matches('/');
                    if norm.is_empty() {
                        continue;
                    }
                    let mut segs = norm.split('/');
                    let first = segs.next().unwrap_or("");
                    let key = match first {
                        "crates" | "agents" => (first, segs.next()),
                        other => (other, None),
                    };
                    if !modules.contains(&key) {
                        modules.push(key);
                    }
                } else {
                    let norm_owned = trimmed.replace('\\', "/");
                    let norm = norm_owned.trim_start_matches("./").trim_start_matches('/');
                    if norm.is_empty() {
                        continue;
                    }
                    let mut segs = norm.split('/');
                    let first = segs.next().unwrap_or("");
                    let key = match first {
                        "crates" | "agents" => {
                            if let Some(second) = segs.next() {
                                format!("{first}/{second}")
                            } else {
                                first.to_string()
                            }
                        }
                        other => other.to_string(),
                    };
                    if !owned_fallback.contains(&key) {
                        owned_fallback.push(key);
                    }
                }
            }
        }
    }
    if owned_fallback.is_empty() {
        return modules.len();
    }
    for (a, b) in modules {
        let s = match b {
            Some(sec) => format!("{a}/{sec}"),
            None => a.to_string(),
        };
        if !owned_fallback.contains(&s) {
            owned_fallback.push(s);
        }
    }
    owned_fallback.len()
}

fn validate_objections(
    objections: &[RiskObjection],
    verdict: &Verdict,
) -> Result<(i64, bool), String> {
    let mut max_score = 0i64;
    let mut has_veto = false;
    for obj in objections {
        if !(1..=5).contains(&obj.probability) || !(1..=5).contains(&obj.impact) {
            return Err(format!(
                "Objeción {} fuera de rango: probability e impact deben estar entre 1 y 5",
                obj.task_id
            ));
        }
        let score = obj.probability * obj.impact;
        if score > max_score {
            max_score = score;
        }
        if score > VETO_RISK_THRESHOLD {
            has_veto = true;
        }
        if score > VETO_RISK_THRESHOLD || *verdict != Verdict::PASS {
            if obj.constructive_alternative.trim().is_empty()
                || obj.unblock_criteria.trim().is_empty()
            {
                return Err(format!(
                    "Voto constructivo incumplido en {}: todo veto o corrección exige constructive_alternative y unblock_criteria",
                    obj.task_id
                ));
            }
        }
    }
    if *verdict != Verdict::PASS && objections.is_empty() {
        return Err(
            "Voto constructivo incumplido: el Senado no puede rechazar sin objeciones con propuesta alternativa"
                .into(),
        );
    }
    Ok((max_score, has_veto))
}

pub fn accept_senate(
    review: &SenateReview,
    track: Track,
    max_words: usize,
    artifact: &str,
    task: &str,
    receipts: &[Receipt],
) -> Result<Receipt, String> {
    let state = SessionState::scan(receipts, artifact, task);
    let used = state.debate_rounds_used;
    if used >= track.max_debate_rounds() {
        return Err(format!(
            "Guillotina activada: se agotó el máximo de {} rondas de debate para {}. Pasa a guard y president.",
            track.max_debate_rounds(),
            track.as_str()
        ));
    }
    check_common(
        &state,
        Chamber::Senate,
        track,
        &review.artifact_hash,
        &review.context_hash,
        &review.summary,
        &review.verdict,
        &review.findings,
        max_words,
        artifact,
        task,
    )?;
    check_prerequisites(&state, Chamber::Senate, track)?;
    let (max_score, has_veto) = validate_objections(&review.objections, &review.verdict)?;

    let positive_silence =
        max_score < POSITIVE_SILENCE_THRESHOLD && review.verdict != Verdict::BLOCKED;
    let effective_verdict = if has_veto && review.verdict == Verdict::PASS {
        Verdict::CHANGES_REQUESTED
    } else if positive_silence {
        Verdict::PASS
    } else {
        review.verdict.clone()
    };
    let next_round = used + 1;
    let guillotine_triggered = next_round >= track.max_debate_rounds();

    Ok(Receipt {
        chamber: Chamber::Senate,
        track,
        context_hash: review.context_hash.clone(),
        artifact_hash: review.artifact_hash.clone(),
        verdict: effective_verdict.to_string(),
        summary: review.summary.clone(),
        findings: review.findings.clone(),
        payload: serde_json::to_value(review).map_err(|error| error.to_string())?,
        round: next_round,
        positive_silence,
        guillotine_triggered,
        task_hash: state.task_hash,
        receipt_id: Uuid::new_v4().to_string(),
        used: None,
    })
}

pub fn accept_budget(
    review: &BudgetReview,
    track: Track,
    max_words: usize,
    artifact: &str,
    task: &str,
    receipts: &[Receipt],
) -> Result<Receipt, String> {
    let state = SessionState::scan(receipts, artifact, task);
    check_common(
        &state,
        Chamber::Budget,
        track,
        &review.artifact_hash,
        &review.context_hash,
        &review.summary,
        &review.verdict,
        &review.findings,
        max_words,
        artifact,
        task,
    )?;
    check_prerequisites(&state, Chamber::Budget, track)?;
    Ok(Receipt {
        chamber: Chamber::Budget,
        track,
        context_hash: review.context_hash.clone(),
        artifact_hash: review.artifact_hash.clone(),
        verdict: review.verdict.to_string(),
        summary: review.summary.clone(),
        findings: review.findings.clone(),
        payload: serde_json::to_value(review).map_err(|error| error.to_string())?,
        round: 1,
        positive_silence: false,
        guillotine_triggered: false,
        task_hash: state.task_hash,
        receipt_id: Uuid::new_v4().to_string(),
        used: None,
    })
}

pub fn record_guard(
    track: Track,
    artifact: &str,
    task: &str,
    receipts: &[Receipt],
    findings: &[String],
) -> Result<Receipt, String> {
    let state = SessionState::scan(receipts, artifact, task);
    check_prerequisites(&state, Chamber::Guard, track)?;
    let verdict = if findings.is_empty() {
        Verdict::PASS
    } else {
        Verdict::BLOCKED
    };
    let summary = if findings.is_empty() {
        "Escaneo sin hallazgos".to_string()
    } else {
        format!("Escaneo con {} hallazgos", findings.len())
    };
    let context_hash = state.context_hash(Chamber::Guard, track, artifact, task);
    Ok(Receipt {
        chamber: Chamber::Guard,
        track,
        context_hash,
        artifact_hash: state.artifact_hash,
        verdict: verdict.to_string(),
        summary,
        findings: findings.to_vec(),
        payload: serde_json::json!({ "findings": findings }),
        round: 1,
        positive_silence: false,
        guillotine_triggered: false,
        task_hash: state.task_hash,
        receipt_id: Uuid::new_v4().to_string(),
        used: None,
    })
}

fn validate_human_brief(
    brief: Option<&HumanBrief>,
    track: Track,
    requires_adr: bool,
) -> Result<(), String> {
    let required = matches!(track, Track::Committee | Track::PlenaryColosseum) || requires_adr;
    let Some(brief) = brief else {
        if required {
            return Err(format!(
                "El Decreto en {} (o con requires_adr) exige human_brief completo para lectura humana",
                track.as_str()
            ));
        }
        return Ok(());
    };
    if brief.plain_summary.trim().is_empty() {
        return Err("human_brief.plain_summary no puede estar vacío".into());
    }
    let words = brief.plain_summary.split_whitespace().count();
    if words > HUMAN_BRIEF_MAX_WORDS {
        return Err(format!(
            "human_brief.plain_summary excede el límite de lectura rápida: {words} palabras (máximo {HUMAN_BRIEF_MAX_WORDS})"
        ));
    }
    if brief.top_tradeoffs.len() > HUMAN_BRIEF_MAX_TRADEOFFS {
        return Err(format!(
            "human_brief.top_tradeoffs tiene {} elementos (máximo {HUMAN_BRIEF_MAX_TRADEOFFS})",
            brief.top_tradeoffs.len()
        ));
    }
    if brief.what_you_decide.trim().is_empty() {
        return Err("human_brief.what_you_decide no puede estar vacío".into());
    }
    if track == Track::PlenaryColosseum || requires_adr {
        let has_contrast = brief
            .ceiling_vs_floor
            .as_deref()
            .is_some_and(|text| !text.trim().is_empty());
        if !has_contrast {
            return Err(
                "El Decreto en Pleno o con requires_adr exige human_brief.ceiling_vs_floor (Techo vs. Piso)"
                    .into(),
            );
        }
    }
    Ok(())
}

pub fn accept_president(
    decree: &PresidentialDecree,
    track: Track,
    max_words: usize,
    artifact: &str,
    task: &str,
    receipts: &[Receipt],
) -> Result<Receipt, String> {
    let state = SessionState::scan(receipts, artifact, task);
    check_common(
        &state,
        Chamber::President,
        track,
        &decree.artifact_hash,
        &decree.context_hash,
        &decree.summary,
        &decree.verdict,
        &decree.findings,
        max_words,
        artifact,
        task,
    )?;
    check_prerequisites(&state, Chamber::President, track)?;
    if decree.verdict == Verdict::PASS {
        if decree.plan_slug.trim().is_empty() || decree.plan_title.trim().is_empty() {
            return Err("El Decreto necesita plan_slug y plan_title para promulgar".into());
        }
        if (track == Track::PlenaryColosseum || decree.requires_adr) && decree.adr.is_none() {
            return Err(
                "El Decreto en Pleno o marcado con requires_adr exige el bloque adr completo"
                    .into(),
            );
        }
        validate_human_brief(decree.human_brief.as_ref(), track, decree.requires_adr)?;
        validate_options(decree.options.as_deref().unwrap_or_default())?;
    }
    let guillotine =
        state.debate_rounds_used >= track.max_debate_rounds() && track.max_debate_rounds() > 0;
    Ok(Receipt {
        chamber: Chamber::President,
        track,
        context_hash: decree.context_hash.clone(),
        artifact_hash: decree.artifact_hash.clone(),
        verdict: decree.verdict.to_string(),
        summary: decree.summary.clone(),
        findings: decree.findings.clone(),
        payload: serde_json::to_value(decree).map_err(|error| error.to_string())?,
        round: 1,
        positive_silence: false,
        guillotine_triggered: guillotine,
        task_hash: state.task_hash,
        receipt_id: Uuid::new_v4().to_string(),
        used: None,
    })
}

pub fn latest_decree(
    receipts: &[Receipt],
    artifact: &str,
    task: &str,
) -> Result<PresidentialDecree, String> {
    let state = SessionState::scan(receipts, artifact, task);
    let Some(receipt) = state.get(Chamber::President) else {
        return Err("No hay un Decreto vigente de Presidencia para este expediente".into());
    };
    if receipt.verdict != "PASS" {
        return Err(format!(
            "El Decreto no está aprobado (estado: {})",
            receipt.verdict
        ));
    }
    serde_json::from_value(receipt.payload.clone())
        .map_err(|error| format!("Decreto inválido en recibo: {error}"))
}

fn used_family<'a>(state: &SessionState<'a>, chamber: Chamber) -> Option<&'a str> {
    let family = state.get(chamber)?.used.as_ref()?.family.as_str();
    (family != UNKNOWN_MODEL).then_some(family)
}

fn status_from_state(state: &SessionState<'_>, track: Track) -> Status {
    let used = state.debate_rounds_used;
    let max_rounds = track.max_debate_rounds();
    let guillotine = used >= max_rounds && max_rounds > 0;
    let positive_silence = state
        .get(Chamber::Senate)
        .map(|receipt| receipt.positive_silence)
        .unwrap_or(false);

    let mut pending = Vec::with_capacity(5);
    for &chamber in required_chambers_slice(track) {
        let is_pending = match state.get(chamber) {
            Some(receipt) if receipt.verdict == "PASS" || receipt.positive_silence => false,
            Some(receipt)
                if guillotine
                    && chamber == Chamber::Senate
                    && receipt.verdict == "CHANGES_REQUESTED" =>
            {
                false
            }
            _ => true,
        };
        if is_pending {
            pending.push(chamber);
        }
    }

    let ready_for_promulgation = pending.is_empty();
    let mut warnings = Vec::new();
    let senate = state.get(Chamber::Senate);
    if guillotine && senate.is_some_and(|receipt| receipt.verdict == "BLOCKED") {
        warnings.push(
            "El Senado bloqueó la propuesta y no quedan rondas: la única salida es close.".into(),
        );
    }
    if let (Some(lower), Some(senate)) = (
        used_family(state, Chamber::LowerHouse),
        used_family(state, Chamber::Senate),
    ) {
        if lower.eq_ignore_ascii_case(senate) {
            warnings.push(format!(
                "lower_house y senate declararon la misma familia de modelos ({lower}): su acuerdo vale menos."
            ));
        }
    }
    Status {
        track,
        activates_colosseum: track.activates_colosseum(),
        debate_rounds_used: used,
        max_debate_rounds: max_rounds,
        guillotine_triggered: guillotine,
        positive_silence,
        ready_for_promulgation,
        ready_for_human_review: ready_for_promulgation,
        publication_authorized: false,
        warnings,
        pending,
    }
}

pub fn status(receipts: &[Receipt], track: Track, artifact: &str, task: &str) -> Status {
    let state = SessionState::scan(receipts, artifact, task);
    status_from_state(&state, track)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn review(chamber: Chamber, verdict: &str, payload: serde_json::Value) -> Receipt {
        Receipt {
            chamber,
            track: Track::Committee,
            context_hash: String::new(),
            artifact_hash: digest("a"),
            verdict: verdict.into(),
            summary: String::new(),
            findings: vec!["hallazgo suelto".into()],
            payload,
            round: 1,
            positive_silence: false,
            guillotine_triggered: false,
            task_hash: digest("t"),
            receipt_id: Uuid::new_v4().to_string(),
            used: None,
        }
    }

    #[test]
    fn brief_parts_are_detected_as_labelled_lines_only() {
        let full = "Objetivo: X\n- **Intocable:** Y\nlibre: Z\n## Vara: W\nEntrega : V";
        assert_eq!(missing_brief_parts(full), vec!["entrega"]);
        assert_eq!(missing_brief_parts("El objetivo es libre: sin vara"), vec!["objetivo", "intocable", "libre", "vara", "entrega"]);
        assert!(grill_required(Track::Committee) && grill_required(Track::PlenaryColosseum));
        assert!(!grill_required(Track::FastTrack) && !grill_required(Track::Urgent));
    }

    #[test]
    fn dissent_keeps_only_non_pass_objections_and_bounds_them() {
        let objections: Vec<_> = (1..=7)
            .map(|i| serde_json::json!({ "task_id": format!("T{i}"), "defect": "x".repeat(200) }))
            .collect();
        let receipts = [
            review(Chamber::Senate, "CHANGES_REQUESTED", serde_json::json!({ "objections": objections })),
            review(Chamber::Budget, "PASS", serde_json::json!({})),
        ];
        let items = dissent(&receipts, "a", "t");
        assert_eq!(items.len(), DISSENT_MAX_ITEMS);
        assert!(items.iter().all(|item| item.chars().count() == DISSENT_MAX_CHARS));
        assert!(items[0].starts_with("senate `T1`: xxx") && items[0].ends_with('…'));

        let budget_only = [review(Chamber::Budget, "BLOCKED", serde_json::json!({}))];
        assert_eq!(dissent(&budget_only, "a", "t"), vec!["budget hallazgo suelto".to_string()]);
        let all_pass = [review(Chamber::Senate, "PASS", serde_json::json!({ "objections": objections }))];
        assert!(dissent(&all_pass, "a", "t").is_empty());
    }

    #[test]
    fn baml_human_brief_word_limit_matches_rust_constant() {
        let baml = include_str!("../../baml_src/parlamento.baml");
        let expected = format!("max {HUMAN_BRIEF_MAX_WORDS} palabras");
        assert!(
            baml.contains(&expected),
            "baml_src/parlamento.baml debe declarar '{expected}' para coincidir con HUMAN_BRIEF_MAX_WORDS"
        );
    }
}
