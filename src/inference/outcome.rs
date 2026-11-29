use super::*;
use serde::{Deserialize, Serialize};

/// One model call's outcome: who answered, and what it cost.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Outcome {
    /// The provider's own identifiers for this call.
    #[serde(default)]
    pub receipt: Receipt,
    /// What it used and cost.
    #[serde(default)]
    pub usage: Usage,
}

impl Outcome {
    /// When there is no outcome to report.
    #[must_use]
    pub fn unreported(&self) -> bool {
        self == &Self::default()
    }

    /// Check the accounting a reader will rely on.
    ///
    /// # Errors
    ///
    /// A breakdown that exceeds its total: under-reporting leaves the rest unattributed, but
    /// over-reporting is a contradiction.
    pub fn validate(&self) -> crate::error::Result<()> {
        self.usage.validate()
    }
}

/// The provider's own receipt for a call.
///
/// No model here, deliberately. Which model answered is a typed fact that belongs to the response,
/// because a fallback decision compares it; a name in an untyped bag could be logged but not
/// compared. This keeps only what the vendor said, so a caller can join its own logs to theirs.
///
/// Named a receipt rather than "metadata" because `message` already has one, and two types called
/// `Metadata` in one crate is a name that stops telling a reader anything.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Receipt {
    /// The provider's request id, when its wire carries one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    /// The provider's id for the response object.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_id: Option<String>,
}
