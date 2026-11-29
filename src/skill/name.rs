use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

/// The name a skill is known by.
///
/// The rules are the ones every Agent Skills implementation already checks, so a directory that
/// satisfies the published specification satisfies this type: 1 to 64 characters, lowercase letters,
/// digits and hyphens, no leading or trailing hyphen, and no `--`.
///
/// It is not required to match the directory it was found in. That is the scanner's check, because it
/// is the only party that sees both.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct SkillName(String);

impl SkillName {
    /// Validate and wrap a name.
    ///
    /// # Errors
    ///
    /// Empty, longer than 64 bytes, or containing a character the specification does not allow.
    pub fn new(value: impl Into<String>) -> Result<Self> {
        let value = value.into();
        if value.is_empty() {
            return Err(Error::invalid("a skill name must not be empty").at("name"));
        }
        if value.len() > 64 {
            return Err(Error::invalid("a skill name must be at most 64 bytes").at("name"));
        }
        if !value.chars().all(|character| {
            character.is_ascii_lowercase() || character.is_ascii_digit() || character == '-'
        }) {
            return Err(
                Error::invalid("a skill name is lowercase letters, digits and hyphens").at("name"),
            );
        }
        if value.starts_with('-') || value.ends_with('-') || value.contains("--") {
            return Err(Error::invalid(
                "a skill name may not begin or end with a hyphen, or contain two in a row",
            )
            .at("name"));
        }
        Ok(Self(value))
    }

    /// The name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for SkillName {
    type Error = Error;

    fn try_from(value: String) -> Result<Self> {
        Self::new(value)
    }
}

impl std::fmt::Display for SkillName {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}
