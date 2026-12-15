pub mod code_hygiene;
pub mod config;
pub mod lint;
pub mod vocab;

pub use code_hygiene::{lint_code_comments, lint_dead_doc_references, lint_glossary};
pub use config::{Config, Glossary, LanguageMode, Limits, Profile, ProfilePatterns, CONFIG_FILENAME};
pub use lint::{count_words, lint_commit_message, lint_file, lint_markdown, Finding, Report, Severity, Verdict};
pub use vocab::{detect_language, DetectedLang};
