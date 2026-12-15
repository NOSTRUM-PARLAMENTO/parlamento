# Parlamento

> Deterministic agentic control plane in Rust + BAML + WASM + MCP.

**Status:** Experimental (`v0.1.x`). Published automatically as zero-history snapshots from the private Nostrum Parlamento monorepo.

## What is inside

```text
crates/
  parlamento-guard/   Deterministic secret, PII, and publication guard (0 LLM tokens)
  parlamento-graph/   Canonical TOML semantic ADR/invariant graph and filtered queries
  cervantes-core/     Zero-token deterministic ES/EN prose and hygiene linter
  darwin-core/        Zero-token evolutionary engine + MAP-Elites archive for agent genomes
agents/
  parlamento/         Legislative state machine, BAML contracts, WASM rule runner, CLI & MCP server
```

## Quickstart

Requirements: Rust 1.80+ and `protoc` (`protobuf-compiler`). Node.js is **not** required to build or test this repository.

```bash
cargo build --release -p parlamento
cargo test --workspace
cargo run -p parlamento -- guard . --publish
```

## MCP Server

Connect any MCP client (stdio JSON-RPC 2.0):

```json
{
  "command": "parlamento",
  "args": ["mcp"]
}
```

Tools include `parlamento_start`, `parlamento_grill`, `parlamento_prepare`, `parlamento_accept`, `parlamento_guard`, `parlamento_promulgate`, `parlamento_context`, `parlamento_check`, `darwin`, `cervantes_check`, and `cervantes_rewrite`, plus embedded `skill://` resources and prompts.

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
