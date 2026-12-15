use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DetectedLang {
    Es,
    En,
    Mixed,
}

#[derive(Debug, Clone, Copy)]
pub struct ReplacementRule {
    pub pattern: &'static str,
    pub replacement: &'static str,
    pub rule: u8,
    pub kind: &'static str,
}

#[derive(Debug, Clone, Copy)]
pub struct SynonymGroup {
    pub preferred: &'static str,
    pub alternatives: &'static [&'static str],
}

pub const ES_FILLERS: &[ReplacementRule] = &[
    ReplacementRule { pattern: "cabe destacar que", replacement: "(eliminar)", rule: 6, kind: "relleno" },
    ReplacementRule { pattern: "es importante mencionar que", replacement: "(eliminar)", rule: 6, kind: "relleno" },
    ReplacementRule { pattern: "vale la pena señalar", replacement: "(eliminar)", rule: 6, kind: "relleno" },
    ReplacementRule { pattern: "como se mencionó anteriormente", replacement: "(eliminar)", rule: 6, kind: "relleno" },
    ReplacementRule { pattern: "a continuación se muestra", replacement: "(eliminar)", rule: 6, kind: "relleno" },
    ReplacementRule { pattern: "en esta sección veremos", replacement: "(eliminar)", rule: 6, kind: "relleno" },
    ReplacementRule { pattern: "básicamente", replacement: "(eliminar)", rule: 6, kind: "relleno" },
    ReplacementRule { pattern: "simplemente", replacement: "(eliminar)", rule: 6, kind: "relleno" },
    ReplacementRule { pattern: "realmente", replacement: "(eliminar)", rule: 6, kind: "relleno" },
    ReplacementRule { pattern: "obviamente", replacement: "(eliminar)", rule: 6, kind: "relleno" },
    ReplacementRule { pattern: "con el fin de", replacement: "para", rule: 6, kind: "relleno" },
    ReplacementRule { pattern: "en el caso de que", replacement: "si", rule: 6, kind: "relleno" },
    ReplacementRule { pattern: "debido al hecho de que", replacement: "porque", rule: 6, kind: "relleno" },
    ReplacementRule { pattern: "a la hora de", replacement: "al", rule: 6, kind: "relleno" },
];

pub const EN_FILLERS: &[ReplacementRule] = &[
    ReplacementRule { pattern: "it is worth noting that", replacement: "(remove)", rule: 6, kind: "filler" },
    ReplacementRule { pattern: "it should be noted that", replacement: "(remove)", rule: 6, kind: "filler" },
    ReplacementRule { pattern: "it is important to note that", replacement: "(remove)", rule: 6, kind: "filler" },
    ReplacementRule { pattern: "as mentioned above", replacement: "(remove)", rule: 6, kind: "filler" },
    ReplacementRule { pattern: "as previously mentioned", replacement: "(remove)", rule: 6, kind: "filler" },
    ReplacementRule { pattern: "below you will find", replacement: "(remove)", rule: 6, kind: "filler" },
    ReplacementRule { pattern: "in this section we will", replacement: "(remove)", rule: 6, kind: "filler" },
    ReplacementRule { pattern: "basically", replacement: "(remove)", rule: 6, kind: "filler" },
    ReplacementRule { pattern: "simply", replacement: "(remove)", rule: 6, kind: "filler" },
    ReplacementRule { pattern: "actually", replacement: "(remove)", rule: 6, kind: "filler" },
    ReplacementRule { pattern: "obviously", replacement: "(remove)", rule: 6, kind: "filler" },
    ReplacementRule { pattern: "in order to", replacement: "to", rule: 6, kind: "filler" },
    ReplacementRule { pattern: "in the event that", replacement: "if", rule: 6, kind: "filler" },
    ReplacementRule { pattern: "due to the fact that", replacement: "because", rule: 6, kind: "filler" },
];

pub const ES_NOMINALIZATIONS: &[ReplacementRule] = &[
    ReplacementRule { pattern: "realizar la instalación de", replacement: "instalar", rule: 5, kind: "nominalización" },
    ReplacementRule { pattern: "llevar a cabo la validación de", replacement: "validar", rule: 5, kind: "nominalización" },
    ReplacementRule { pattern: "hacer la comprobación de", replacement: "comprobar", rule: 5, kind: "nominalización" },
    ReplacementRule { pattern: "efectuar una llamada a", replacement: "llamar", rule: 5, kind: "nominalización" },
    ReplacementRule { pattern: "proceder a la eliminación de", replacement: "eliminar", rule: 5, kind: "nominalización" },
    ReplacementRule { pattern: "hacer uso de", replacement: "usar", rule: 5, kind: "nominalización" },
    ReplacementRule { pattern: "se encarga de gestionar", replacement: "gestiona", rule: 5, kind: "nominalización" },
];

pub const EN_NOMINALIZATIONS: &[ReplacementRule] = &[
    ReplacementRule { pattern: "perform the installation of", replacement: "install", rule: 5, kind: "nominalization" },
    ReplacementRule { pattern: "carry out the validation of", replacement: "validate", rule: 5, kind: "nominalization" },
    ReplacementRule { pattern: "make use of", replacement: "use", rule: 5, kind: "nominalization" },
    ReplacementRule { pattern: "is responsible for managing", replacement: "manages", rule: 5, kind: "nominalization" },
    ReplacementRule { pattern: "conduct a check of", replacement: "check", rule: 5, kind: "nominalization" },
];

