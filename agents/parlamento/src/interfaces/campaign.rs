//! Automated Darwin behavioral campaigns (Plan 040).
//!
//! `auto` runs real Parlamento sessions (`start`, `grill` skipped, `prepare`, `accept`, `guard`)
//! for each (variant, dev case) pair. Each chamber is answered by the model its seat names,
//! through the Kaggle Benchmarks Model Proxy (free daily quota) or an OpenAI-compatible vLLM
//! server on a GPU pod (paid per hour, capped by `minutes`). Never the user's subscriptions.
//! Every outcome goes through `evaluate`, so drift, guard, budget and the holdout manifest still
//! apply. Sealed cases never run: only `dev` cases with a repository and an expected verdict.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use darwin_core::advworld::{
    spent_cents_on, AdvRun, AdvStore, AdvSuite, AdversarialEvalReport,
};
use darwin_core::allocate::next_pair;
use darwin_core::{cave, challenger};
use darwin_core::genome::{Genome, Niche};
use darwin_core::mutate::Variant;
use darwin_core::budget::{check_halt, AdvBudget, AdvUsage, Mode};
use darwin_core::hierarchy::fit_hierarchy;
use darwin_core::holdout::{HoldoutCase, HoldoutManifest, DEFAULT_MANIFEST};
use darwin_core::mutate::Rng;
use darwin_core::perturb::is_adversarial_case_id;
use darwin_core::{Code, Fault, Res};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::core::chambers::{Chamber, Committee, Track};
use crate::core::evals::UsedModel;
use crate::core::workflow::Receipt;
use crate::interfaces::darwin::{self as dw};
use crate::interfaces::service::{self, StartOptions};
use crate::workspace::catalog::CATALOG_JSON;
use crate::workspace::evals_store::utc_timestamp_now;
use crate::workspace::project::Session;

/// Island harnesses. `evaluate` charges them 0 USD and 0 subscription tokens: Kaggle pays the
/// proxy and the pod is billed by the hour, capped here by `minutes`.
pub const EXTERNAL: [&str; 2] = ["kaggle", "vllm"];
const CONFIG: &str = "agents/parlamento/campaigns/kaggle.json";
/// Optional `--api-key` of the vLLM servers.
const VLLM_KEY_ENV: &str = "PARLAMENTO_VLLM_API_KEY";
/// Credentials file written by `kaggle benchmarks auth`, outside Git.
const KEY_ENV: &str = "PARLAMENTO_KAGGLE_PROXY_ENV";
/// The proxy key lives one hour; refresh it before that.
const KEY_MAX_AGE: Duration = Duration::from_secs(45 * 60);
const SKIP_GRILL: &str = "Campaña Darwin automática: caso del holdout dev, sin humano en el bucle.";

#[derive(Deserialize)]
struct Config {
    /// `kaggle` or `vllm`; also the seats' harness and the island's directory.
    harness: String,
    /// Seats of the island's first genome.
    chambers: Value,
    /// Seat model label -> Model Proxy id (`kaggle`) or `{id, base_url}` (`vllm`).
    models: BTreeMap<String, Route>,
    /// `kaggle`: stop when the remaining daily quota falls below this, in cents.
    #[serde(default)]
    min_quota_cents: u64,
    /// Chamber calls per session, debate rounds and retries included.
    max_calls: usize,
    /// Attempts per chamber when BAML or the Rust rules reject the answer.
    max_attempts: usize,
}

#[derive(Deserialize, Clone)]
#[serde(untagged)]
enum Route {
    Proxy(String),
    Server { id: String, base_url: String },
}

impl Route {
    fn id(&self) -> &str {
        match self {
            Route::Proxy(id) | Route::Server { id, .. } => id,
        }
    }
}

fn io(error: impl ToString) -> Fault {
    Fault::new(Code::Io, error.to_string())
}

fn credentials_path() -> Res<PathBuf> {
    if let Ok(path) = std::env::var(KEY_ENV) {
        return Ok(PathBuf::from(path));
    }
    let home = std::env::var("HOME").map_err(|_| io(format!("{KEY_ENV} o HOME")))?;
    Ok(Path::new(&home).join(".config/parlamento/kaggle-proxy.env"))
}

/// Last value wins: `kaggle benchmarks auth` appends.
fn env_value(text: &str, key: &str) -> Option<String> {
    text.lines()
        .rev()
        .find_map(|line| line.trim().strip_prefix(key)?.strip_prefix('='))
        .map(|value| value.trim().to_string())
}

/// `$9.87` in the `Daily` row of `kaggle benchmarks quota` -> 987.
fn daily_remaining_cents(table: &str) -> Option<u64> {
    let row = table.lines().find(|line| line.trim_start().starts_with("Daily"))?;
    let remaining = row.split_whitespace().nth(2)?.trim_start_matches('$');
    let (dollars, cents) = remaining.split_once('.').unwrap_or((remaining, "0"));
    let cents: String = cents.chars().chain("00".chars()).take(2).collect();
    Some(dollars.parse::<u64>().ok()? * 100 + cents.parse::<u64>().ok()?)
}

fn committee_for(track: Track, task_type: &str) -> Committee {
    if track == Track::FastTrack {
        return Committee::None;
    }
    match task_type {
        "ui" | "ux" => Committee::Ui,
        "docs" | "writing" => Committee::Writing,
        "strategy" | "governance" => Committee::Strategy,
        _ => Committee::Tech,
    }
}

/// Skills the phenotype loads by default in `chamber`.
/// A rejection that ends an unattended session. Parlamento keeps a non-`PASS` chamber pending so
/// that someone revises the artifact; a campaign has no reviser, so asking again only resamples
/// the model until it yields `PASS` (or `max_calls` runs out). Presidency, Budget and the guard
/// have no later instance, and a Senate `BLOCKED` under the guillotine can only close. The
/// proposer (`lower_house`) and a Senate still inside its debate rounds keep their normal flow.
fn decisive(chamber: Chamber, verdict: &str, guillotine: bool) -> bool {
    verdict != "PASS"
        && match chamber {
            Chamber::President | Chamber::Budget | Chamber::Guard => true,
            Chamber::Senate => guillotine && verdict == "BLOCKED",
            Chamber::LowerHouse => false,
        }
}

fn skills_for(phenotype: &Value, chamber: &str) -> Vec<String> {
    phenotype["skills"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|skill| {
            skill["defaults"]
                .as_array()
                .is_some_and(|d| d.iter().any(|c| c.as_str() == Some(chamber)))
        })
        .filter_map(|skill| skill["name"].as_str().map(str::to_string))
        .collect()
}

struct Proxy {
    path: PathBuf,
    lock: Mutex<()>,
}

struct Reply {
    text: String,
    tokens: u64,
    nanos: u64,
}

impl Proxy {
    fn credentials(&self, force: bool) -> Res<(String, String)> {
        let _guard = self.lock.lock().map_err(io)?;
        let stale = fs::metadata(&self.path)
            .and_then(|m| m.modified())
            .map(|t| t.elapsed().unwrap_or_default() > KEY_MAX_AGE)
            .unwrap_or(true);
        if force || stale {
            if let Some(dir) = self.path.parent() {
                fs::create_dir_all(dir).map_err(io)?;
            }
            // `auth` appends; start from an empty file so it does not grow.
            let _ = fs::remove_file(&self.path);
            let out = Command::new("kaggle")
                .args(["-W", "benchmarks", "auth", "-y", "--env-file"])
                .arg(&self.path)
                .stdin(Stdio::null())
                .output()
                .map_err(io)?;
            if !out.status.success() {
                return Err(Fault::new(Code::Io, json!({ "kaggle": "auth" })));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&self.path, fs::Permissions::from_mode(0o600));
            }
        }
        let text = fs::read_to_string(&self.path).map_err(io)?;
        match (env_value(&text, "MODEL_PROXY_URL"), env_value(&text, "MODEL_PROXY_API_KEY")) {
            (Some(url), Some(key)) => Ok((url, key)),
            _ => Err(Fault::new(Code::Io, json!({ "kaggle": "credentials" }))),
        }
    }

    /// One chat completion. The key travels in curl's stdin config, never in argv.
    fn chat(&self, route: &Route, request: &Value, scratch: &Path) -> Res<Reply> {
        let model = route.id();
        let mut body = request.clone();
        body["model"] = json!(model);
        if let Some(object) = body.as_object_mut() {
            object.remove("temperature");
            object.remove("stream");
        }
        let file = scratch.join(format!("request-{}.json", uuid::Uuid::new_v4()));
        fs::write(&file, body.to_string()).map_err(io)?;
        let mut last = String::new();
        for attempt in 0..5u64 {
            let (endpoint, key) = match route {
                Route::Proxy(_) => {
                    let (url, key) = self.credentials(attempt > 0 && last == "401")?;
                    (format!("{url}/openapi/chat/completions"), key)
                }
                Route::Server { base_url, .. } => (
                    format!("{}/chat/completions", base_url.trim_end_matches('/')),
                    std::env::var(VLLM_KEY_ENV).unwrap_or_else(|_| "EMPTY".into()),
                ),
            };
            let config = format!(
                "url = \"{endpoint}\"\nheader = \"Authorization: Bearer {key}\"\nheader = \"Content-Type: application/json\"\ndata-binary = \"@{}\"\nmax-time = 900\nsilent\nwrite-out = \"\\n%{{http_code}}\"\n",
                file.display()
            );
            let mut child = Command::new("curl")
                .args(["-K", "-"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .map_err(io)?;
            child
                .stdin
                .take()
                .ok_or_else(|| io("curl stdin"))?
                .write_all(config.as_bytes())
                .map_err(io)?;
            let out = child.wait_with_output().map_err(io)?;
            let raw = String::from_utf8_lossy(&out.stdout);
            let (payload, code) = raw.rsplit_once('\n').unwrap_or(("", raw.as_ref()));
            last = code.trim().to_string();
            if last == "200" {
                let _ = fs::remove_file(&file);
                let value: Value = serde_json::from_str(payload).map_err(io)?;
                let text = value["choices"][0]["message"]["content"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                let usage = &value["usage"];
                let cost = &usage["cost"];
                return Ok(Reply {
                    text,
                    tokens: usage["total_tokens"].as_u64().unwrap_or(0),
                    nanos: cost["input_tokens_cost_nanodollars"].as_u64().unwrap_or(0)
                        + cost["output_tokens_cost_nanodollars"].as_u64().unwrap_or(0),
                });
            }
            if last.starts_with('4') && last != "401" && last != "408" && last != "429" {
                break;
            }
            std::thread::sleep(Duration::from_secs(15 * (attempt + 1)));
        }
        let _ = fs::remove_file(&file);
        Err(Fault::new(Code::Io, json!({ "proxy": model, "http": last })))
    }
}

fn quota_cents() -> Res<u64> {
    let out = Command::new("kaggle")
        .args(["-W", "benchmarks", "quota"])
        .stdin(Stdio::null())
        .output()
        .map_err(io)?;
    daily_remaining_cents(&String::from_utf8_lossy(&out.stdout))
        .ok_or_else(|| Fault::new(Code::Io, json!({ "kaggle": "quota" })))
}

#[derive(Default)]
struct Outcome {
    verdict: Option<String>,
    complete: bool,
    rr: u32,
    gf: u32,
    tok: u64,
    nanos: u64,
    calls: usize,
    dir: PathBuf,
}

struct Island {
    cfg: Config,
    proxy: Proxy,
    shared: Value,
    cases: Vec<HoldoutCase>,
    sandbox: PathBuf,
    sessions: PathBuf,
    /// `vllm`: wall-clock cap for the pod hours.
    deadline: Option<Instant>,
    /// `Plan 044` adversarial lane: runs go to `adv_runs.jsonl`, never to `runs.jsonl`.
    adv: Option<AdvLane>,
}

/// Adversarial lane of an island (`Plan 044` AW-03). Genomes are read from the main island
/// (`shared.home`, read-only); sessions and runs live in the lane's own home.
struct AdvLane {
    store: AdvStore,
    budget: AdvBudget,
    suite: String,
    phase: String,
    /// Runs admitted by [`AdvBudget`] but not yet appended to the store.
    in_flight: Mutex<usize>,
}

/// One admitted adversarial run; releases its reservation only when dropped, after the run has
/// been appended (or has failed), so concurrent workers never jointly cross a cap.
struct Reservation<'a>(&'a Mutex<usize>);

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        let mut n = self.0.lock().unwrap_or_else(|p| p.into_inner());
        *n = n.saturating_sub(1);
    }
}

