use serde::de::Deserializer;
use serde::Deserialize;
use serde_json::{Map, Value};

use crate::contracts::error::{AppError, ErrorCode};

/// The request payload as it arrived. JSON has three states and the dispatcher
/// preserves all three: the key was omitted (`Absent`), the key was `null`
/// (`Null`), or a value was sent (`Value`). Domain handlers must validate key
/// presence with `Map::contains_key` rather than `Option<Value>`, which would
/// collapse absent and null.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum Payload {
    #[default]
    Absent,
    Null,
    Value(Value),
}

impl Payload {
    pub fn from_optional(value: Option<Value>) -> Self {
        match value {
            None => Self::Absent,
            Some(value) if value.is_null() => Self::Null,
            Some(value) => Self::Value(value),
        }
    }

    pub fn is_absent(&self) -> bool {
        matches!(self, Self::Absent)
    }

    pub fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }

    /// `Absent` → `None`; `Null` → `Some(Value::Null)`.
    pub fn as_value(&self) -> Option<&Value> {
        match self {
            Self::Absent => None,
            Self::Null => Some(&Value::Null),
            Self::Value(value) => Some(value),
        }
    }

    /// Payload as an object. Absent, null and non-object payloads are
    /// `INVALID_ARGUMENT`.
    pub fn object(&self) -> Result<&Map<String, Value>, AppError> {
        match self {
            Self::Value(Value::Object(map)) => Ok(map),
            _ => Err(AppError::new(
                ErrorCode::InvalidArgument,
                "Command payload must be an object",
            )),
        }
    }
}

impl<'de> Deserialize<'de> for Payload {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        Ok(Self::from_optional(Some(value)))
    }
}

impl From<Value> for Payload {
    fn from(value: Value) -> Self {
        Self::from_optional(Some(value))
    }
}

/// `{channel, payload}` as sent by the bridge. An omitted `payload` key
/// deserialises to [`Payload::Absent`]; `payload: null` to [`Payload::Null`].
#[derive(Debug, Clone, Deserialize)]
pub struct DispatchRequest {
    pub channel: String,
    #[serde(default)]
    pub payload: Payload,
}

impl DispatchRequest {
    pub fn new(channel: impl Into<String>, payload: Payload) -> Self {
        Self {
            channel: channel.into(),
            payload,
        }
    }
}

/// A handler's return: `Empty` is `res: void` and serialises as `{ok:true}`
/// with no `data` key; `Data(Value::Null)` is an explicit `null` result.
#[derive(Debug, Clone, PartialEq)]
pub enum CommandOutcome {
    Empty,
    Data(Value),
}

impl CommandOutcome {
    pub fn empty() -> Self {
        Self::Empty
    }

    pub fn data(value: Value) -> Self {
        Self::Data(value)
    }
}

impl From<Value> for CommandOutcome {
    fn from(value: Value) -> Self {
        Self::Data(value)
    }
}