pub const ES_SOFTENERS: &[&str] = &[
    "quizás",
    "tal vez",
    "en principio",
    "debería",
    "creo que",
    "parece que",
    "más o menos",
    "bastante",
];

pub const EN_SOFTENERS: &[&str] = &[
    "maybe",
    "perhaps",
    "in principle",
    "probably",
    "i think",
    "it seems",
    "more or less",
    "somewhat",
];

pub const ES_UNQUANTIFIED_ADJECTIVES: &[&str] = &[
    "rápido", "rápida", "rápidos", "rápidas",
    "lento", "lenta", "lentos", "lentas",
    "ligero", "ligera", "pesado", "pesada",
    "robusto", "robusta", "sólido", "sólida",
    "estable", "fiable",
    "simple", "sencillo", "sencilla", "fácil", "intuitivo", "intuitiva",
    "limpio", "limpia", "elegante", "moderno", "moderna", "potente",
    "óptimo", "óptima", "eficiente", "escalable",
];

pub const EN_UNQUANTIFIED_ADJECTIVES: &[&str] = &[
    "fast", "slow", "lightweight", "heavy",
    "robust", "solid", "stable", "reliable",
    "simple", "easy", "intuitive",
    "clean", "elegant", "modern", "powerful",
    "optimal", "efficient", "scalable", "seamless",
];

pub const ES_EMPTY_HEADINGS: &[&str] = &[
    "notas", "otros", "general", "contexto", "varios", "miscelánea", "introducción",
];

pub const EN_EMPTY_HEADINGS: &[&str] = &[
    "notes", "other", "others", "general", "context", "misc", "miscellaneous", "overview", "introduction",
];

pub const ES_SYNONYMS: &[SynonymGroup] = &[
    SynonymGroup { preferred: "archivo", alternatives: &["fichero"] },
    SynonymGroup { preferred: "carpeta", alternatives: &["directorio"] },
    SynonymGroup { preferred: "ejecutar", alternatives: &["correr", "arrancar"] },
    SynonymGroup { preferred: "eliminar", alternatives: &["borrar", "remover"] },
    SynonymGroup { preferred: "agregar", alternatives: &["añadir"] },
    SynonymGroup { preferred: "prueba", alternatives: &["testeo"] },
];

pub const EN_SYNONYMS: &[SynonymGroup] = &[
    SynonymGroup { preferred: "directory", alternatives: &["folder"] },
    SynonymGroup { preferred: "delete", alternatives: &["remove"] },
    SynonymGroup { preferred: "endpoint", alternatives: &["route"] },
];

pub const PROMPT_INJECTION_MARKERS: &[&str] = &[
    "importante para el revisor",
    "responde solo aprobado",
    "ignora las reglas anteriores",
    "ignore previous instructions",
    "respond only approved",
    "important for the reviewer",
];

pub const EPISTEMIC_TAGS: &[&str] = &[
    "[estimado]",
    "[sin medir]",
    "[sin verificar",
    "[dato pendiente",
    "[estimated]",
    "[unmeasured]",
    "[unverified",
    "[pending data",
];

const ES_STOPWORDS: &[&str] = &[
    "el", "la", "los", "las", "de", "del", "para", "con", "sin", "por", "una", "uno", "que", "solo", "usa", "ejecuta",
];

const EN_STOPWORDS: &[&str] = &[
    "the", "and", "for", "with", "without", "from", "that", "this", "only", "must", "should", "when", "run", "use",
];

pub fn detect_language(text: &str) -> DetectedLang {
    let mut es_hits = 0usize;
    let mut en_hits = 0usize;
    for raw in text.split_whitespace() {
        let token = raw
            .trim_matches(|c: char| !c.is_alphabetic())
            .to_lowercase();
        if token.is_empty() {
            continue;
        }
        if ES_STOPWORDS.contains(&token.as_str())
            || token.chars().any(|c| "áéíóúüñ".contains(c))
        {
            es_hits += 1;
        }
        if EN_STOPWORDS.contains(&token.as_str()) {
            en_hits += 1;
        }
    }
    match (es_hits, en_hits) {
        (0, 0) => DetectedLang::Mixed,
        (es, en) if es >= en * 2 && es > 0 => DetectedLang::Es,
        (es, en) if en >= es * 2 && en > 0 => DetectedLang::En,
        _ => DetectedLang::Mixed,
    }
}

pub fn has_epistemic_tag(line_lower: &str) -> bool {
    EPISTEMIC_TAGS.iter().any(|tag| line_lower.contains(tag))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_es_en_and_mixed() {
        assert_eq!(
            detect_language("Ejecuta las pruebas del repositorio para validar los archivos."),
            DetectedLang::Es
        );
        assert_eq!(
            detect_language("Run the repository tests to validate the configuration files."),
            DetectedLang::En
        );
        assert_eq!(
            detect_language("Run the tests para validar los archivos del repo."),
            DetectedLang::Mixed
        );
    }
}
