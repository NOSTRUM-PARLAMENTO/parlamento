use std::fs;

use parlamento::core::chambers::{Committee, Track};
use parlamento::workspace::project::{start_session, EntryKind, SessionRules};

#[test]
fn prepares_a_bounded_session_with_parliamentary_rules() {
    let root = std::env::temp_dir().join(format!("parlamento-project-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("project").join("nested")).unwrap();
    let project = root.join("project");
    let private_content = format!("contenido-privado-{}", std::process::id());
    for name in ["AGENTS.md", "CLAUDE.md", "MEMORY.md", "package.json", ".env"] {
        fs::write(project.join(name), &private_content).unwrap();
    }
    let session = start_session(
        project.to_str().unwrap(),
        "Preparar el cambio",
        root.join("sessions").to_str().unwrap(),
        SessionRules::for_track(Track::PlenaryColosseum, Committee::Strategy),
    )
    .unwrap();
    assert_eq!(session.state, "awaiting_lower_house");
    assert_eq!(session.rules.track, Track::PlenaryColosseum);
    assert_eq!(session.rules.max_debate_rounds, 2);
    assert!(session
        .inventory
        .entries
        .iter()
        .any(|entry| entry.name == "nested" && entry.kind == EntryKind::Directory));
    assert!(!fs::read_to_string(&session.artifact_path)
        .unwrap()
        .contains(&private_content));
    let _ = fs::remove_dir_all(&root);
}

fn git(repo: &std::path::Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(repo)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

/// Un agente no arranca sobre cambios sin commit sin que la sesión lo diga: `checkpoint` lista
/// las rutas (con untracked), y un árbol limpio no lleva `checkpoint`.
#[test]
fn start_reports_a_checkpoint_when_the_project_has_uncommitted_changes() {
    let root = std::env::temp_dir().join(format!("parlamento-checkpoint-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let project = root.join("project");
    fs::create_dir_all(&project).unwrap();
    git(&project, &["init", "-q", "-b", "main"]);
    for (key, value) in [
        ("user.email", "me@dakuar.com"),
        ("user.name", "Checkpoint Test"),
        ("commit.gpgsign", "false"),
    ] {
        git(&project, &["config", key, value]);
    }
    fs::write(project.join("a.txt"), "uno\n").unwrap();
    git(&project, &["add", "a.txt"]);
    git(&project, &["commit", "-q", "-m", "seed"]);
    let start = |n: &str| {
        start_session(
            project.to_str().unwrap(),
            "Preparar el cambio",
            root.join(n).to_str().unwrap(),
            SessionRules::for_track(Track::FastTrack, Committee::None),
        )
        .unwrap()
    };

    assert!(start("clean").checkpoint.is_none());

    fs::write(project.join("a.txt"), "dos\n").unwrap();
    fs::write(project.join("nuevo.txt"), "sin seguimiento\n").unwrap();
    let session = start("dirty");
    let checkpoint = session.checkpoint.expect("checkpoint con cambios sin commit");
    assert_eq!(checkpoint.total, 2);
    assert_eq!(checkpoint.files, vec!["a.txt".to_string(), "nuevo.txt".to_string()]);
    assert!(checkpoint.hint.contains("antes de lanzar un agente"));
    let artifact = fs::read_to_string(&session.artifact_path).unwrap();
    assert!(!artifact.contains("checkpoint"), "el checkpoint no llega al expediente de las cámaras");
    let _ = fs::remove_dir_all(&root);
}
