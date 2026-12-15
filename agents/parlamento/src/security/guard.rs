use std::path::Path;

pub use crate::baml_client::types::{GuardFinding, GuardKind, GuardReport, Verdict};
pub use parlamento_guard::{contains_personal, contains_secret_content, is_secret_name};

pub fn scan(root: &Path, publish: bool) -> Result<GuardReport, String> {
    Ok(report(parlamento_guard::scan(root, publish)?))
}

/// A session only sends its task and artifact to models, so the guard scans only that text.
pub fn scan_session(task: &str, artifact: &str) -> GuardReport {
    let mut raw = parlamento_guard::scan_text("task", task);
    raw.extend(parlamento_guard::scan_text("artifact", artifact));
    report(raw)
}

fn report(raw: Vec<parlamento_guard::Finding>) -> GuardReport {
    let findings = raw
        .into_iter()
        .map(|item| GuardFinding {
            kind: match item.kind {
                parlamento_guard::FindingKind::Secret => GuardKind::SECRET,
                parlamento_guard::FindingKind::Personal => GuardKind::PERSONAL,
                parlamento_guard::FindingKind::Context => GuardKind::CONTEXT,
            },
            path: item.path,
            detail: item.detail,
        })
        .collect::<Vec<_>>();
    let verdict = if findings.is_empty() {
        Verdict::PASS
    } else {
        Verdict::BLOCKED
    };
    GuardReport { verdict, findings }
}

pub fn finding_lines(findings: &[GuardFinding]) -> Vec<String> {
    findings
        .iter()
        .map(|finding| {
            let kind = match finding.kind {
                GuardKind::SECRET => "secreto",
                GuardKind::PERSONAL => "personal",
                GuardKind::CONTEXT => "contexto",
            };
            format!("{kind}: {} ({})", finding.path, finding.detail)
        })
        .collect()
}
