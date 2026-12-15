//! Darwin speaks to agents, not to people: every type serializes to short keys,
//! every failure is a stable code with a data payload, and nothing here calls an LLM.

pub mod archive;
pub mod budget;
pub mod fitness;
pub mod gates;
pub mod genome;
pub mod genome_v2;
pub mod guard;
pub mod holdout;
pub mod mutate;
pub mod store;
pub mod surrogate;
pub mod trajectory;

use serde::Serialize;
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Code {
    #[serde(rename = "E_INPUT")]
    Input,
    #[serde(rename = "E_GENOME")]
    Genome,
    #[serde(rename = "E_VIABLE")]
    Viable,
    #[serde(rename = "E_BUDGET")]
    Budget,
    #[serde(rename = "E_EXPLICIT")]
    Explicit,
    #[serde(rename = "E_HASH")]
    Hash,
    #[serde(rename = "E_CONSIST")]
    Consist,
    #[serde(rename = "E_CASE")]
    Case,
    #[serde(rename = "E_DRIFT")]
    Drift,
    #[serde(rename = "E_ALLOW")]
    Allow,
    #[serde(rename = "E_IMMUTABLE")]
    Immutable,
    #[serde(rename = "E_SLOT")]
    Slot,
    #[serde(rename = "E_LEAK")]
    Leak,
    #[serde(rename = "E_UNKNOWN")]
    Unknown,
    #[serde(rename = "E_IO")]
    Io,
    #[serde(rename = "E_GIT")]
    Git,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Fault {
    #[serde(rename = "e")]
    pub code: Code,
    #[serde(rename = "d", skip_serializing_if = "Value::is_null")]
    pub data: Value,
}

impl Fault {
    pub fn new(code: Code, data: impl Into<Value>) -> Self {
        Self {
            code,
            data: budget::redact_value(data.into()),
        }
    }

    pub fn to_json(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

pub type Res<T> = Result<T, Fault>;
