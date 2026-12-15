#![cfg(feature = "core-fixtures")]

use std::path::Path;

use parlamento::engine::supervisor::{
    evaluate_checkpoint, CheckpointRequest, WorkerSpec, DEFAULT_TOKEN_CEILING, MAX_WORKERS,
};

fn repo_root() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn worker(id: &str, wt: &str, branch: &str) -> WorkerSpec {
    WorkerSpec {
        id: id.into(),
        worktree: wt.into(),
        branch: branch.into(),
        token_budget: 20_000,
        task_summary: format!("Subtarea {id}"),
    }
}

#[test]
#[cfg(feature = "core-fixtures")]
fn p16_10_supervisor_passes_on_clean_isolated_workers_within_ceiling() {
    let req = CheckpointRequest {
        repo_root: repo_root(),
        workers: vec![
            worker("w1", "C:/wt/task-1", "feat/task-1"),
            worker("w2", "C:/wt/task-2", "feat/task-2"),
        ],
        total_tokens_used: 35_000,
        token_ceiling: DEFAULT_TOKEN_CEILING,
        run_guard: true,
    };
    let brief = evaluate_checkpoint(&req);
    assert_eq!(brief.status, "READY_FOR_HUMAN_APPROVAL", "blockers: {:?}", brief.blockers);
    assert!(brief.check_ok);
    assert!(brief.guard_ok);
    assert!(brief.blockers.is_empty());
    assert_eq!(brief.workers_checked, 2);
}

#[test]
fn p16_10_supervisor_blocks_over_4_workers_worktree_collision_and_budget_overflow() {
    let workers: Vec<WorkerSpec> = (0..=MAX_WORKERS)
        .map(|i| worker(&format!("w{i}"), "C:/wt/shared", "feat/same"))
        .collect();
    let req = CheckpointRequest {
        repo_root: repo_root(),
        workers,
        total_tokens_used: DEFAULT_TOKEN_CEILING + 1,
        token_ceiling: DEFAULT_TOKEN_CEILING,
        run_guard: false,
    };
    let brief = evaluate_checkpoint(&req);
    assert_eq!(brief.status, "BLOCKED");
    assert!(brief.blockers.iter().any(|b| b.starts_with("E_SUPERVISOR_CAP:")));
    assert!(brief.blockers.iter().any(|b| b.starts_with("E_WORKTREE_COLLISION:")));
    assert!(brief.blockers.iter().any(|b| b.starts_with("E_BUDGET:")));
}
