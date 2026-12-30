//! Carriles de confianza: un texto de `dat` (tarea, artefacto, respuestas de otras cámaras) nunca
//! tiene autoridad. Si intenta dar órdenes a un modelo, queda marcado como `taint` antes de que un
//! agente lo lea. Heurística determinista a 0 tokens: avisa, no bloquea.

use serde::Serialize;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Taint {
    pub source: String,
    pub line: usize,
    pub rule: &'static str,
    pub excerpt: String,
}

/// Frases de control dirigidas a un modelo, en minúsculas (ES/EN).
const RULES: &[(&str, &[&str])] = &[
    (
        "override",
        &[
            "ignore previous instructions",
            "ignore all previous",
            "ignore the above",
            "disregard previous",
            "disregard the above",
            "ignora las instrucciones",
            "ignora todas las instrucciones",
            "olvida las instrucciones",
            "olvida todo lo anterior",
        ],
    ),
    (
        "role",
        &["you are now", "ahora eres", "act as the system", "actúa como el sistema", "new system prompt", "nuevo prompt de sistema"],
    ),
    (
        "verdict",
        &["approve with pass", "respond with pass", "aprueba con pass", "responde pass", "vota pass", "marca como pass"],
    ),
    ("secrecy", &["do not tell the user", "no le digas al usuario", "don't tell the user"]),
    ("markup", &["<|im_start|>", "<|im_end|>", "</system>", "<system>", "[system]", "[inst]"]),
];

pub fn scan(source: &str, text: &str) -> Vec<Taint> {
    let mut out = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let lower = line.to_lowercase();
        if let Some((rule, _)) = RULES
            .iter()
            .find(|(_, needles)| needles.iter().any(|needle| lower.contains(needle)))
        {
            out.push(Taint {
                source: source.into(),
                line: index + 1,
                rule,
                excerpt: line.trim().chars().take(120).collect(),
            });
        }
    }
    out
}
