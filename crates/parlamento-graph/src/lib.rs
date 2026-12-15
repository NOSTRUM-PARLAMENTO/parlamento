pub mod migrate;
pub mod model;
pub mod query;
pub mod store;

pub use migrate::{migrate_adrs, parse_adr_markdown, render_decision, render_human_index};
pub use model::{
    Decision, Edge, EdgeKind, ExtraSection, Graph, Invariant, Manifest, ModuleNode, Scope,
};
pub use query::{query_context, ContextItem, ContextQuery, ContextResult};
pub use store::{
    compute_graph_hash, compute_rules_source_hash, compute_wasm_hash, load_graph, load_manifest,
    save_graph, save_manifest, validate_manifest, GraphError,
};
