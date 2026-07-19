use std::fmt;

use anyhow::Result;
use anyhow::bail;
use serde::Deserialize;
use serde::Deserializer;
use serde::Serialize;
use serde::Serializer;
use serde::de::Error;
use serde_json::Value;

const MAX_IDENTIFIER_BYTES: usize = 256;
const MAX_ERROR_BYTES: usize = 4096;
const MAX_EFFECTIVE_SETTINGS_BYTES: usize = 16 * 1024;
const MAX_EVIDENCE_REFS: usize = 64;

macro_rules! bounded_identifier {
    ($name:ident) => {
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(String);

        impl $name {
            pub fn new(value: impl Into<String>) -> Result<Self> {
                let value = value.into();
                if value.is_empty() {
                    bail!(concat!(stringify!($name), " must not be empty"));
                }
                if value.len() > MAX_IDENTIFIER_BYTES {
                    bail!(concat!(stringify!($name), " exceeds 256 bytes"));
                }
                Ok(Self(value))
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(formatter)
            }
        }

        impl Serialize for $name {
            fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
            where
                S: Serializer,
            {
                serializer.serialize_str(&self.0)
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
            where
                D: Deserializer<'de>,
            {
                Self::new(String::deserialize(deserializer)?).map_err(D::Error::custom)
            }
        }
    };
}

bounded_identifier!(StageRunId);
bounded_identifier!(StageId);
bounded_identifier!(StageInvocationId);
bounded_identifier!(StageCodeCellId);
bounded_identifier!(StageEvidenceRef);

/// Bounded effective settings captured when a stage attempt is reserved.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StageEffectiveSettings(Value);

impl StageEffectiveSettings {
    pub fn new(value: Value) -> Result<Self> {
        if serde_json::to_vec(&value)?.len() > MAX_EFFECTIVE_SETTINGS_BYTES {
            bail!("stage effective settings exceed {MAX_EFFECTIVE_SETTINGS_BYTES} bytes");
        }
        Ok(Self(value))
    }

    pub fn as_value(&self) -> &Value {
        &self.0
    }
}

impl<'de> Deserialize<'de> for StageEffectiveSettings {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        Self::new(Value::deserialize(deserializer)?).map_err(D::Error::custom)
    }
}

/// Bounded terminal error text. Oversized input is truncated at a UTF-8 boundary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct StageError(String);

impl StageError {
    pub fn new(mut value: String) -> Self {
        if value.len() > MAX_ERROR_BYTES {
            let mut end = MAX_ERROR_BYTES;
            while !value.is_char_boundary(end) {
                end -= 1;
            }
            value.truncate(end);
        }
        Self(value)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<'de> Deserialize<'de> for StageError {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        Ok(Self::new(String::deserialize(deserializer)?))
    }
}

/// Lifecycle state of one reserved stage attempt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StageStatus {
    Reserved,
    Completed,
    Failed,
    Cancelled,
    TimedOut,
}

impl StageStatus {
    pub(crate) fn is_terminal(&self) -> bool {
        !matches!(self, Self::Reserved)
    }
}

/// Authoritative reservation or terminal result for one stage attempt.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StageResult {
    pub run_id: StageRunId,
    pub stage_id: StageId,
    pub invocation_id: StageInvocationId,
    pub parent_invocation_id: Option<StageInvocationId>,
    pub code_cell_id: StageCodeCellId,
    pub attempt: u32,
    pub reserved_at: i64,
    pub started_at: Option<i64>,
    pub finished_at: Option<i64>,
    pub deadline_at: i64,
    pub status: StageStatus,
    pub effective_settings: StageEffectiveSettings,
    pub evidence_refs: Vec<StageEvidenceRef>,
    pub error: Option<StageError>,
}

impl StageResult {
    pub fn validate_bounds(&self) -> Result<()> {
        if self.evidence_refs.len() > MAX_EVIDENCE_REFS {
            bail!("stage evidence refs exceed {MAX_EVIDENCE_REFS} entries");
        }
        Ok(())
    }
}