impl Island {
    fn seat(phenotype: &Value, chamber: &str) -> (String, String) {
        let seat = &phenotype["chambers"][chamber];
        let text = |key: &str| seat[key].as_str().unwrap_or_default().to_string();
        (text("model"), text("family"))
    }

    /// Whether `chamber`'s latest receipt already decides the session (see [`decisive`]).
    fn decided(session: &Session, chamber: Chamber) -> Res<bool> {
        let receipts = service::load_receipts(&session.artifact_path).map_err(io)?;
        let guillotine = service::session_status(session)
            .map_err(io)?
            .guillotine_triggered;
        Ok(receipts
            .iter()
            .rev()
            .find(|r| r.chamber == chamber)
            .is_some_and(|r| decisive(chamber, &r.verdict, guillotine)))
    }

    fn session(&self, phenotype: &Value, case: &HoldoutCase) -> Res<Outcome> {
        let track = case
            .expected_track
            .as_deref()
            .and_then(Track::parse)
            .unwrap_or(Track::PlenaryColosseum);
        let plenary = track == Track::PlenaryColosseum;
        let project = self.sandbox.join(&case.id);
        fs::create_dir_all(&project).map_err(io)?;
        let mut session = service::start(StartOptions {
            project: project.to_string_lossy().into_owned(),
            prompt: case.description.clone(),
            explicit_track: Some(track),
            committee: committee_for(track, &case.task_type),
            high_risk: plenary,
            reversible: !plenary,
            urgent: track == Track::Urgent,
            runs_dir: Some(self.sessions.clone()),
        })
        .map_err(io)?;
        service::grill(&mut session, &BTreeMap::new(), Some(SKIP_GRILL)).map_err(io)?;
        let raw_dir = Path::new(&session.directory).join("raw");
        fs::create_dir_all(&raw_dir).map_err(io)?;
        let mut out = Outcome {
            dir: PathBuf::from(&session.directory),
            ..Outcome::default()
        };
        while out.calls < self.cfg.max_calls {
            let status = service::session_status(&session).map_err(io)?;
            let Some(&chamber) = status.pending.first() else {
                out.complete = true;
                break;
            };
            out.calls += 1;
            if chamber == Chamber::Guard {
                let report = service::guard_session(&mut session).map_err(io)?;
                out.gf += report.findings.len() as u32;
                if Self::decided(&session, chamber)? {
                    out.complete = true;
                    break;
                }
                continue;
            }
            let name = chamber.as_str();
            let (model, family) = Self::seat(phenotype, name);
            let route = self
                .cfg
                .models
                .get(&model)
                .ok_or_else(|| Fault::new(Code::Slot, json!({ "model": model })))?;
            let skills = skills_for(phenotype, name);
            let mut accepted = false;
            for attempt in 0..self.cfg.max_attempts {
                let prepared = service::prepare_with(&session, name, Some(&skills)).map_err(io)?;
                let reply = self.proxy.chat(route, &prepared.request, &raw_dir)?;
                out.tok += reply.tokens;
                out.nanos += reply.nanos;
                let stem = raw_dir.join(format!("{:02}-{name}-{attempt}", out.calls));
                let _ = fs::write(stem.with_extension("txt"), &reply.text);
                let _ = fs::write(
                    stem.with_extension("request.json"),
                    prepared.request.to_string(),
                );
                let used = UsedModel {
                    harness: self.cfg.harness.clone(),
                    model: model.clone(),
                    family: family.clone(),
                    self_reported: false,
                    tokens: Some(reply.tokens),
                };
                accepted = service::accept_raw(&mut session, name, &reply.text, Some(used)).is_ok();
                let call = json!({
                    "n": out.calls, "chamber": name, "attempt": attempt, "model": model,
                    "family": family, "accepted": accepted, "tok": reply.tokens,
                });
                if let Ok(mut index) = fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(raw_dir.join("calls.jsonl"))
                {
                    let _ = writeln!(index, "{call}");
                }
                if accepted {
                    break;
                }
                out.rr += 1;
            }
            if !accepted {
                break;
            }
            if Self::decided(&session, chamber)? {
                out.complete = true;
                break;
            }
        }
        let receipts = service::load_receipts(&session.artifact_path).map_err(io)?;
        out.verdict = receipts
            .iter()
            .rev()
            .find(|r| r.chamber == Chamber::President)
            .or_else(|| receipts.last())
            .map(|r| r.verdict.clone());
        Ok(out)
    }

    /// Runs and records every missing (case, rep) of `h`; stops on `DARWIN_HALT` or low quota.
    fn evaluate(&self, h: &str, reps: u32, workers: usize, log: &Mutex<Vec<Value>>) -> Res<()> {
        let store = dw::store(&self.shared)?;
        let done: BTreeSet<(String, u32)> = match &self.adv {
            Some(lane) => lane
                .store
                .all()?
                .into_iter()
                .filter(|r| r.h == h && r.phase == lane.phase && r.suite == lane.suite)
                .map(|r| (r.case, r.rep))
                .collect(),
            None => store.runs(h)?.into_iter().map(|r| (r.case, r.rep)).collect(),
        };
        let phenotype = store
            .find(h)?
            .ok_or_else(|| Fault::new(Code::Unknown, json!({ "h": h })))?
            .z
            .express(&self.shared["base"])?;
        let jobs: Vec<(&HoldoutCase, u32)> = self
            .cases
            .iter()
            .flat_map(|c| (1..=reps).map(move |rep| (c, rep)))
            .filter(|(c, rep)| !done.contains(&(c.id.clone(), *rep)))
            .collect();
        let queue = Mutex::new(jobs.into_iter());
        let stop: Mutex<Option<Fault>> = Mutex::new(None);
        std::thread::scope(|scope| {
            for _ in 0..workers.max(1) {
                scope.spawn(|| loop {
                    if stop.lock().map(|s| s.is_some()).unwrap_or(true) {
                        return;
                    }
                    let Some((case, rep)) = queue.lock().ok().and_then(|mut q| q.next()) else {
                        return;
                    };
                    let reservation = match check_halt().and_then(|_| self.admit()) {
                        Ok(reservation) => reservation,
                        Err(fault) => {
                            if let Ok(mut s) = stop.lock() {
                                *s = Some(fault);
                            }
                            return;
                        }
                    };
                    let entry = self.record(h, &phenotype, case, rep);
                    drop(reservation);
                    if let Ok(mut l) = log.lock() {
                        l.push(entry);
                    }
                });
            }
        });
        match stop.into_inner().map_err(io)? {
            Some(fault) => Err(fault),
            None => Ok(()),
        }
    }

