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
