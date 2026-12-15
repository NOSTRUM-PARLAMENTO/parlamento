use std::collections::BTreeSet;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::engine::graph_ops;
use crate::security::guard;

pub const MIN_WORKERS: usize = 2;
pub const MAX_WORKERS: usize = 4;
pub const DEFAULT_TOKEN_CEILING: u64 = 100_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerSpec {
    pub id: String,
    pub worktree: String,
    pub branch: String,
    pub token_budget: u64,
    pub task_summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckpointRequest {
    pub repo_root: PathBuf,
    pub workers: Vec<WorkerSpec>,
    pub total_tokens_used: u64,
    #[serde(default = "default_token_ceiling")]
    pub token_ceiling: u64,
    #[serde(default = "default_true")]
    pub run_guard: bool,
}

fn default_token_ceiling() -> u64 {
    DEFAULT_TOKEN_CEILING
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointBrief {
    pub status: String,
    pub workers_checked: usize,
    pub tokens_used: u64,
    pub token_ceiling: u64,
    pub check_ok: bool,
    pub guard_ok: bool,
    pub blockers: Vec<String>,
    pub decision_required: String,
}

/// Deterministic checkpoint supervisor (`Plan 016` P16-10):
/// validates 2–4 isolated worktrees, token ceiling, `parlamento check` and `parlamento guard`
/// with 0 LLM calls, producing a concise executive brief for human approval.
pub fn evaluate_checkpoint(req: &CheckpointRequest) -> CheckpointBrief {
    let mut blockers = Vec::new();

    if req.workers.is_empty() || req.workers.len() > MAX_WORKERS {
        blockers.push(format!(
            "E_SUPERVISOR_CAP: se requieren entre 1 y {MAX_WORKERS} workers aislados (recibidos: {})",
            req.workers.len()
        ));
    }

    let mut seen_worktrees = BTreeSet::new();
    let mut seen_branches = BTreeSet::new();
    for worker in &req.workers {
        let norm_wt = worker.worktree.replace('\\', "/").to_ascii_lowercase();
        if norm_wt.is_empty() || !seen_worktrees.insert(norm_wt) {
            blockers.push(format!(
                "E_WORKTREE_COLLISION: worktree duplicado o vacío en worker `{}`",
                worker.id
            ));
        }
        let norm_br = worker.branch.trim().to_string();
        if norm_br.is_empty() || !seen_branches.insert(norm_br) {
            blockers.push(format!(
                "E_WORKTREE_COLLISION: rama duplicada o vacía en worker `{}`",
                worker.id
            ));
        }
    }

    if req.total_tokens_used > req.token_ceiling {
        blockers.push(format!(
            "E_BUDGET: tokens usados ({}) superan el techo ({})",
            req.total_tokens_used, req.token_ceiling
        ));
    }

    let check_ok = match graph_ops::check_project(&req.repo_root, &[]) {
        Ok(report) if report.ok => true,
        Ok(report) => {
            blockers.push(format!(
                "E_CHECK: parlamento check falló ({} reglas fallidas)",
                report.failed
            ));
            false
        }
        Err(err) => {
            blockers.push(format!("E_CHECK: {err}"));
            false
        }
    };

    let guard_ok = if req.run_guard {
        match guard::scan(&req.repo_root, false) {
            Ok(report) if report.findings.is_empty() => true,
            Ok(report) => {
                blockers.push(format!(
                    "E_LEAK: parlamento guard detectó {} hallazgos",
                    report.findings.len()
                ));
                false
            }
            Err(err) => {
                blockers.push(format!("E_LEAK: {err}"));
                false
            }
        }
    } else {
        true
    };

    let ready = blockers.is_empty();
    let status = if ready {
        "READY_FOR_HUMAN_APPROVAL"
    } else {
        "BLOCKED"
    }
    .to_string();

    let decision_required = if ready {
        format!(
            "Aprobar integración de {} workers aislados ({}/{} tok); sin merge automático.",
            req.workers.len(),
            req.total_tokens_used,
            req.token_ceiling
        )
    } else {
        "Resolver los bloqueos deterministas antes de escalar a aprobación humana.".to_string()
    };

    CheckpointBrief {
        status,
        workers_checked: req.workers.len(),
        tokens_used: req.total_tokens_used,
        token_ceiling: req.token_ceiling,
        check_ok,
        guard_ok,
        blockers,
        decision_required,
    }
}