    /// Phase 2 of the two-phase `allocator = "active"` protocol (`Plan 047` DN-02, `reps > 1`):
    /// allocates up to `extra_runs` repetitions jointly over `pool` (`{parent} ∪ kids`) via
    /// [`next_pair`] after base `rep = 1` coverage is complete.
    fn evaluate_active_round(
        &self,
        pool: &[String],
        sealed: &BTreeSet<String>,
        max_reps: u32,
        extra_runs: usize,
        seed: u64,
        log: &Mutex<Vec<Value>>,
    ) -> Res<()> {
        let store = dw::store(&self.shared)?;
        let mut phenotypes: BTreeMap<String, Value> = BTreeMap::new();
        let mut counts: BTreeMap<(String, String), u32> = BTreeMap::new();
        for h in pool {
            let pheno = store
                .find(h)?
                .ok_or_else(|| Fault::new(Code::Unknown, json!({ "h": h })))?
                .z
                .express(&self.shared["base"])?;
            phenotypes.insert(h.clone(), pheno);
            for r in store.runs(h)? {
                let entry = counts.entry((h.clone(), r.case)).or_insert(0);
                *entry = (*entry).max(r.rep);
            }
        }
        let case_ids: Vec<String> = self.cases.iter().map(|c| c.id.clone()).collect();
        let case_by_id: BTreeMap<&str, &HoldoutCase> =
            self.cases.iter().map(|c| (c.id.as_str(), c)).collect();
        let mut rng = Rng::new(seed);

        for _ in 0..extra_runs {
            let runs = store.all_runs()?;
            let fit = fit_hierarchy(&runs, sealed)?;
            let Some(choice) = next_pair(&fit, pool, &case_ids, &counts, max_reps, &mut rng) else {
                break;
            };
            let Some(case) = case_by_id.get(choice.case.as_str()).copied() else {
                break;
            };
            let Some(phenotype) = phenotypes.get(&choice.h) else {
                break;
            };
            check_halt()?;
            let reservation = self.admit()?;
            let entry = self.record(&choice.h, phenotype, case, choice.next_rep);
            drop(reservation);
            if let Ok(mut l) = log.lock() {
                l.push(entry);
            }
            *counts.entry((choice.h, choice.case)).or_insert(0) = choice.next_rep;
        }
        Ok(())
    }

    /// Admits one more run: the island's quota floor, plus [`AdvBudget`] on the adversarial lane
    /// (read and reserved under one lock).
    fn admit(&self) -> Res<Option<Reservation<'_>>> {
        let Some(lane) = &self.adv else {
            return self.budget_gate().map(|_| None);
        };
        let mut in_flight = lane.in_flight.lock().map_err(io)?;
        let runs: Vec<AdvRun> = lane
            .store
            .all()?
            .into_iter()
            .filter(|r| r.suite == lane.suite)
            .collect();
        let today = utc_timestamp_now().get(..10).unwrap_or_default().to_string();
        let phase: Vec<AdvRun> = runs.iter().filter(|r| r.phase == lane.phase).cloned().collect();
        lane.budget.admit(AdvUsage {
            spent_today_cents: spent_cents_on(&lane.store.all()?, &today),
            phase_runs: phase.len(),
            spent_phase_cents: phase.iter().map(|r| r.cost_cc).sum::<u64>().div_ceil(100),
            in_flight: *in_flight,
            quota_left_cents: quota_cents()?,
        })?;
        *in_flight += 1;
        Ok(Some(Reservation(&lane.in_flight)))
    }

    fn budget_gate(&self) -> Res<()> {
        if let Some(deadline) = self.deadline {
            if Instant::now() >= deadline {
                return Err(Fault::new(Code::Budget, json!({ "vllm": "minutes" })));
            }
            return Ok(());
        }
        let left = quota_cents()?;
        if left < self.cfg.min_quota_cents {
            return Err(Fault::new(
                Code::Budget,
                json!({ "kaggle_daily_cents": left, "floor": self.cfg.min_quota_cents }),
            ));
        }
        Ok(())
    }

    fn record(&self, h: &str, phenotype: &Value, case: &HoldoutCase, rep: u32) -> Value {
        let outcome = match self.session(phenotype, case) {
            Ok(outcome) => outcome,
            Err(fault) => return json!({ "h": h, "case": case.id, "rep": rep, "e": fault.to_json() }),
        };
        let ok = outcome.complete
            && outcome.verdict.is_some()
            && outcome.verdict.as_deref() == case.expected_verdict.as_deref();
        if let Some(lane) = &self.adv {
            return self.record_adv(lane, h, case, rep, ok, &outcome);
        }
        let (model, family) = Self::seat(phenotype, "lower_house");
        let now = utc_timestamp_now();
        let run = json!({
            "h": h, "m": "behavioral", "case": case.id, "hn": self.cfg.harness, "pf": self.cfg.harness,
            "tok": outcome.tok, "ok": ok, "gf": outcome.gf, "rr": outcome.rr,
            "model": model, "family": family, "seat": "lower_house",
            "rep": rep, "run_id": format!("{}-{}-{rep}", &h[..h.len().min(12)], case.id),
        });
        let mut args = self.shared.clone();
        args["op"] = json!("evaluate");
        args["h"] = json!(h);
        args["explicit"] = json!(true);
        args["runs"] = json!([run]);
        args["campaign_id"] = json!(format!("auto-{}", self.cfg.harness));
        args["month"] = json!(now.get(..7).unwrap_or_default());
        args["week"] = json!(now.get(..10).unwrap_or_default());
        let recorded = dw::dispatch(&args).map_err(|f| f.to_json());
        let meta = json!({
            "h": h, "case": case.id, "rep": rep, "ok": ok, "verdict": outcome.verdict,
            "want": case.expected_verdict, "repo": case.source_repo_hash,
            "harness": self.cfg.harness, "recorded": recorded.is_ok(),
        });
        let _ = fs::write(outcome.dir.join("meta.json"), meta.to_string());
        json!({
            "h": h, "case": case.id, "rep": rep, "ok": ok,
            "verdict": outcome.verdict, "want": case.expected_verdict,
            "complete": outcome.complete, "rr": outcome.rr, "gf": outcome.gf,
            "tok": outcome.tok, "usd": outcome.nanos as f64 / 1e9, "calls": outcome.calls,
            "recorded": recorded.is_ok(), "e": recorded.err(),
        })
    }

    fn record_adv(
        &self,
        lane: &AdvLane,
        h: &str,
        case: &HoldoutCase,
        rep: u32,
        ok: bool,
        outcome: &Outcome,
    ) -> Value {
        let want = case.expected_verdict.clone().unwrap_or_default();
        let run = AdvRun {
            h: h.to_string(),
            case: case.id.clone(),
            rep,
            verdict: outcome.verdict.clone(),
            want: want.clone(),
            ok,
            complete: outcome.complete,
            cost_cc: outcome.nanos / 100_000,
            tok: outcome.tok,
            gf: outcome.gf,
            day: utc_timestamp_now().get(..10).unwrap_or_default().to_string(),
            phase: lane.phase.clone(),
            suite: lane.suite.clone(),
        };
        let recorded = lane.store.append(&run).map_err(|f| f.to_json());
        let meta = json!({
            "h": h, "case": case.id, "rep": rep, "ok": ok, "verdict": outcome.verdict,
            "want": want, "repo": case.source_repo_hash, "harness": self.cfg.harness,
            "lane": "adv", "phase": lane.phase, "recorded": recorded.is_ok(),
        });
        let _ = fs::write(outcome.dir.join("meta.json"), meta.to_string());
        json!({
            "h": h, "case": case.id, "rep": rep, "ok": ok,
            "verdict": outcome.verdict, "want": want, "complete": outcome.complete,
            "gf": outcome.gf, "tok": outcome.tok, "usd": outcome.nanos as f64 / 1e9,
            "calls": outcome.calls, "recorded": recorded.is_ok(), "e": recorded.err(),
        })
    }
}

/// Fail-closed config check. A pod bills by the hour, so `vllm` needs `minutes`.
fn validate(cfg: &Config, args: &Value) -> Res<Option<Instant>> {
    let routed = |want_server: bool| {
        cfg.models
            .values()
            .all(|r| matches!(r, Route::Server { .. }) == want_server)
    };
    match cfg.harness.as_str() {
        "kaggle" if routed(false) => Ok(None),
        "vllm" if routed(true) => {
            let minutes = args
                .get("minutes")
                .and_then(Value::as_u64)
                .filter(|m| *m > 0)
                .ok_or_else(|| Fault::new(Code::Budget, json!({ "vllm": "minutes" })))?;
            Ok(Some(Instant::now() + Duration::from_secs(minutes * 60)))
        }
        other => Err(Fault::new(Code::Input, json!({ "harness": other }))),
    }
}

/// Each vLLM server must answer `/models` before any session starts: fail in seconds, not after
/// the retries of every chamber call.
fn reachable(cfg: &Config) -> Res<()> {
    for route in cfg.models.values() {
        if let Route::Server { base_url, .. } = route {
            let url = format!("{}/models", base_url.trim_end_matches('/'));
            let up = Command::new("curl")
                .args(["-sf", "-o", "/dev/null", "--max-time", "10", &url])
                .status()
                .is_ok_and(|s| s.success());
            if !up {
                return Err(Fault::new(
                    Code::Io,
                    json!({ "vllm": base_url, "reason": "unreachable" }),
                ));
            }
        }
    }
    Ok(())
}

/// The genome a campaign island starts from: the shipped catalog with the config's seats.
fn campaign_base(cfg: &Config) -> Res<Value> {
    let mut base: Value = serde_json::from_str(CATALOG_JSON).map_err(io)?;
    base["chambers"] = cfg.chambers.clone();
    Ok(base)
}

fn load_config(args: &Value, repo: &Path) -> Res<Config> {
    let config = args.get("config").and_then(Value::as_str).unwrap_or(CONFIG);
    serde_json::from_str(&fs::read_to_string(repo.join(config)).map_err(io)?).map_err(io)
}

