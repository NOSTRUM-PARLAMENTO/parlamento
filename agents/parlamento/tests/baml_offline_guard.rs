use std::fs;
use std::path::Path;

use darwin_core::budget::{admit, BudgetLimits};

/// `Plan 031` B2-BUDGET / `Plan 036` W1-02:
/// Every `client<llm>` declared in any `agents/*/baml_src/` must be `OfflineEnvelope`.
/// BAML renders prompts and parses replies; it never calls a model by itself.
#[test]
fn every_baml_src_allows_only_offline_envelope_client() {
    let agents = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("agents dir")
        .to_path_buf();
    let mut found_offline = false;
    for agent in fs::read_dir(&agents).expect("read agents") {
        let baml_dir = agent.expect("agent").path().join("baml_src");
        if !baml_dir.is_dir() {
            continue;
        }
        for entry in fs::read_dir(&baml_dir).expect("read baml_src") {
            let path = entry.expect("entry").path();
            if path.extension().and_then(|e| e.to_str()) != Some("baml") {
                continue;
            }
            let text = fs::read_to_string(&path).expect("read baml file");
            for line in text.lines() {
                let trimmed = line.trim();
                if let Some(rest) = trimmed.strip_prefix("client<llm>") {
                    let name = rest
                        .split_whitespace()
                        .next()
                        .unwrap_or_default()
                        .trim_end_matches('{');
                    assert_eq!(
                        name, "OfflineEnvelope",
                        "forbidden client<llm> `{name}` in {}",
                        path.display()
                    );
                    found_offline = true;
                }
            }
        }
    }
    assert!(
        found_offline,
        "expected OfflineEnvelope client<llm> in agents/parlamento/baml_src"
    );
}

#[test]
fn zero_usd_budget_blocks_paid_spend_and_enforces_compound_limits() {
    let limits = BudgetLimits::zero_usd();
    // 0 cents within subscription token & call caps succeeds.
    assert_eq!(admit(0, 0, 0, 0, 3_668, 0, 1, &limits, false), Ok(()));
    // Any paid cent without E_EXPLICIT ticket is rejected.
    assert_eq!(
        admit(1, 0, 0, 0, 0, 0, 1, &limits, false),
        Err("explicit_ticket_required")
    );
    // Even with explicit ticket, zero_usd profile rejects paid spend.
    assert_eq!(admit(1, 0, 0, 0, 0, 0, 1, &limits, true), Err("batch"));
    // Compound max_calls and max_tokens bounds abort deterministically.
    assert_eq!(
        admit(0, 0, 0, 0, 0, limits.max_calls, 1, &limits, false),
        Err("max_calls")
    );
    let mut tighter = limits;
    tighter.max_tokens = 10_000;
    assert_eq!(
        admit(0, 0, 0, 0, 10_001, 0, 1, &tighter, false),
        Err("max_tokens")
    );
}
