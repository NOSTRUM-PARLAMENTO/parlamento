//! Oráculo: copia literal de `redact_secrets` y `contains_api_key_pattern` previas a la optimización v2
//! (laboratorio xlang). Cualquier divergencia es una fuga o una sobre-censura.
mod oracle {

const API_KEY_PREFIXES: &[&str] = &[
    "sk-ant-",
    "sk-proj-",
    "sk-",
    "AIza",
    "ghp_",
    "gho_",
    "github_pat_",
    "hf_",
];

fn has_token_boundary_before(text: &str, idx: usize) -> bool {
    if idx == 0 {
        return true;
    }
    let prev = text.as_bytes()[idx - 1];
    !(prev.is_ascii_alphanumeric() || prev == b'_')
}

/// Returns true if `text` contains a recognizable provider API key token (`Plan 023` DK-05).
pub fn contains_api_key_pattern(text: &str) -> bool {
    for prefix in API_KEY_PREFIXES {
        let mut cursor = 0;
        while let Some(rel) = text[cursor..].find(prefix) {
            let start = cursor + rel;
            let after_start = start + prefix.len();
            if has_token_boundary_before(text, start) {
                let token_len = text[after_start..]
                    .bytes()
                    .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                    .count();
                if token_len >= 12 {
                    return true;
                }
            }
            cursor = after_start;
        }
    }
    false
}

/// Deterministically redacts provider API key patterns from any string (`Plan 023` DK-05).
pub fn redact_secrets(text: &str) -> String {
    let mut out = text.to_string();
    for prefix in API_KEY_PREFIXES {
        let mut cursor = 0;
        while let Some(rel) = out[cursor..].find(prefix) {
            let start = cursor + rel;
            let after_start = start + prefix.len();
            if has_token_boundary_before(&out, start) {
                let token_len = out[after_start..]
                    .bytes()
                    .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                    .count();
                if token_len >= 12 {
                    let end = after_start + token_len;
                    out.replace_range(start..end, "[REDACTED_KEY]");
                    cursor = start + "[REDACTED_KEY]".len();
                    continue;
                }
            }
            cursor = after_start;
        }
    }
    out
}
}

use darwin_core::budget::{contains_api_key_pattern, redact_secrets};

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

const PIECES: &[&str] = &[
    "sk-ant-", "sk-proj-", "sk-", "AIza", "ghp_", "gho_", "github_pat_", "hf_", "SK-", "aiza",
    "abcdefghijkl", "ABCDEFGHIJKLMNOP", "0123456789", "-", "_", " ", "\n", "x", "[REDACTED_KEY]",
    "ñ", "é", "🦀", "/", ".", "sk", "-ant-", "proj-", "a_b", "k-",
];

#[test]
fn redaction_matches_literal_oracle_on_adversarial_inputs() {
    let mut rng = Xs(0x9E37_79B9_7F4A_7C15);
    for case in 0..200_000u32 {
        let n = rng.below(40);
        let text: String = (0..n).map(|_| PIECES[rng.below(PIECES.len())]).collect();
        assert_eq!(redact_secrets(&text), oracle::redact_secrets(&text), "caso {case}: {text:?}");
        assert_eq!(
            contains_api_key_pattern(&text),
            oracle::contains_api_key_pattern(&text),
            "caso {case}: {text:?}"
        );
    }
}
