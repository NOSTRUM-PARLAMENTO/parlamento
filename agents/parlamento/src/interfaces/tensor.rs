//! `ranker=tensor` for `darwin propose` (`Plan 045` T43-05a).
//!
//! Darwin Tensor is a PyTorch PFN, so Rust runs `scripts/darwin-tensor/rank.py` as a child
//! process. Rust picks what it sees (Dev behavioral runs only, never sealed or adversarial
//! cases), bounds its time, and checks its answer; any failure is an `Err` the caller turns
//! into a fallback ranker. The model only orders children: promotion and the rules stay here.

use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use darwin_core::genome::Genome;
use darwin_core::mutate::Variant;
use darwin_core::store::Store;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::darwin::repo;

pub const PY_ENV: &str = "DARWIN_TENSOR_PY";
pub const CKPT_ENV: &str = "DARWIN_TENSOR_CKPT";
pub const TIMEOUT_ENV: &str = "DARWIN_TENSOR_TIMEOUT_MS";
const DEFAULT_TIMEOUT_MS: u64 = 30_000;
const SKILL: &str = "logic-colosseum";

fn seats_json(z: &Genome) -> (Value, Vec<String>) {
    let seats = z
        .seats
        .iter()
        .map(|(k, s)| (k.clone(), json!({ "m": s.model, "f": s.family })))
        .collect::<serde_json::Map<_, _>>();
    let flags = z.expr.get(SKILL).map(|c| c.iter().cloned().collect()).unwrap_or_default();
    (Value::Object(seats), flags)
}

fn python() -> Result<PathBuf, String> {
    if let Ok(p) = std::env::var(PY_ENV) {
        return Ok(PathBuf::from(p));
    }
    let home = std::env::var("HOME").map_err(|_| "no_python".to_string())?;
    Ok(PathBuf::from(home).join(".venvs/darwin-tensor/bin/python"))
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let bytes = std::fs::read(path).map_err(|_| "checkpoint_unreadable".to_string())?;
    Ok(Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect())
}

/// Scores every child of `brood` with Darwin Tensor. Returns `(hash, p_ok)` per child and the
/// checkpoint's sha256, or the reason it could not (the caller falls back and reports it).
pub(crate) fn rank(
    args: &Value,
    store: &Store,
    sealed: &BTreeSet<String>,
    brood: &[Variant],
) -> Result<(Vec<(String, f64)>, String), String> {
    let ckpt = args
        .get("checkpoint")
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .or_else(|| std::env::var(CKPT_ENV).ok().map(PathBuf::from))
        .ok_or("no_checkpoint")?;
    let sha = sha256_file(&ckpt)?;
    let script = repo(args)
        .map_err(|_| "no_repo".to_string())?
        .join("scripts/darwin-tensor/rank.py");

    let mut runs = Vec::new();
    for r in store.dev_behavioral_runs(sealed).map_err(|_| "store".to_string())? {
        let Some(repo) = r.repo.clone() else { continue };
        let Some(v) = store.find(&r.h).map_err(|_| "store".to_string())? else { continue };
        let (seats, flags) = seats_json(&v.z);
        runs.push(json!({
            "h": r.h, "case": r.case, "repo": repo, "ok": r.ok, "tok": r.tok,
            "seats": seats, "flags": flags,
        }));
    }
    if runs.is_empty() {
        return Err("no_dev_runs".to_string());
    }
    let kids: Vec<Value> = brood
        .iter()
        .map(|v| {
            let (seats, flags) = seats_json(&v.z);
            json!({ "h": v.h, "seats": seats, "flags": flags })
        })
        .collect();
    let payload = json!({ "checkpoint": ckpt, "runs": runs, "brood": kids }).to_string();

    let mut child = Command::new(python()?)
        .arg("-I")
        .arg(&script)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "spawn".to_string())?;
    let mut stdout = child.stdout.take().ok_or("spawn")?;
    let reader = std::thread::spawn(move || {
        let mut buf = String::new();
        let _ = stdout.read_to_string(&mut buf);
        buf
    });
    if let Some(mut stdin) = child.stdin.take() {
        // A child that exits early closes the pipe; its exit status reports why.
        let _ = stdin.write_all(payload.as_bytes());
    }
    let limit = Duration::from_millis(
        std::env::var(TIMEOUT_ENV)
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(DEFAULT_TIMEOUT_MS),
    );
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() < limit => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("timeout".to_string());
            }
        }
    };
    let out = reader.join().map_err(|_| "read".to_string())?;
    if !status.success() {
        return Err("exit".to_string());
    }
    parse(&out, brood).map(|scores| (scores, sha))
}

/// Accepts only `{"scores":[{"h","p"}]}` covering each child exactly once with `p` in `[0, 1]`.
fn parse(out: &str, brood: &[Variant]) -> Result<Vec<(String, f64)>, String> {
    let v: Value = serde_json::from_str(out).map_err(|_| "bad_json".to_string())?;
    let scores = v.get("scores").and_then(Value::as_array).ok_or("bad_json")?;
    let expected: BTreeSet<&str> = brood.iter().map(|v| v.h.as_str()).collect();
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(scores.len());
    for s in scores {
        let h = s.get("h").and_then(Value::as_str).ok_or("bad_json")?;
        let p = s.get("p").and_then(Value::as_f64).ok_or("bad_json")?;
        if !expected.contains(h) || !seen.insert(h.to_string()) {
            return Err("foreign_hash".to_string());
        }
        if !p.is_finite() || !(0.0..=1.0).contains(&p) {
            return Err("bad_p".to_string());
        }
        out.push((h.to_string(), p));
    }
    if seen.len() != expected.len() {
        return Err("missing_hash".to_string());
    }
    Ok(out)
}
