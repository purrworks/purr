//! The tool nouns: what a tool is called, what it claims to accept, and the arguments one call
//! carries.
//!
//! All three are declarative, which is why they live in `message` rather than in `tool`: they are
//! input a model reads.

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

/// What a model is told a tool accepts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolDefinition {
    /// The name the model calls.
    pub name: ToolName,
    /// One or two sentences: what it does, when to use it.
    pub description: String,
    /// A JSON Schema **object**. Kept as raw JSON so a request never exposes an untyped
    /// provider-parameter map.
    #[serde(default = "empty_object")]
    pub input_schema: serde_json::Value,
}

fn empty_object() -> serde_json::Value {
    serde_json::Value::Object(serde_json::Map::new())
}

impl ToolDefinition {
    /// Check the shape a provider will rely on.
    pub fn validate(&self) -> Result<()> {
        if !self.input_schema.is_object() {
            return Err(Error::invalid(format!(
                "tool {:?} input schema must be a JSON object",
                self.name
            )));
        }
        Ok(())
    }
}

/// The validated name a tool definition and a tool call both use.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct ToolName(String);

impl ToolName {
    /// Validate and wrap a tool name.
    ///
    /// Only names that cannot cross a provider boundary safely are refused here. A provider with a
    /// narrower alphabet validates that in its own driver.
    pub fn new(value: impl Into<String>) -> Result<Self> {
        let value = value.into();
        if value.is_empty() {
            return Err(Error::invalid("a tool name must not be empty"));
        }
        if value.len() > 128 {
            return Err(Error::invalid("a tool name must be at most 128 bytes"));
        }
        if value
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
        {
            return Err(Error::invalid(
                "a tool name must not contain whitespace or control characters",
            ));
        }
        Ok(Self(value))
    }

    /// The registered name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for ToolName {
    type Error = Error;

    fn try_from(value: String) -> Result<Self> {
        Self::new(value)
    }
}

impl std::fmt::Display for ToolName {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// The argument object of one call.
///
/// The bytes are private and every constructor copies them. A call that has
/// entered the log is immutable — it is content-addressed — and a caller still
/// holding the source `Vec<u8>` would otherwise be able to change a
/// conversation that has already been recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolArguments(Box<str>);
impl Default for ToolArguments {
    fn default() -> Self {
        Self::empty()
    }
}
impl ToolArguments {
    /// Wrap an encoded argument object. The bytes are copied.
    #[must_use]
    pub fn new(raw: impl Into<Box<str>>) -> Self {
        Self(raw.into())
    }
    /// An empty object.
    #[must_use]
    pub fn empty() -> Self {
        Self("{}".into())
    }
    /// The encoded object.
    #[must_use]
    pub fn raw(&self) -> &str {
        &self.0
    }
    /// Decode into a caller's type.
    pub fn decode<T: for<'de> Deserialize<'de>>(&self) -> Result<T> {
        serde_json::from_str(&self.0)
            .map_err(|error| Error::invalid(format!("tool arguments do not decode: {error}")))
    }
}
impl Serialize for ToolArguments {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> StdResult<S::Ok, S::Error> {
        let value: serde_json::Value =
            serde_json::from_str(&self.0).map_err(serde::ser::Error::custom)?;
        value.serialize(serializer)
    }
}
impl<'de> Deserialize<'de> for ToolArguments {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> StdResult<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        let encoded = serde_json::to_string(&value).map_err(serde::de::Error::custom)?;
        Ok(Self(encoded.into()))
    }
}
type StdResult<T, E> = std::result::Result<T, E>;
