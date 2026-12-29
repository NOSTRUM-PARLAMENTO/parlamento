//! Equivalencia del guard optimizado (v2, sin `regex`) frente al original literal con `RegexSet`.
//! Las piezas se escriben ofuscadas con `~` (se quita en ejecución) para que el guard no las vea.

#[path = "oracle/base_guard.rs"]
mod oracle;

use std::fs;
use std::path::PathBuf;

const RAW: &[&str] = &[
    "AK~IA",
    "AS~IA",
    "ABCDEFGHIJKLMNOP",
    "QRSTUVWX",
    "gh~p_",
    "gh~o_",
    "gh~s_",
    "gh~r_",
    "gh~u_",
    "github~_pat_",
    "sk~-ant-",
    "sk~-proj-",
    "sk~-",
    "SK-",
    "AI~za",
    "aiza",
    "xo~xb-",
    "xo~xp-",
    "sk~_live_",
    "rk~_live_",
    "pk_live_",
    "-----BEGIN RSA PRIVATE ~KEY-----",
    "-----BEGIN OPENSSH PRIVATE ~KEY-----",
    "-----BEGIN PRIVATE ~KEY-----",
    "api~_key",
    "api~-key",
    "API~KEY",
    "sec~ret",
    "tok~en",
    "pass~word",
    "contra~seña",
    "pass~wd",
    " = ",
    ":",
    "=",
    "\"",
    "'",
    " ",
    "\t",
    "\n",
    "\r\n",
    "0123456789",
    "abcdefghijklmnopqrstuvwxyz",
    "ABCDEFGHIJKLMNOPQRSTUVWXYZ",
    "_",
    "-",
    "/",
    "\\",
    ".",
    "(at)",
    "me(at)dakuar.com",
    "x(at)users.noreply.github.com",
    "logo(at)2x.png",
    "a.b(at)c.io",
    "git(at)github.com:o/r.git",
    "/ho~me/",
    "/Us~ers/",
    "C:\\Us~ers\\",
    "users",
    "home",
    "ñ",
    "é",
    "🦀",
    "\u{200b}",
    "x",
];

fn piece(i: usize) -> String {
    RAW[i].replace('~', "").replace("(at)", "@")
}

struct Xs(u64);
impl Xs {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, k: usize) -> usize {
        (self.next() % k as u64) as usize
    }
}

fn text(rng: &mut Xs, max: usize) -> String {
    let n = rng.below(max);
    let mut s = String::new();
    for _ in 0..n {
        let mut p = piece(rng.below(RAW.len()));
        if rng.below(3) == 0 {
            // Cola de longitud exacta alrededor de los cuantificadores {10},{16},{20},{32},{35},{36}.
            const TAIL: &[u8] = b"aZ09_-";
            for _ in 0..10 + rng.below(31) {
                p.push(TAIL[rng.below(TAIL.len())] as char);
            }
        }
        let reps = if rng.below(6) == 0 {
            1 + rng.below(4)
        } else {
            1
        };
        for _ in 0..reps {
            s.push_str(&p);
        }
    }
    s
}

fn dbg<T: std::fmt::Debug>(v: T) -> String {
    format!("{v:?}")
}

#[test]
fn text_detectors_match_original() {
    let mut rng = Xs(0xD1B5_4A32_D192_ED03);
    for case in 0..1_000_000u32 {
        let t = text(&mut rng, 24);
        assert_eq!(
            dbg(parlamento_guard::scan_text("f", &t)),
            dbg(oracle::scan_text("f", &t)),
            "scan_text {case}: {t:?}"
        );
        assert_eq!(
            parlamento_guard::contains_secret_content(&t),
            oracle::contains_secret_content(&t),
            "secret {case}: {t:?}"
        );
        assert_eq!(
            parlamento_guard::secret_kind(&t),
            oracle::secret_kind(&t),
            "kind {case}: {t:?}"
        );
        assert_eq!(
            parlamento_guard::contains_personal(&t),
            oracle::contains_personal(&t),
            "personal {case}: {t:?}"
        );
        assert_eq!(
            parlamento_guard::is_secret_name(&t),
            oracle::is_secret_name(&t),
            "name {case}: {t:?}"
        );
        assert_eq!(
            parlamento_guard::contains_repo_identity(&t, "core"),
            oracle::contains_repo_identity(&t, "core"),
            "identity {case}: {t:?}"
        );
    }
}

fn tmp(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("guard-oracle-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn directory_scan_matches_original_on_bytes_and_block_boundaries() {
    let mut rng = Xs(0x2545_F491_4F6C_DD1D);
    for round in 0..40u32 {
        let root = tmp(&round.to_string());
        for f in 0..12 {
            let mut bytes = text(&mut rng, 60).into_bytes();
            match rng.below(4) {
                0 => {
                    // UTF-8 inválido mezclado: el original usaba from_utf8_lossy.
                    let at = rng.below(bytes.len() + 1);
                    bytes.splice(at..at, [0xff, 0xc3, 0x28, 0xe2, 0x82]);
                }
                1 => {
                    // Secreto que cruza el límite de bloque (262 144) o el solape (4 096).
                    let block = 262_144usize;
                    let off = block - rng.below(80);
                    let mut big = vec![b'a'; off];
                    big.extend_from_slice(text(&mut rng, 8).as_bytes());
                    big.extend(std::iter::repeat_n(b' ', rng.below(5_000)));
                    big.extend_from_slice(&bytes);
                    bytes = big;
                }
                _ => {}
            }
            let name = match rng.below(5) {
                0 => format!("f{f}.env"),
                1 => format!("f{f}.pem"),
                2 => "AGENTS.md".to_string(),
                _ => format!("f{f}.txt"),
            };
            let dir = if rng.below(3) == 0 {
                root.join("sub")
            } else {
                root.clone()
            };
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join(name), &bytes).unwrap();
        }
        for publish in [false, true] {
            let mut a = parlamento_guard::scan(&root, publish)
                .map(dbg)
                .unwrap_or_else(|e| e);
            let mut b = oracle::scan(&root, publish).map(dbg).unwrap_or_else(|e| e);
            if a != b {
                // Muestra solo el primer desacuerdo para depurar.
                a.truncate(4000);
                b.truncate(4000);
            }
            assert_eq!(
                a,
                b,
                "scan round {round} publish {publish} en {}",
                root.display()
            );
        }
        fs::remove_dir_all(&root).unwrap();
    }
}
