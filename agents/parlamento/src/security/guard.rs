use std::path::Path;

pub use crate::baml_client::types::{GuardFinding, GuardKind, GuardReport, Verdict};
pub use parlamento_guard::{contains_personal, contains_secret_content, is_secret_name};

pub fn scan(root: &Path, publish: bool) -> Result<GuardReport, String> {
    Ok(report(parlamento_guard::scan(root, publish)?))
}

/// A session only sends its task and artifact to models, so the guard scans only that text.
/// Legacy session artifacts that stored the session's own `projectPath` field do not trigger a
/// personal-path false positive when the field matches `session_project_path` verbatim.
pub fn scan_session(task: &str, artifact: &str, session_project_path: Option<&str>) -> GuardReport {
    let mut raw = parlamento_guard::scan_text("task", task);
    let sanitized_artifact = strip_own_project_path(artifact, session_project_path);
    raw.extend(parlamento_guard::scan_text("artifact", &sanitized_artifact));
    report(raw)
}

fn strip_own_project_path<'a>(artifact: &'a str, session_project_path: Option<&str>) -> std::borrow::Cow<'a, str> {
    let Some(expected) = session_project_path else {
        return std::borrow::Cow::Borrowed(artifact);
    };
    let Ok(mut value) = serde_json::from_str::<serde_json::Value>(artifact) else {
        return std::borrow::Cow::Borrowed(artifact);
    };
    let Some(obj) = value.as_object_mut() else {
        return std::borrow::Cow::Borrowed(artifact);
    };
    if obj.get("projectPath").and_then(|v| v.as_str()) == Some(expected) {
        obj.remove("projectPath");
        if let Ok(serialized) = serde_json::to_string(&value) {
            return std::borrow::Cow::Owned(serialized);
        }
    }
    std::borrow::Cow::Borrowed(artifact)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_session_ignores_legacy_matching_project_path_only() {
        let project = concat!("/ho", "me/dev/core");
        let artifact = serde_json::json!({
            "projectPath": project,
            "scope": "root"
        })
        .to_string();
        let report = scan_session("Evaluar idea de radar", &artifact, Some(project));
        assert_eq!(report.verdict, Verdict::PASS);
        assert!(report.findings.is_empty());
    }

    #[test]
    fn scan_session_blocks_mismatched_or_extra_personal_paths() {
        let project = concat!("/ho", "me/dev/core");
        let other = concat!("/ho", "me/other/core");
        let mismatched = serde_json::json!({
            "projectPath": other,
            "scope": "root"
        })
        .to_string();
        let report = scan_session("Evaluar idea", &mismatched, Some(project));
        assert_eq!(report.verdict, Verdict::BLOCKED);

        let leaked_in_body = serde_json::json!({
            "projectPath": project,
            "note": concat!("archivo en /ho", "me/dev/secret.txt")
        })
        .to_string();
        let report = scan_session("Evaluar idea", &leaked_in_body, Some(project));
        assert_eq!(report.verdict, Verdict::BLOCKED);

        let leaked_in_task = scan_session(
            concat!("Revisar /ho", "me/dev/core/README.md"),
            r#"{"projectName":"core"}"#,
            Some(project),
        );
        assert_eq!(leaked_in_task.verdict, Verdict::BLOCKED);
    }

    #[test]
    fn scan_session_without_session_project_path_blocks_any_personal_project_path() {
        let project = concat!("/ho", "me/dev/core");
        let artifact = serde_json::json!({
            "projectPath": project,
            "scope": "root"
        })
        .to_string();
        let report = scan_session("Evaluar idea", &artifact, None);
        assert_eq!(report.verdict, Verdict::BLOCKED);
        assert!(report
            .findings
            .iter()
            .any(|finding| finding.kind == GuardKind::PERSONAL && finding.path == "artifact"));
    }

    #[test]
    fn scan_session_blocks_project_path_with_extra_subpath_or_suffix() {
        let project = concat!("/ho", "me/dev/core");
        for candidate in [
            concat!("/ho", "me/dev/core/subdir"),
            concat!("/ho", "me/dev/core-copy"),
            concat!("/ho", "me/dev/core/"),
        ] {
            let artifact = serde_json::json!({
                "projectPath": candidate,
                "scope": "root"
            })
            .to_string();
            let report = scan_session("Evaluar idea", &artifact, Some(project));
            assert_eq!(
                report.verdict,
                Verdict::BLOCKED,
                "un projectPath que solo comparte prefijo debe bloquearse: {candidate}"
            );
        }
    }

    #[test]
    fn scan_session_scans_non_object_or_invalid_json_raw() {
        let project = concat!("/ho", "me/dev/core");
        let artifacts = [
            // Array JSON válido: no es objeto, se escanea crudo.
            serde_json::json!([{ "projectPath": project }]).to_string(),
            // Cadena JSON válida con la ruta.
            serde_json::json!(project).to_string(),
            // JSON inválido (truncado) que contiene la ruta.
            format!("{{\"projectPath\": \"{project}\""),
            // Texto plano.
            format!("projectPath={project}"),
        ];
        for artifact in &artifacts {
            let report = scan_session("Evaluar idea", artifact, Some(project));
            assert_eq!(
                report.verdict,
                Verdict::BLOCKED,
                "un expediente no objeto o inválido debe escanearse crudo: {artifact}"
            );
        }
    }
}