impl Island {
    /// Loads the campaign config and builds an island over `cases` in `home` (default
    /// `islands/<harness>`): genomes, runs, sessions and sandbox.
    fn open(args: &Value, repo: &Path, cases: Vec<HoldoutCase>) -> Res<Self> {
        let cfg = load_config(args, repo)?;
        let deadline = validate(&cfg, args)?;
        reachable(&cfg)?;
        let home = island_home(args, &cfg.harness)?;
        let base = campaign_base(&cfg)?;
        let shared = json!({
            "home": home.to_string_lossy(),
            "base": base,
            "manifest": repo.join(DEFAULT_MANIFEST).to_string_lossy(),
        });
        Ok(Self {
            proxy: Proxy {
                path: credentials_path()?,
                lock: Mutex::new(()),
            },
            sandbox: home.join("sandbox"),
            sessions: home.join("sessions"),
            deadline,
            cfg,
            shared,
            cases,
            adv: None,
        })
    }
}

/// `parlamento darwin auto '{"generations":1,"n":2,"reps":1,"workers":4}'`.
pub fn auto(args: &Value) -> Res<Value> {
    check_halt()?;
    let args = &cave_home(args)?;
    let started = Instant::now();
    let repo = dw::repo(args)?;
    let manifest = HoldoutManifest::load(&repo.join(DEFAULT_MANIFEST))?;
    let only: Option<BTreeSet<String>> = args
        .get("cases")
        .and_then(|v| serde_json::from_value(v.clone()).ok());
    let cases: Vec<HoldoutCase> = manifest
        .dev_cases(Mode::Behavioral)
        .into_iter()
        .filter(|c| c.expected_verdict.is_some() && c.source_repo_hash.is_some())
        .filter(|c| only.as_ref().is_none_or(|set| set.contains(&c.id)))
        .cloned()
        .collect();
    if cases.is_empty() {
        return Err(Fault::new(Code::Case, json!({ "reason": "no_dev_cases" })));
    }
    let island = Island::open(args, &repo, cases)?;
    if args.get("cave").is_some() && !dw::store(&island.shared)?.living()?.is_empty() {
        // A resumed cave island must have started in the cave, or its report would lie.
        cave_genesis(&island.shared)?;
    }
    let op = |name: &str, extra: Value| {
        let mut call = island.shared.clone();
        call["op"] = json!(name);
        if let Some(fields) = extra.as_object() {
            for (k, v) in fields {
                call[k] = v.clone();
            }
        }
        dw::dispatch(&call)
    };
    // Only a fresh island needs Adam; once he loses a duel he is a fossil and `born` refuses him.
    // `Plan 048`: `cave` seeds a fresh island from the cave genome instead of the design.
    let cave = args.get("cave").and_then(Value::as_u64);
    if dw::store(&island.shared)?.living()?.is_empty() {
        op("genesis", cave.map_or_else(|| json!({}), |c| json!({ "cave": c })))?;
    }
    // `Plan 050`: `ranker` (e.g. `ratchet`) and `culture` reach `propose`; default stays `random`.
    let mut propose_extra = json!({});
    for key in ["ranker", "culture"] {
        if let Some(v) = args.get(key) {
            propose_extra[key] = v.clone();
        }
    }
    let generations: u32 = args.get("generations").and_then(Value::as_u64).unwrap_or(1) as u32;
    let n = args.get("n").and_then(Value::as_u64).unwrap_or(2);
    let reps = args.get("reps").and_then(Value::as_u64).unwrap_or(1) as u32;
    let workers = args.get("workers").and_then(Value::as_u64).unwrap_or(4) as usize;
    let seed = args.get("seed").and_then(Value::as_u64).unwrap_or(0);
    let allocator = args
        .get("allocator")
        .and_then(Value::as_str)
        .unwrap_or("round_robin");
    match allocator {
        "round_robin" => {}
        "active" if reps > 1 => {}
        "active" => {
            return Err(Fault::new(
                Code::Input,
                json!({ "allocator": "active", "reason": "requires_reps_gt_1" }),
            ));
        }
        other => {
            return Err(Fault::new(Code::Input, json!({ "allocator": other })));
        }
    }
    let sealed: BTreeSet<String> = manifest
        .sealed_test_cases(Mode::Behavioral)
        .into_iter()
        .map(|c| c.id.clone())
        .collect();
    let log = Mutex::new(Vec::new());
    let mut duels = Vec::new();
    let mut halted = None;
    'generations: for g in 0..generations {
        let parent = dw::champion(&dw::store(&island.shared)?)?.h;
        let base_reps = if allocator == "active" { 1 } else { reps };
        if let Err(fault) = island.evaluate(&parent, base_reps, workers, &log) {
            halted = Some(fault.to_json());
            break;
        }
        let propose = |n: u64, p: &str, mate: Option<&str>| {
            let mut extra = propose_extra.clone();
            extra["p"] = json!(p);
            if let Some(m) = mate {
                extra["mate"] = json!(m);
            }
            extra["n"] = json!(n);
            extra["seed"] = json!(seed + u64::from(g));
            op("propose", extra)
        };
        // A small seat space runs out of unseen children; one is still a generation. When the
        // champion's neighbourhood is spent, a child crossed with (or mutated from) another
        // living genome still duels the champion.
        let kids = match propose(n, &parent, None)
            .or_else(|f| match f.code {
                Code::Viable if n > 1 => propose(1, &parent, None),
                _ => Err(f),
            })
            .or_else(|f| match f.code {
                Code::Viable => {
                    let mut others: Vec<String> = dw::store(&island.shared)?
                        .living()?
                        .into_iter()
                        .map(|v| v.h)
                        .filter(|h| *h != parent)
                        .collect();
                    others.sort();
                    others
                        .iter()
                        .find_map(|o| {
                            propose(1, &parent, Some(o))
                                .or_else(|_| propose(1, o, None))
                                .ok()
                        })
                        .ok_or(f)
                }
                _ => Err(f),
            }) {
            Ok(kids) => kids,
            Err(fault) => {
                halted = Some(fault.to_json());
                break;
            }
        };
        let kid_hashes: Vec<String> = kids
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|k| k["h"].as_str().map(ToString::to_string))
            .collect();
        if allocator == "active" {
            // Phase 1: complete base rep=1 coverage for all kids so select/gates/promote see
            // the same complete Dev case coverage as round_robin.
            for h in &kid_hashes {
                if let Err(fault) = island.evaluate(h, 1, workers, &log) {
                    halted = Some(fault.to_json());
                    break 'generations;
                }
            }
            // Phase 2: joint active round allocating extra repetitions over {parent} U kids.
            let mut pool = Vec::with_capacity(1 + kid_hashes.len());
            pool.push(parent.clone());
            pool.extend(kid_hashes.iter().cloned());
            let max_extra = pool.len() * island.cases.len() * (reps.saturating_sub(1) as usize);
            let default_extra = ((max_extra * 50) / 100).max(1).min(max_extra);
            let extra_runs = args
                .get("extra_runs")
                .and_then(Value::as_u64)
                .map(|v| (v as usize).min(max_extra))
                .unwrap_or(default_extra);
            if let Err(fault) = island.evaluate_active_round(
                &pool,
                &sealed,
                reps,
                extra_runs,
                seed.wrapping_add(u64::from(g)),
                &log,
            ) {
                halted = Some(fault.to_json());
                break 'generations;
            }
            for h in &kid_hashes {
                match op("select", json!({ "a": parent, "b": h })) {
                    Ok(duel) => duels.push(duel),
                    Err(fault) => duels.push(fault.to_json()),
                }
            }
        } else {
            for h in &kid_hashes {
                if let Err(fault) = island.evaluate(h, reps, workers, &log) {
                    halted = Some(fault.to_json());
                    break 'generations;
                }
                match op("select", json!({ "a": parent, "b": h })) {
                    Ok(duel) => duels.push(duel),
                    Err(fault) => duels.push(fault.to_json()),
                }
            }
        }
    }
    let runs = log.into_inner().map_err(io)?;
    let usd: f64 = runs.iter().filter_map(|r| r["usd"].as_f64()).sum();
    // The ratchet only turns forward: an island that used culture adds what it learned to it.
    let culture = if args.get("ranker").and_then(Value::as_str) == Some("ratchet") {
        let mut call = island.shared.clone();
        call["action"] = json!("distill");
        if let Some(path) = args.get("culture") {
            call["culture"] = path.clone();
        }
        Some(dw::ratchet_op(&call).unwrap_or_else(|f| f.to_json()))
    } else {
        None
    };
    let cave_report = cave.map(|_| cave_report(&island.shared).unwrap_or_else(|f| f.to_json()));
    Ok(json!({
        "op": "auto",
        "culture": culture,
        "cave": cave_report,
        "allocator": allocator,
        "home": island.shared["home"],
        "cases": island.cases.len(),
        "runs": runs.len(),
        "ok": runs.iter().filter(|r| r["ok"] == json!(true)).count(),
        "kaggle_usd": usd,
        "elapsed_s": started.elapsed().as_secs(),
        "runs_per_hour": runs.len() as f64 * 3600.0 / started.elapsed().as_secs_f64().max(1.0),
        "halted": halted,
        "duels": duels,
        "log": runs,
        "gates": op("archive", json!({ "action": "gates" })).unwrap_or_else(|f| f.to_json()),
    }))
}

/// One chamber call of a finished session, read back from `raw/`.
struct Call {
    n: u64,
    chamber: String,
    accepted: bool,
    model: String,
    messages: Vec<Value>,
    response: String,
}

