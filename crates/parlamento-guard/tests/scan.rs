use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use parlamento_guard::{contains_personal, contains_secret_content, scan, scan_text, FindingKind};

const BLOCK: usize = 262_144;
static NEXT: AtomicU32 = AtomicU32::new(0);

struct Scratch(PathBuf);

impl Scratch {
    fn new(bytes: &[u8]) -> Self {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("guard-scan-{}-{id}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("f.txt"), bytes).unwrap();
        Self(dir)
    }

    fn kinds(&self) -> Vec<FindingKind> {
        let found = scan(&self.0, false).unwrap();
        found.into_iter().map(|item| item.kind).collect()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn token() -> String {
    format!("ghp{}{}", "_", "x".repeat(36))
}

#[test]
fn short_marker_does_not_hide_a_later_token() {
    let text = format!("prefijo ghp_ corto\n{}", token());
    assert!(contains_secret_content(&text));
    assert!(!contains_secret_content("prefijo ghp_ corto"));
}

#[test]
fn finds_tokens_at_any_offset() {
    for start in [BLOCK - 5000, BLOCK - 20, BLOCK - 1, BLOCK, BLOCK + 1, 3 * BLOCK + 7] {
        let mut text = "a ".repeat(start / 2 + 1);
        text.truncate(start);
        text.push(' ');
        text.push_str(&token());
        text.push_str(&" b".repeat(BLOCK));
        let kinds = Scratch::new(text.as_bytes()).kinds();
        assert_eq!(kinds, [FindingKind::Secret], "offset {start}");
    }
}

#[test]
fn finds_a_token_inside_a_run_without_spaces() {
    let text = format!("{}.{}.{}", "a".repeat(BLOCK - 10), token(), "b".repeat(BLOCK));
    assert_eq!(Scratch::new(text.as_bytes()).kinds(), [FindingKind::Secret]);
}

#[test]
fn noreply_address_on_a_block_edge_is_not_personal() {
    for back in 0..40 {
        let mut text = " ".repeat(BLOCK - 40 + back);
        text.push_str("autor@users.noreply.github.com ");
        text.push_str(&"b ".repeat(10_000));
        assert_eq!(Scratch::new(text.as_bytes()).kinds(), [], "back {back}");
    }
}

#[test]
fn decodes_utf16_with_bom_and_skips_other_binaries() {
    let units: Vec<u16> = token().encode_utf16().collect();
    let mut le = vec![0xFF, 0xFE];
    le.extend(units.iter().flat_map(|unit| unit.to_le_bytes()));
    let mut be = vec![0xFE, 0xFF];
    be.extend(units.iter().flat_map(|unit| unit.to_be_bytes()));
    assert_eq!(Scratch::new(&le).kinds(), [FindingKind::Secret]);
    assert_eq!(Scratch::new(&be).kinds(), [FindingKind::Secret]);

    let mut binary = vec![0u8];
    binary.extend(token().bytes());
    assert_eq!(Scratch::new(&binary).kinds(), []);
}

#[test]
fn context_imports_are_not_emails() {
    assert!(!contains_personal("'a\\n@MEMORY.md'"));
    assert!(contains_personal(&format!("persona{}OTRO.md", "@")));
    assert!(contains_personal(&format!("persona{}ejemplo.com", "@")));
}

#[test]
fn detects_personal_paths_and_at_patterns_while_allowing_noreply() {
    assert!(contains_personal(concat!("/Us", "ers/alguien/proyecto")));
    assert!(contains_personal(concat!("/ho", "me/alguien/proyecto")));
    assert!(contains_personal(concat!("C:", "\\", "Us", "ers\\alguien")));
    assert!(contains_personal(concat!("logo", "@2x", ".png")));
    assert!(contains_personal(concat!(
        "git",
        "@github.com",
        ":dueno/repo.git"
    )));
    assert!(!contains_personal(concat!(
        "autor",
        "@users.noreply",
        ".github.com"
    )));
}

#[test]
fn allows_only_the_exact_author_address() {
    let allowed = [concat!("me", "@dakuar", ".com"), concat!("ME", "@DAKUAR", ".COM")];
    for address in allowed {
        let text = format!("autor: <{address}>");
        assert!(!contains_personal(&text), "falso positivo");
        assert_eq!(scan_text("AGENTS.md", &text), Vec::new());
    }

    let others = [
        concat!("otra", "@dakuar", ".com"),
        concat!("xme", "@dakuar", ".com"),
        concat!("me", "@dakuar", ".com.evil.io"),
        concat!("me", "@mail.dakuar", ".com"),
        concat!("me+tag", "@dakuar", ".com"),
    ];
    let path = concat!("/ho", "me/alguien/proyecto");
    let mixed = [others[0], path].map(|other| (format!("{} {other}", allowed[0]), other));
    let alone = others.map(|other| (other.to_string(), other));
    for (text, other) in alone.into_iter().chain(mixed) {
        assert!(contains_personal(&text), "no detectado");
        let found = scan_text("AGENTS.md", &text);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].kind, FindingKind::Personal);
        assert!(!found[0].detail.contains(other));
    }
}

#[test]
fn rejects_allowed_addresses_without_a_whitelist_boundary() {
    let me = concat!("me", "@dakuar", ".com");
    let noreply = concat!("autor", "@users.noreply", ".github.com");
    let glues: &[(&str, &str)] = &[
        ("ZWSP", "\u{200b}"),
        ("ZWJ", "\u{200d}"),
        ("BOM", "\u{feff}"),
        ("NBSP", "\u{00a0}"),
        ("combinante", "\u{0301}"),
        ("emoji", "🙂"),
        ("ñ", "ñ"),
        ("é", "é"),
    ];
    for address in [me, noreply] {
        for (name, glue) in glues {
            for text in [format!("{glue}{address}"), format!("{address}{glue}")] {
                assert!(
                    contains_personal(&text),
                    "no detectado: {name} en {text:?}"
                );
                let found = scan_text("AGENTS.md", &text);
                assert_eq!(found.len(), 1, "hallazgos en {name}");
                assert_eq!(found[0].kind, FindingKind::Personal);
            }
        }
        assert!(contains_personal(&format!("{address}ñ")), "no detectado tras ñ");
    }

    for address in [me, noreply] {
        let contexts = [
            address.to_string(),
            format!("<{address}>"),
            format!("\"{address}\""),
            format!("`{address}`"),
            format!("({address})"),
        ];
        for text in contexts {
            assert!(!contains_personal(&text), "falso positivo: {text:?}");
            assert_eq!(scan_text("AGENTS.md", &text), Vec::new());
        }
    }
}

#[test]
fn detects_every_pattern_of_the_typescript_validator() {
    let positives = [
        format!("const key = \"AK{}{}\";", "IA", "Q".repeat(16)),
        format!("AS{}{}", "IA", "Q".repeat(16)),
        format!("token=ghp{}{}", "_", "a1".repeat(18)),
        format!("gho{}{}", "_", "a1".repeat(18)),
        format!("ghs{}{}", "_", "a1".repeat(18)),
        format!("github{}{}", "_pat_", "a1".repeat(25)),
        format!("ANTHROPIC=sk-{}{}", "ant-", "x".repeat(30)),
        format!("sk-{}", "x".repeat(32)),
        format!("AI{}{}", "za", "x".repeat(35)),
        format!("xox{}{}", "b-", "1".repeat(10)),
        format!("sk{}{}", "_live_", "x".repeat(20)),
        format!("-----BEGIN DSA {}", "PRIVATE KEY-----"),
        format!("-----BEGIN OPENSSH {}", "PRIVATE KEY-----"),
        format!("password: \"{}\"", "p".repeat(14)),
        format!("contraseña = '{}'", "p".repeat(14)),
        format!("token = \"{}\"", "p".repeat(512)),
        format!("token = \"{}\"", "p".repeat(513)),
        format!("token = \"{}\"", "p".repeat(9_000)),
    ];
    for text in &positives {
        assert!(contains_secret_content(text), "no detectado: {text}");
    }
    for text in ["console.log(x)", "password: \"corta\"", "let token = next();", "tokens: 12", "token: \"abcdefghijklmn con espacios\""] {
        assert!(!contains_secret_content(text), "falso positivo: {text}");
    }
}

#[test]
fn allows_double_dots_inside_filename() {
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("guard-slug-{}-{id}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("[...slug].tsx"), "export default function Page() { return null; }").unwrap();
    let found = scan(&dir, false).unwrap();
    let _ = fs::remove_dir_all(&dir);
    assert_eq!(found, Vec::new());
}

#[test]
fn skips_gitignored_files_in_git_repo_and_scans_unignored() {
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("guard-git-{}-{id}", std::process::id()));
    fs::create_dir_all(dir.join("logs")).unwrap();
    let init = std::process::Command::new("git")
        .arg("-C")
        .arg(&dir)
        .args(["init", "-q"])
        .status()
        .unwrap();
    assert!(init.success());
    fs::write(dir.join(".gitignore"), "logs/\n.env.local\n").unwrap();
    fs::write(dir.join("logs/ignored.txt"), token()).unwrap();
    fs::write(dir.join(".env.local"), token()).unwrap();
    fs::write(dir.join("clean.txt"), "ok\n").unwrap();
    let found = scan(&dir, false).unwrap();
    assert_eq!(found, Vec::new(), "gitignored files should be skipped");

    fs::write(dir.join("leak.txt"), token()).unwrap();
    let found = scan(&dir, false).unwrap();
    let _ = fs::remove_dir_all(&dir);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].kind, FindingKind::Secret);
    assert_eq!(found[0].path, "leak.txt");
}

#[test]
fn honors_gitignore_without_a_git_repo() {
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("guard-nogit-{}-{id}", std::process::id()));
    fs::create_dir_all(dir.join(".tools/profile")).unwrap();
    fs::write(dir.join(".gitignore"), ".env
.tools/
").unwrap();
    fs::write(dir.join(".env"), token()).unwrap();
    fs::write(dir.join(".tools/profile/LOG"), token()).unwrap();
    fs::write(dir.join("leak.txt"), token()).unwrap();
    let found = scan(&dir, false).unwrap();
    let _ = fs::remove_dir_all(&dir);
    let paths: Vec<_> = found.iter().map(|item| item.path.as_str()).collect();
    assert_eq!(paths, ["leak.txt"]);
}

#[test]
fn this_repository_has_no_findings() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let found: Vec<String> = scan(&root, false)
        .unwrap()
        .into_iter()
        .map(|item| format!("{}: {}", item.path, item.detail))
        .collect();
    assert_eq!(found, Vec::<String>::new());
}
