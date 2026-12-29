//! Darwin speaks to agents, not to people: every type serializes to short keys,
//! every failure is a stable code with a data payload, and nothing here calls an LLM.
#![forbid(unsafe_code)]

pub mod advworld;
pub mod allocate;
pub mod archive;
pub mod budget;
pub mod cave;
pub mod challenger;
pub mod fitness;
pub mod gates;
pub mod genome;
pub mod genome_v2;
pub mod guard;
pub mod hierarchy;
pub mod holdout;
pub mod islands;
pub mod lessons;
pub mod mutate;
pub mod perturb;
pub mod ratchet;
pub mod store;
pub mod surrogate;
pub mod trajectory;

use serde::Serialize;
use serde_json::Value;

pub(crate) const HEX_LOWER: &[u8; 16] = b"0123456789abcdef";

pub(crate) fn hex_encode(bytes: &[u8]) -> String {
    let mut out = vec![0u8; bytes.len() * 2];
    for (dst, &b) in out.chunks_exact_mut(2).zip(bytes) {
        dst[0] = HEX_LOWER[usize::from(b >> 4)];
        dst[1] = HEX_LOWER[usize::from(b & 0x0f)];
    }
    String::from_utf8(out).expect("ascii hex")
}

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
        let mut data = data.into();
        budget::redact_value_in_place(&mut data);
        Self { code, data }
    }

    pub fn to_json(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

pub type Res<T> = Result<T, Fault>;