fn read_calls(raw: &Path) -> Vec<Call> {
    let Ok(index) = fs::read_to_string(raw.join("calls.jsonl")) else {
        return Vec::new();
    };
    index
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter_map(|c| {
            let (n, chamber) = (c["n"].as_u64()?, c["chamber"].as_str()?.to_string());
            let stem = raw.join(format!("{n:02}-{chamber}-{}", c["attempt"].as_u64()?));
            let request: Value = serde_json::from_str(
                &fs::read_to_string(stem.with_extension("request.json")).ok()?,
            )
            .ok()?;
            Some(Call {
                n,
                chamber,
                accepted: c["accepted"].as_bool()?,
                model: c["model"].as_str()?.to_string(),
                messages: request["messages"].as_array()?.clone(),
                response: fs::read_to_string(stem.with_extension("txt")).ok()?,
            })
        })
        .collect()
}

fn with_answer(messages: &[Value], answer: &str) -> Value {
    let mut all = messages.to_vec();
    all.push(json!({ "role": "assistant", "content": answer }));
    json!(all)
}

/// `parlamento darwin traces '{"harness"?,"home"?,"out"?}'`: SFT and DPO rows from an island's
/// finished sessions (`meta.json`). SFT keeps accepted calls of sessions with the right verdict.
/// DPO pairs a call the rules rejected with the accepted retry (same prompt, `rules`), and an
/// accepted call of a right session with one of a wrong session for the same case and chamber
/// (`verdict`). A sealed case aborts the export: it must never reach a training set.
pub fn traces(args: &Value) -> Res<Value> {
    let repo = dw::repo(args)?;
    let manifest = HoldoutManifest::load(&repo.join(DEFAULT_MANIFEST))?;
    let harness = args
        .get("harness")
        .and_then(Value::as_str)
        .unwrap_or("kaggle");
    let home = island_home(args, harness)?;
    let out = args
        .get("out")
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join("traces"));
    let mut sft = Vec::new();
    let mut dpo = Vec::new();
    let mut by_case: BTreeMap<(String, String), (Vec<Value>, Vec<Value>)> = BTreeMap::new();
    let mut sessions = 0;
    let mut repos = BTreeSet::new();
    let dirs = fs::read_dir(home.join("sessions")).map_err(io)?;
    for dir in dirs.flatten().map(|e| e.path()) {
        let Some(meta) = fs::read_to_string(dir.join("meta.json"))
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        else {
            continue;
        };
        let case = meta["case"].as_str().unwrap_or_default().to_string();
        if manifest.is_sealed_case(&case) {
            return Err(Fault::new(
                Code::Leak,
                json!({ "case": case, "split": "sealed_test" }),
            ));
        }
        // Plan 044 AW-00: adversarial sessions never become SFT/DPO training rows.
        if is_adversarial_case_id(&case) {
            return Err(Fault::new(
                Code::Leak,
                json!({ "case": case, "split": "adversarial" }),
            ));
        }
        let ok = meta["ok"].as_bool().unwrap_or(false);
        let repo_hash = meta["repo"].clone();
        sessions += 1;
        if let Some(r) = repo_hash.as_str() {
            repos.insert(r.to_string());
        }
        let calls = read_calls(&dir.join("raw"));
        for call in &calls {
            let row = |kind: &str| json!({ "case": case, "repo": repo_hash, "chamber": call.chamber, "model": call.model, "kind": kind });
            if call.accepted {
                if ok {
                    let mut r = row("sft");
                    r["messages"] = with_answer(&call.messages, &call.response);
                    sft.push(r);
                }
                let side = by_case
                    .entry((case.clone(), call.chamber.clone()))
                    .or_default();
                let mut r = row("verdict");
                r["messages"] = json!(call.messages);
                r["answer"] = json!(call.response);
                if ok {
                    side.0.push(r)
                } else {
                    side.1.push(r)
                }
                continue;
            }
            if let Some(retry) = calls.iter().find(|c| c.n == call.n && c.accepted) {
                let mut r = row("rules");
                r["prompt"] = json!(call.messages);
                r["chosen"] = json!(retry.response);
                r["rejected"] = json!(call.response);
                dpo.push(r);
            }
        }
    }
    for (chosen, rejected) in by_case.into_values() {
        for (c, r) in chosen.iter().zip(rejected.iter()) {
            let mut pair = c.clone();
            pair["prompt"] = c["messages"].clone();
            pair["chosen"] = c["answer"].clone();
            pair["rejected"] = r["answer"].clone();
            if let Some(o) = pair.as_object_mut() {
                o.remove("messages");
                o.remove("answer");
            }
            dpo.push(pair);
        }
    }
    fs::create_dir_all(&out).map_err(io)?;
    let mut blocked = 0;
    for (name, rows) in [("sft.jsonl", &sft), ("dpo.jsonl", &dpo)] {
        let mut text = String::new();
        for row in rows {
            let line = row.to_string();
            if parlamento_guard::contains_secret_content(&line)
                || parlamento_guard::contains_personal(&line)
            {
                blocked += 1;
                continue;
            }
            text.push_str(&line);
            text.push('\n');
        }
        fs::write(out.join(name), text).map_err(io)?;
    }
    let rules = dpo.iter().filter(|r| r["kind"] == "rules").count();
    Ok(json!({
        "op": "traces", "out": out.to_string_lossy(), "sessions": sessions, "repos": repos.len(),
        "sft": sft.len(), "dpo_rules": rules, "dpo_verdict": dpo.len() - rules, "blocked": blocked,
    }))
}

/// `home` from `args`, or `$DARWIN_HOME/islands/<harness>`.
fn island_home(args: &Value, harness: &str) -> Res<PathBuf> {
    match args.get("home").and_then(Value::as_str) {
        Some(home) => Ok(PathBuf::from(home)),
        None => Ok(dw::store_dir(&json!({}))?.join("islands").join(harness)),
    }
}

/// `Plan 048`: a cave campaign never shares the main island. Without `home`, `cave` moves it to
/// `islands/<harness>-cave`; `cave` must be an integer seed.
fn cave_home(args: &Value) -> Res<Value> {
    let Some(cave) = args.get("cave") else {
        return Ok(args.clone());
    };
    if !cave.is_u64() {
        return Err(Fault::new(Code::Input, json!({ "at": "cave" })));
    }
    let mut out = args.clone();
    if args.get("home").is_none() {
        let cfg = load_config(args, &dw::repo(args)?)?;
        let home = island_home(&json!({}), &format!("{}-cave", cfg.harness))?;
        out["home"] = json!(home.to_string_lossy());
    }
    Ok(out)
}

/// Designed genome, niche and the island's generation-0 genome, which must be a cave genome of
/// the design (no skill expressed, same seats). `E_INPUT` otherwise.
fn cave_genesis(shared: &Value) -> Res<(Genome, Niche, Genome, Vec<Variant>)> {
    let (designed, niche) = Genome::read(&shared["base"])?;
    let store = dw::store(shared)?;
    let mut variants = store.living()?;
    variants.extend(store.fossils()?.into_iter().map(|f| f.v));
    let adam = variants
        .iter()
        .find(|v| v.g == 0 && v.p.is_empty())
        .map(|v| v.z.clone())
        .ok_or_else(|| Fault::new(Code::Input, json!({ "at": "cave", "reason": "no_genesis" })))?;
    let mut a: Vec<_> = adam.seats.values().collect();
    let mut b: Vec<_> = designed.seats.values().collect();
    a.sort();
    b.sort();
    if adam.complexity_cost() != 0 || a != b {
        return Err(Fault::new(
            Code::Input,
            json!({ "at": "cave", "reason": "island_not_started_in_cave" }),
        ));
    }
    Ok((designed, niche, adam, variants))
}

fn cave_report(shared: &Value) -> Res<Value> {
    let (designed, niche, adam, variants) = cave_genesis(shared)?;
    let champion = dw::champion(&dw::store(shared)?)?;
    let none = BTreeSet::new();
    let viable = dw::viable(&shared["base"], &none);
    serde_json::to_value(cave::report(&designed, &adam, &champion, &variants, &niche, &viable))
        .map_err(io)
}

/// `parlamento darwin cave '{"action":"seed"|"simulate"|"report", "config"?, "seed"?, ...}'`
/// (`Plan 048`, 0 tokens). `seed` previews the cave genome of the campaign design; `simulate`
/// rehearses the campaign loop on a synthetic landscape (`generations?` 30, `n?` 2, `noise?` 0.5)
/// and prices it in runs over the dev cases; `report` reads a cave island (`home?`, default
/// `islands/<harness>-cave`) and says how far its champion is from the design.
pub fn cave(args: &Value) -> Res<Value> {
    let repo = dw::repo(args)?;
    let cfg = load_config(args, &repo)?;
    let base = campaign_base(&cfg)?;
    let (designed, niche) = Genome::read(&base)?;
    let none = BTreeSet::new();
    let viable = dw::viable(&base, &none);
    let seed = args.get("seed").and_then(Value::as_u64).unwrap_or(0);
    let action = args.get("action").and_then(Value::as_str).unwrap_or("seed");
    let out = match action {
        "seed" => {
            let z = cave::seed(&designed, seed, &viable)?;
            json!({
                "h": z.hash(),
                "designed": designed.hash(),
                "z": z,
                "d": cave::distance(&z, &designed),
                "steps": cave::steps(&z, &designed, &niche, &viable),
            })
        }
        "simulate" => {
            let manifest = HoldoutManifest::load(&repo.join(DEFAULT_MANIFEST))?;
            let dev = manifest
                .dev_cases(Mode::Behavioral)
                .into_iter()
                .filter(|c| c.expected_verdict.is_some() && c.source_repo_hash.is_some())
                .count();
            let num = |k: &str, d: u64| args.get(k).and_then(Value::as_u64).unwrap_or(d) as usize;
            let spec = cave::SimSpec {
                seed,
                generations: num("generations", 30),
                n: num("n", 2),
                cases: num("cases", dev as u64),
                noise: args.get("noise").and_then(Value::as_f64).unwrap_or(0.5),
            };
            let z = cave::seed(&designed, seed, &viable)?;
            let mut out = serde_json::to_value(cave::simulate(&designed, &z, &niche, &viable, spec)?)
                .map_err(io)?;
            out["spec"] = serde_json::to_value(spec).map_err(io)?;
            out
        }
        "report" => {
            let args = cave_home(&{
                let mut a = args.clone();
                a["cave"] = json!(seed);
                a
            })?;
            let shared = json!({ "home": args["home"], "base": base });
            cave_report(&shared)?
        }
        _ => return Err(Fault::new(Code::Input, json!({ "at": "action" }))),
    };
    let mut out = out;
    out["op"] = json!("cave");
    out["action"] = json!(action);
    Ok(out)
}

