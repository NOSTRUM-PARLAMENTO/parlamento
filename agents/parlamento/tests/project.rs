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
