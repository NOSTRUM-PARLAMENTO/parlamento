# Contributing to Parlamento

Thank you for your interest in Nostrum Parlamento.

## Development Commands

```bash
cargo check --workspace
cargo test --workspace
cargo clippy --workspace --all-targets -- -D unused_imports -D dead_code
cargo run -p parlamento -- guard . --publish
```

## Pull Request Guidelines

- Keep every security control in Rust (never rely on prompts alone).
- Never add automatic LLM calls; models are invoked only on explicit user request.
- Commit with Conventional Commits (`feat`, `fix`, `refactor`, `test`, `docs`, `chore`).
- Every PR must pass `cargo test --workspace`, `clippy`, and `parlamento guard . --publish`.

## For AI Agents

If you are an AI coding agent working on this repository:

1. Read `Cargo.toml` and the target crate's `src/lib.rs` before editing.
2. Respect module boundaries:
   - `crates/*` are pure Rust libraries without CLI or LLM dependencies.
   - `agents/parlamento/src/baml_client/` is generated code; do not hand-edit it.
   - `parlamento-guard` blocks secrets, personal emails/paths, and private context files (`--publish`).
3. Verify every change with `cargo test --workspace` and `cargo clippy --workspace --all-targets -- -D unused_imports -D dead_code`.

## Security

To report a vulnerability or accidental secret exposure, contact `me@dakuar.com`.