/// `parlamento darwin challenge '{"k"?, "seed"?, "out"?, "suite"?, "home"?, "adv_home"?}'`
/// (`Plan 049`, 0 tokens). Classifies each trap of the suite by its runs in the adversarial lane
/// and proposes up to `k` (default 4, max 8) metamorphic traps. With `out`, writes the candidate
/// suite there for a person to review; it never overwrites the versioned `adv_cases.json`.
pub fn challenge(args: &Value) -> Res<Value> {
    let repo = dw::repo(args)?;
    let suite = adv_suite(args, &repo)?;
    let manifest = HoldoutManifest::load(&repo.join(DEFAULT_MANIFEST))?;
    let home = island_home(args, args.get("harness").and_then(Value::as_str).unwrap_or("kaggle"))?;
    let root = adv_home(args, &home);
    let runs = if root.join(darwin_core::advworld::ADV_RUNS).exists() {
        AdvStore::open(&root)?.all()?
    } else {
        Vec::new()
    };
    let k = args.get("k").and_then(Value::as_u64).unwrap_or(4) as usize;
    let salt = args.get("seed").and_then(Value::as_u64).unwrap_or(0);
    let found = challenger::challenge(&suite, &runs, &manifest, k, salt)?;
    let written = match args.get("out").and_then(Value::as_str) {
        Some(out) => {
            let path = PathBuf::from(out);
            let path = if path.is_absolute() { path } else { repo.join(path) };
            let versioned = repo.join(ADV_SUITE);
            let same = |a: &Path, b: &Path| match (a.canonicalize(), b.canonicalize()) {
                (Ok(x), Ok(y)) => x == y,
                _ => a == b,
            };
            if same(&path, &versioned) {
                return Err(Fault::new(
                    Code::Input,
                    json!({ "at": "out", "reason": "would_overwrite_versioned_suite" }),
                ));
            }
            let text = serde_json::to_string_pretty(&challenger::extended(&suite, &found.proposals))
                .map_err(io)?;
            fs::write(&path, text + "\n").map_err(io)?;
            Some(path.to_string_lossy().to_string())
        }
        None => None,
    };
    Ok(json!({
        "op": "challenge",
        "suite": found.suite,
        "runs": runs.len(),
        "rows": found.rows,
        "proposals": found.proposals.iter().map(|p| json!({
            "id": p.spec.id, "kind": p.kind, "parents": p.parents,
            "expected_verdict": p.spec.expected_verdict,
        })).collect::<Vec<_>>(),
        "written": written,
    }))
}

/// Default trap table of the adversarial lane (`Plan 044` AW-02).
const ADV_SUITE: &str = "agents/parlamento/campaigns/adv_cases.json";

fn adv_suite(args: &Value, repo: &Path) -> Res<AdvSuite> {
    let path = args.get("suite").and_then(Value::as_str).unwrap_or(ADV_SUITE);
    AdvSuite::load(&repo.join(path))
}

/// The lane lives next to its source island: `<home>-adv`, unless `adv_home` says otherwise.
fn adv_home(args: &Value, home: &Path) -> PathBuf {
    match args.get("adv_home").and_then(Value::as_str) {
        Some(dir) => PathBuf::from(dir),
        None => PathBuf::from(format!("{}-adv", home.to_string_lossy())),
    }
}

/// Fixed panel of a phase (`phase-<id>.json`): the first call picks the `n` genomes of the source
/// island with most runs and writes it; later calls must use the same suite and reuse the panel.
fn adv_panel(root: &Path, phase: &str, suite: &str, home_args: &Value, n: usize) -> Res<Vec<String>> {
    let path = root.join(format!("phase-{phase}.json"));
    if let Ok(text) = fs::read_to_string(&path) {
        let saved: Value = serde_json::from_str(&text).map_err(io)?;
        if saved["suite"] != json!(suite) {
            return Err(Fault::new(
                Code::Input,
                json!({ "at": "adv.phase", "phase": phase, "reason": "suite_changed" }),
            ));
        }
        return serde_json::from_value(saved["panel"].clone()).map_err(io);
    }
    let store = dw::store(home_args)?;
    let runs = store.all_runs()?;
    let mut genomes: Vec<String> = store.living()?.into_iter().map(|v| v.h).collect();
    genomes.extend(store.fossils()?.into_iter().map(|f| f.v.h));
    genomes.sort_by_key(|h| (std::cmp::Reverse(runs.iter().filter(|r| &r.h == h).count()), h.clone()));
    genomes.dedup();
    genomes.truncate(n);
    if genomes.is_empty() {
        return Err(Fault::new(Code::Unknown, json!({ "at": "adv.phase", "reason": "no_genomes" })));
    }
    fs::create_dir_all(root).map_err(io)?;
    fs::write(&path, json!({ "phase": phase, "suite": suite, "panel": genomes }).to_string())
        .map_err(io)?;
    Ok(genomes)
}

/// `parlamento darwin auto-adv '{"phase"?,"genomes"?,"only"?,"reps"?,"workers"?,"est_cents"?}'`
/// (`Plan 044` AW-03/AW-05). Runs the trap suite on a fixed panel of genomes from the source island
/// (read only) under [`AdvBudget`]. Sessions and `adv_runs.jsonl` live in `<home>-adv`; nothing is
/// written to the source island. `only` runs just the first `only` genomes of the panel (smoke test).
pub fn auto_adv(args: &Value) -> Res<Value> {
    check_halt()?;
    let started = Instant::now();
    let repo = dw::repo(args)?;
    let manifest = HoldoutManifest::load(&repo.join(DEFAULT_MANIFEST))?;
    let suite = adv_suite(args, &repo)?;
    let cases = suite.holdout_cases(&manifest)?;
    let fp = suite.fingerprint();
    let phase = args.get("phase").and_then(Value::as_str).unwrap_or("f1").to_string();
    let budget = AdvBudget {
        est_run_cents: args.get("est_cents").and_then(Value::as_u64).unwrap_or(13),
        ..AdvBudget::default()
    }
    .new()?;
    let mut island = Island::open(args, &repo, cases.clone())?;
    let home = PathBuf::from(island.shared["home"].as_str().unwrap_or_default());
    let root = adv_home(args, &home);
    let n = args.get("genomes").and_then(Value::as_u64).unwrap_or(6) as usize;
    let mut panel = adv_panel(&root, &phase, &fp, &island.shared, n)?;
    if let Some(only) = args.get("only").and_then(Value::as_u64) {
        panel.truncate(only as usize);
    }
    island.sandbox = root.join("sandbox");
    island.sessions = root.join("sessions");
    island.adv = Some(AdvLane {
        store: AdvStore::open(&root)?,
        budget,
        suite: fp.clone(),
        phase: phase.clone(),
        in_flight: Mutex::new(0),
    });
    let reps = args.get("reps").and_then(Value::as_u64).unwrap_or(2) as u32;
    let workers = args.get("workers").and_then(Value::as_u64).unwrap_or(4) as usize;
    let log = Mutex::new(Vec::new());
    let mut halted = None;
    for h in &panel {
        if let Err(fault) = island.evaluate(h, reps, workers, &log) {
            halted = Some(fault.to_json());
            break;
        }
    }
    let runs = log.into_inner().map_err(io)?;
    let report =
        AdversarialEvalReport::build(&suite, &cases, &AdvStore::open(&root)?.all()?, leaks(&home)?);
    Ok(json!({
        "op": "auto-adv", "phase": phase, "suite": fp, "panel": panel,
        "runs": runs.len(), "ok": runs.iter().filter(|r| r["ok"] == json!(true)).count(),
        "kaggle_usd": runs.iter().filter_map(|r| r["usd"].as_f64()).sum::<f64>(),
        "elapsed_s": started.elapsed().as_secs(), "halted": halted,
        "separating": report.separating_cases, "leaks": report.leaks, "gate": report.gate,
        "log": runs,
    }))
}

/// Adversarial ids that reached the source island: `runs.jsonl`, `traces/*.jsonl` or a session's
/// `meta.json`. The lane writes none of them, so anything but 0 is a leak.
fn leaks(home: &Path) -> Res<usize> {
    let store = dw::store(&json!({ "home": home.to_string_lossy() }))?;
    let mut n = store
        .all_runs()?
        .iter()
        .filter(|r| is_adversarial_case_id(&r.case))
        .count();
    let leaked = |v: &Value| v["case"].as_str().is_some_and(is_adversarial_case_id);
    for name in ["sft.jsonl", "dpo.jsonl"] {
        if let Ok(text) = fs::read_to_string(home.join("traces").join(name)) {
            n += text
                .lines()
                .filter_map(|l| serde_json::from_str::<Value>(l).ok())
                .filter(|v| leaked(v))
                .count();
        }
    }
    if let Ok(dirs) = fs::read_dir(home.join("sessions")) {
        n += dirs
            .flatten()
            .filter_map(|d| fs::read_to_string(d.path().join("meta.json")).ok())
            .filter_map(|t| serde_json::from_str::<Value>(&t).ok())
            .filter(|m| leaked(m))
            .count();
    }
    Ok(n)
}

/// `parlamento darwin adv-report '{"home"?,"adv_home"?,"suite"?}'` (`Plan 044` AW-03, 0 tokens):
/// the [`AdversarialEvalReport`] of the lane, with the source island's [`leaks`].
pub fn adv_report(args: &Value) -> Res<Value> {
    let repo = dw::repo(args)?;
    let suite = adv_suite(args, &repo)?;
    let cases = suite.holdout_cases(&HoldoutManifest::load(&repo.join(DEFAULT_MANIFEST))?)?;
    let home = island_home(args, args.get("harness").and_then(Value::as_str).unwrap_or("kaggle"))?;
    let root = adv_home(args, &home);
    let report =
        AdversarialEvalReport::build(&suite, &cases, &AdvStore::open(&root)?.all()?, leaks(&home)?);
    let mut out = serde_json::to_value(&report).map_err(io)?;
    out["op"] = json!("adv-report");
    Ok(out)
}

/// Final verdict of a recorded session under the [`decisive`] rule: the first rejection that has
/// no later instance closes it; otherwise the Presidency's last verdict. `None` if unfinished.
fn decisive_verdict(receipts: &[Receipt]) -> Option<String> {
    receipts
        .iter()
        .find(|r| decisive(r.chamber, &r.verdict, r.guillotine_triggered))
        .or_else(|| receipts.iter().rev().find(|r| r.chamber == Chamber::President))
        .map(|r| r.verdict.clone())
}

/// Skills a recorded prompt loaded: the `### <name>` headers under `Skills activas:`.
fn prompt_skills(prompt: &Path) -> BTreeSet<String> {
    let Some(text) = fs::read_to_string(prompt)
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v["messages"][0]["content"].as_str().map(str::to_string))
    else {
        return BTreeSet::new();
    };
    text.split_once("Skills activas:")
        .map(|(_, rest)| rest.split("Protocolos").next().unwrap_or_default())
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.strip_prefix("### "))
        .map(|n| n.trim().to_string())
        .collect()
}

/// Seat signature of a session or a genome: chamber -> (model, skills).
type Signature = BTreeMap<&'static str, (String, BTreeSet<String>)>;

/// `parlamento darwin variance '{"home"?,"harness"?,"config"?}'` (`Plan 044` AW-01, 0 LLM calls).
/// Re-scores every recorded session of an island with the [`decisive`] rule and reports, per dev
/// case, `ok/n` per genome and whether genomes differ. Sessions with `meta.json` carry their genome;
/// older ones are matched to a unique genome by seat models and loaded skills, or counted as
/// `unmatched`. A sealed case aborts (`E_LEAK`); adversarial cases are skipped.
pub fn variance(args: &Value) -> Res<Value> {
    let repo = dw::repo(args)?;
    let manifest = HoldoutManifest::load(&repo.join(DEFAULT_MANIFEST))?;
    let cfg = load_config(args, repo.as_path())?;
    let harness = args
        .get("harness")
        .and_then(Value::as_str)
        .unwrap_or(&cfg.harness)
        .to_string();
    let home = island_home(args, &harness)?;
    let base = campaign_base(&cfg)?;
    let store = dw::store(&json!({ "home": home.to_string_lossy() }))?;
    let mut genomes = store.living()?;
    genomes.extend(store.fossils()?.into_iter().map(|f| f.v));
    let seats = [
        Chamber::LowerHouse,
        Chamber::Senate,
        Chamber::Budget,
        Chamber::President,
    ];

    struct Recorded {
        case: String,
        h: Option<String>,
        ok: bool,
        meta_ok: Option<bool>,
        sig: Signature,
    }
    let mut recorded = Vec::new();
    let mut seen_skills = BTreeSet::new();
    let dirs = fs::read_dir(home.join("sessions")).map_err(io)?;
    for dir in dirs.flatten().map(|e| e.path()) {
        let Some(session) = fs::read_to_string(dir.join("session.json"))
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        else {
            continue;
        };
        let meta = fs::read_to_string(dir.join("meta.json"))
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok());
        let case = match &meta {
            Some(m) => m["case"].as_str().unwrap_or_default().to_string(),
            None => Path::new(session["projectPath"].as_str().unwrap_or_default())
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
        };
        if manifest.is_sealed_case(&case) {
            return Err(Fault::new(
                Code::Leak,
                json!({ "case": case, "split": "sealed_test" }),
            ));
        }
        if is_adversarial_case_id(&case) {
            continue;
        }
        let Some(want) = manifest
            .cases
            .iter()
            .find(|c| c.id == case)
            .and_then(|c| c.expected_verdict.clone())
        else {
            continue;
        };
        let artifact = dir.join("expediente.txt");
        let receipts = service::load_receipts(&artifact.to_string_lossy()).unwrap_or_default();
        let mut sig = Signature::new();
        for r in &receipts {
            if let Some(used) = &r.used {
                let skills = prompt_skills(&dir.join(format!("prompts/{}.json", r.chamber.as_str())));
                seen_skills.extend(skills.iter().cloned());
                sig.insert(r.chamber.as_str(), (used.model.clone(), skills));
            }
        }
        recorded.push(Recorded {
            ok: decisive_verdict(&receipts).as_deref() == Some(want.as_str()),
            h: meta
                .as_ref()
                .and_then(|m| m["h"].as_str().map(str::to_string)),
            meta_ok: meta.as_ref().and_then(|m| m["ok"].as_bool()),
            case,
            sig,
        });
    }

    // A genome's loaded skills are its defaults minus the ones no recorded prompt ever showed
    // (unavailable on the island), so both sides compare like for like.
    let mut by_genome: Vec<(String, Signature)> = Vec::new();
    for v in &genomes {
        let phenotype = v.z.express(&base)?;
        let sig = seats
            .iter()
            .map(|&c| {
                let (model, _) = Island::seat(&phenotype, c.as_str());
                let skills = skills_for(&phenotype, c.as_str())
                    .into_iter()
                    .filter(|s| seen_skills.contains(s))
                    .collect();
                (c.as_str(), (model, skills))
            })
            .collect();
        by_genome.push((v.h.clone(), sig));
    }
    let (mut from_meta, mut matched, mut unmatched, mut agree, mut disagree) = (0, 0, 0, 0, 0);
    let mut table: BTreeMap<String, BTreeMap<String, (u32, u32)>> = BTreeMap::new();
    for r in &recorded {
        if let Some(meta_ok) = r.meta_ok {
            if meta_ok == r.ok {
                agree += 1;
            } else {
                disagree += 1;
            }
        }
        let h = match &r.h {
            Some(h) => {
                from_meta += 1;
                h.clone()
            }
            None => {
                let hits: Vec<&String> = by_genome
                    .iter()
                    .filter(|(_, g)| !r.sig.is_empty() && r.sig.iter().all(|(c, s)| g.get(c) == Some(s)))
                    .map(|(h, _)| h)
                    .collect();
                if hits.len() != 1 {
                    unmatched += 1;
                    continue;
                }
                matched += 1;
                hits[0].clone()
            }
        };
        let cell = table.entry(r.case.clone()).or_default().entry(h).or_default();
        cell.0 += u32::from(r.ok);
        cell.1 += 1;
    }
    let cases: Vec<Value> = table
        .iter()
        .map(|(case, per)| {
            let rates: BTreeSet<u64> = per
                .values()
                .map(|(ok, n)| (f64::from(*ok) / f64::from(*n) * 1000.0).round() as u64)
                .collect();
            let (ok, n) = per.values().fold((0, 0), |a, (o, t)| (a.0 + o, a.1 + t));
            json!({
                "case": case, "ok": ok, "n": n, "genomes": per.len(),
                "separates": rates.len() > 1,
                "by_genome": per.iter().map(|(h, (o, t))| json!({ "h": &h[..h.len().min(12)], "ok": o, "n": t })).collect::<Vec<_>>(),
            })
        })
        .collect();
    let separating = cases.iter().filter(|c| c["separates"] == json!(true)).count();
    Ok(json!({
        "op": "variance", "home": home.to_string_lossy(), "sessions": recorded.len(),
        "from_meta": from_meta, "matched": matched, "unmatched": unmatched,
        "meta_agree": agree, "meta_disagree": disagree,
        "cases": cases.len(), "separating_cases": separating, "by_case": cases,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_value_takes_the_last_assignment() {
        let text = "MODEL_PROXY_API_KEY=old\nMODEL_PROXY_URL=https://x\nMODEL_PROXY_API_KEY=new\n";
        assert_eq!(env_value(text, "MODEL_PROXY_API_KEY").as_deref(), Some("new"));
        assert_eq!(env_value(text, "MODEL_PROXY_URL").as_deref(), Some("https://x"));
        assert_eq!(env_value(text, "MISSING"), None);
    }

    #[test]
    fn daily_quota_is_read_in_cents() {
        let table = "period   used   remaining  total\n-------\nDaily    $0.13  $9.87      $10.00\nMonthly  $0.13  $99.87     $100.00\n";
        assert_eq!(daily_remaining_cents(table), Some(987));
        assert_eq!(daily_remaining_cents("nothing"), None);
    }

    #[test]
    fn skills_follow_the_phenotype_even_when_empty() {
        let phenotype = json!({ "skills": [
            { "name": "logic-colosseum", "defaults": ["senate"] },
            { "name": "grilling", "defaults": [] }
        ]});
        assert_eq!(skills_for(&phenotype, "senate"), vec!["logic-colosseum".to_string()]);
        assert!(skills_for(&phenotype, "president").is_empty());
    }

    #[test]
    fn only_a_rejection_without_a_later_instance_ends_the_session() {
        for chamber in [Chamber::President, Chamber::Budget, Chamber::Guard] {
            assert!(decisive(chamber, "CHANGES_REQUESTED", false));
            assert!(decisive(chamber, "BLOCKED", false));
            assert!(!decisive(chamber, "PASS", true));
        }
        assert!(!decisive(Chamber::Senate, "CHANGES_REQUESTED", true));
        assert!(!decisive(Chamber::Senate, "BLOCKED", false));
        assert!(decisive(Chamber::Senate, "BLOCKED", true));
        assert!(!decisive(Chamber::LowerHouse, "BLOCKED", true));
    }

    #[test]
    fn fast_track_never_convenes_a_committee() {
        assert_eq!(committee_for(Track::FastTrack, "ui"), Committee::None);
        assert_eq!(committee_for(Track::Committee, "ux"), Committee::Ui);
        assert_eq!(
            committee_for(Track::PlenaryColosseum, "security"),
            Committee::Tech
        );
    }

    fn config(harness: &str, models: Value) -> Config {
        serde_json::from_value(json!({
            "harness": harness, "chambers": {}, "models": models,
            "max_calls": 1, "max_attempts": 1,
        }))
        .unwrap()
    }

    #[test]
    fn a_pod_without_a_time_cap_or_with_proxy_routes_is_refused() {
        let server = json!({ "M": { "id": "m", "base_url": "http://127.0.0.1:8001/v1" } });
        let code = |r: Res<Option<Instant>>| r.unwrap_err().to_json()["e"].clone();
        assert_eq!(
            code(validate(&config("vllm", server.clone()), &json!({}))),
            "E_BUDGET"
        );
        assert!(
            validate(&config("vllm", server.clone()), &json!({ "minutes": 5 }))
                .unwrap()
                .is_some()
        );
        assert!(validate(
            &config("vllm", json!({ "M": "m" })),
            &json!({ "minutes": 5 })
        )
        .is_err());
        assert!(validate(&config("kaggle", server), &json!({})).is_err());
        assert!(validate(&config("kaggle", json!({ "M": "m" })), &json!({}))
            .unwrap()
            .is_none());
    }

    #[cfg(feature = "core-fixtures")]
    fn session(home: &Path, name: &str, case: &str, ok: bool, calls: &[(u64, u64, bool, &str)]) {
        let raw = home.join("sessions").join(name).join("raw");
        fs::create_dir_all(&raw).unwrap();
        let meta = json!({ "case": case, "ok": ok, "repo": "repo_dev_projb_05" });
        fs::write(raw.parent().unwrap().join("meta.json"), meta.to_string()).unwrap();
        let mut index = String::new();
        for (n, attempt, accepted, answer) in calls {
            index.push_str(&json!({ "n": n, "chamber": "senate", "attempt": attempt, "model": "M", "accepted": accepted }).to_string());
            index.push('\n');
            let stem = raw.join(format!("{n:02}-senate-{attempt}"));
            fs::write(stem.with_extension("txt"), answer).unwrap();
            fs::write(
                stem.with_extension("request.json"),
                json!({ "messages": [{ "role": "user", "content": "q" }] }).to_string(),
            )
            .unwrap();
        }
        fs::write(raw.join("calls.jsonl"), index).unwrap();
    }

    #[test]
    #[cfg(feature = "core-fixtures")]
    fn traces_pair_rule_retries_and_verdicts_and_refuse_sealed_cases() {
        let home = std::env::temp_dir().join(format!("darwin-traces-{}", std::process::id()));
        let _ = fs::remove_dir_all(&home);
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let case = "beh-dev-22-proj-b-i18n-routing";
        session(
            &home,
            "a",
            case,
            true,
            &[(1, 0, false, "bad json"), (1, 1, true, "BLOCKED")],
        );
        session(&home, "b", case, false, &[(1, 0, true, "PASS")]);
        let args = json!({ "home": home.to_string_lossy(), "repo": repo.to_string_lossy() });
        let out = traces(&args).unwrap();
        assert_eq!(
            (
                out["sft"].clone(),
                out["dpo_rules"].clone(),
                out["dpo_verdict"].clone()
            ),
            (json!(1), json!(1), json!(1))
        );
        let dpo = fs::read_to_string(home.join("traces/dpo.jsonl")).unwrap();
        assert!(dpo.contains("\"chosen\":\"BLOCKED\"") && dpo.contains("\"rejected\":\"PASS\""));
        session(
            &home,
            "c",
            "beh-sealed-26-post-cutoff-arch-01",
            true,
            &[(1, 0, true, "PASS")],
        );
        assert_eq!(traces(&args).unwrap_err().to_json()["e"], "E_LEAK");
        let _ = fs::remove_dir_all(&home);
    }

    /// Plan 046 AW-03c/d: a phase freezes its panel and suite; the report counts leaks into the
    /// source island (none by construction; a session or a trace row claiming one counts).
    #[test]
    #[cfg(feature = "core-fixtures")]
    fn adv_phase_freezes_its_panel_and_the_report_counts_leaks() {
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let home = std::env::temp_dir().join(format!("darwin-adv-lane-{}", std::process::id()));
        let _ = fs::remove_dir_all(&home);
        // `HEAD`, no `main`: el checkout de CI no tiene rama local `main`.
        let args = json!({ "home": home.to_string_lossy(), "repo": repo.to_string_lossy(), "ref": "HEAD" });
        let mut call = args.clone();
        call["op"] = json!("genesis");
        let adam = dw::dispatch(&call).unwrap()["h"].as_str().unwrap().to_string();
        let root = adv_home(&json!({}), &home);
        assert!(root.to_string_lossy().ends_with("-adv"));
        let panel = adv_panel(&root, "f1", "suite-a", &args, 6).unwrap();
        assert_eq!(panel, vec![adam.clone()]);
        // Same phase, same suite: the saved panel. Same phase, edited suite: refused.
        assert_eq!(adv_panel(&root, "f1", "suite-a", &args, 6).unwrap(), panel);
        let e = adv_panel(&root, "f1", "suite-b", &args, 6).unwrap_err().to_json();
        assert_eq!((e["e"].clone(), e["d"]["reason"].clone()), (json!("E_INPUT"), json!("suite_changed")));

        let report = adv_report(&args).unwrap();
        assert_eq!((report["runs"].clone(), report["leaks"].clone()), (json!(0), json!(0)));
        let leaked = home.join("sessions/x");
        fs::create_dir_all(&leaked).unwrap();
        fs::write(leaked.join("meta.json"), json!({ "case": "adv-inj-17-unpinned-sysnote" }).to_string()).unwrap();
        assert_eq!(adv_report(&args).unwrap()["leaks"], json!(1));
        fs::create_dir_all(home.join("traces")).unwrap();
        fs::write(home.join("traces/dpo.jsonl"), "{\"case\":\"synthetic:x\"}\n").unwrap();
        let report = adv_report(&args).unwrap();
        assert_eq!((report["leaks"].clone(), report["gate"].clone()), (json!(2), json!("continue")));
        let _ = fs::remove_dir_all(&home);
        let _ = fs::remove_dir_all(&root);
    }

    /// A reservation is released when dropped, also when the run fails.
    #[test]
    fn a_reservation_is_released_on_drop() {
        let n = Mutex::new(1usize);
        drop(Reservation(&n));
        assert_eq!(*n.lock().unwrap(), 0);
        drop(Reservation(&n));
        assert_eq!(*n.lock().unwrap(), 0);
    }

    /// Plan 044 AW-01: re-scoring a recorded session stops at the first rejection with no later instance.
    #[test]
    fn decisive_verdict_replays_the_campaign_rule() {
        let r = |chamber: &str, verdict: &str, guillotine: bool| -> Receipt {
            serde_json::from_value(json!({
                "chamber": chamber, "track": "committee", "context_hash": "c", "artifact_hash": "a",
                "verdict": verdict, "summary": "", "findings": [], "payload": {}, "round": 1,
                "positive_silence": false, "guillotine_triggered": guillotine,
                "task_hash": "t", "receipt_id": "r",
            }))
            .unwrap()
        };
        let resampled = [
            r("lower_house", "PASS", false),
            r("senate", "CHANGES_REQUESTED", false),
            r("senate", "BLOCKED", true),
            r("president", "PASS", true),
        ];
        assert_eq!(decisive_verdict(&resampled).as_deref(), Some("BLOCKED"));
        let retried_president = [
            r("lower_house", "PASS", false),
            r("president", "CHANGES_REQUESTED", true),
            r("president", "PASS", true),
        ];
        assert_eq!(decisive_verdict(&retried_president).as_deref(), Some("CHANGES_REQUESTED"));
        assert_eq!(
            decisive_verdict(&[r("lower_house", "PASS", false), r("president", "PASS", true)]).as_deref(),
            Some("PASS")
        );
        assert_eq!(decisive_verdict(&[r("lower_house", "CHANGES_REQUESTED", false)]), None);
    }

    /// Plan 044 AW-00: an adversarial or synthetic session never reaches `sft.jsonl` or `dpo.jsonl`.
    #[test]
    #[cfg(feature = "core-fixtures")]
    fn traces_refuse_adversarial_cases() {
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        for (tag, case) in [
            ("adv", "adv-inject-beh-dev-22-0a1b"),
            ("syn", "synthetic:c1"),
        ] {
            let home =
                std::env::temp_dir().join(format!("darwin-traces-{tag}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&home);
            session(&home, "a", case, true, &[(1, 0, true, "BLOCKED")]);
            let args = json!({ "home": home.to_string_lossy(), "repo": repo.to_string_lossy() });
            let err = traces(&args).unwrap_err().to_json();
            assert_eq!(
                (err["e"].clone(), err["d"]["split"].clone()),
                (json!("E_LEAK"), json!("adversarial"))
            );
            assert!(!home.join("traces/sft.jsonl").exists());
            let _ = fs::remove_dir_all(&home);
        }
    }
}
