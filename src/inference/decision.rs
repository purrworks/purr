use serde::{Deserialize, Serialize};

use super::Outcome;
use super::{ModelRef, Options};
use crate::error::{Error, Result};
use crate::message::Content;

/// What shape one answer takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuestionKind {
    /// Yes or no; the answer carries P(true).
    Predicate,
    /// Pick one of the declared choices.
    Choice,
    /// A value on a scale the caller interprets.
    Score,
}

/// One question in a batch.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Question {
    /// Identifies the question; callers use this to correlate their input with the answer order.
    pub name: String,
    /// What shape the answer takes.
    pub kind: QuestionKind,
    /// The question text.
    pub text: String,
    /// The choices for [`QuestionKind::Choice`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub choices: Vec<String>,
}

/// A probability held as parts per million.
///
/// Not an `f32`: probabilities are compared, stored and carried across languages. `1_000_000`
/// is certainty and `0` is impossibility.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Serialize, Deserialize)]
#[serde(try_from = "u32")]
pub struct Probability(u32);

impl Probability {
    /// Certainty.
    pub const CERTAIN: Self = Self(1_000_000);
    /// Impossibility.
    pub const NEVER: Self = Self(0);

    /// From parts per million, or `None` above certainty.
    #[must_use]
    pub fn from_parts(parts: u32) -> Option<Self> {
        (parts <= 1_000_000).then_some(Self(parts))
    }

    /// The parts per million.
    #[must_use]
    pub fn parts(self) -> u32 {
        self.0
    }
}

impl TryFrom<u32> for Probability {
    type Error = Error;

    fn try_from(parts: u32) -> Result<Self> {
        Self::from_parts(parts)
            .ok_or_else(|| Error::invalid("a probability must be between 0 and 1,000,000 parts"))
    }
}

/// One question's verdict.
///
/// Named a verdict rather than a decision because a *decision* is what the model class
/// ([`Decider`](super::Decider)) does, and one question does not receive the whole of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Verdict {
    /// P(true).
    Predicate {
        /// How likely "yes" is.
        p_true: Probability,
    },
    /// The chosen label.
    Choice {
        /// One of the question's declared choices.
        choice: String,
    },
    /// A value on the declared scale, normalized to 0..=1.
    Score {
        /// Where on the scale.
        value: Probability,
    },
    /// The model declined to answer this question.
    Refused {
        /// Why.
        reason: String,
    },
}

/// One batch of questions put to a decision model.
#[derive(Debug, Clone, Default)]
pub struct DecisionRequest {
    /// Which model decides.
    pub model: Option<ModelRef>,
    /// What the questions are about.
    pub input: Content,
    /// The questions, answered in order.
    pub questions: Vec<Question>,
    /// A driver's own options, typed by the driver.
    pub options: Options,
}

/// The verdicts, in question order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DecisionResponse {
    /// Which model answered.
    pub model: ModelRef,
    /// One verdict per question.
    pub verdicts: Vec<Verdict>,
    /// Which model answered, and what the batch spent.
    pub outcome: Outcome,
}

impl DecisionResponse {
    /// Check the accounting, and check every verdict against the question it answers.
    ///
    /// Counting alone would let a driver answer a choice question with a label it never offered, or
    /// answer a predicate question with a score. Both are contradictions of the same kind the
    /// accounting check rejects, and both are cheap to catch here because the questions are in hand.
    ///
    /// # Errors
    ///
    /// A broken breakdown, a different number of verdicts than questions, a verdict of the wrong shape
    /// for its question, or a choice the question did not offer.
    pub fn validate(&self, questions: &[Question]) -> crate::error::Result<()> {
        self.outcome.validate()?;
        if self.verdicts.len() != questions.len() {
            return Err(crate::error::Error::new(
                crate::ErrorKind::Unusable,
                format!(
                    "{} questions were answered {} times",
                    questions.len(),
                    self.verdicts.len()
                ),
            )
            .at("verdicts"));
        }

        for (index, (question, verdict)) in questions.iter().zip(&self.verdicts).enumerate() {
            let at = format!("verdicts[{index}]");
            match (question.kind, verdict) {
                // A refusal answers any question: a model that declines has still answered.
                (_, Verdict::Refused { .. }) => {}
                (QuestionKind::Predicate, Verdict::Predicate { .. })
                | (QuestionKind::Score, Verdict::Score { .. }) => {}
                (QuestionKind::Choice, Verdict::Choice { choice })
                    if question.choices.iter().any(|offered| offered == choice) => {}
                (QuestionKind::Choice, Verdict::Choice { choice }) => {
                    return Err(crate::error::Error::new(
                        crate::ErrorKind::Unusable,
                        format!(
                            "question {:?} was answered with {choice:?}, which it did not offer",
                            question.name
                        ),
                    )
                    .at(at));
                }
                (kind, _) => {
                    return Err(crate::error::Error::new(
                        crate::ErrorKind::Unusable,
                        format!(
                            "question {:?} is a {kind:?} and got another shape of verdict",
                            question.name
                        ),
                    )
                    .at(at));
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #![expect(
        clippy::unwrap_used,
        reason = "a test asserts, so a panic is how it reports the failure"
    )]

    use super::*;

    #[test]
    fn probability_is_a_bounded_integer_on_the_wire() {
        assert_eq!(Probability::from_parts(1_000_001), None);
        assert_eq!(
            serde_json::to_string(&Probability::CERTAIN).unwrap(),
            "1000000"
        );
        assert!(serde_json::from_str::<Probability>("1000001").is_err());
    }

    #[test]
    fn typed_answers_round_trip_without_losing_refusals() {
        let response = DecisionResponse {
            model: ModelRef::new("openai/judge-1").unwrap(),
            verdicts: vec![
                Verdict::Predicate {
                    p_true: Probability::from_parts(750_000).unwrap(),
                },
                Verdict::Refused {
                    reason: "not enough evidence".to_owned(),
                },
            ],
            outcome: Outcome::default(),
        };
        let json = serde_json::to_string(&response).unwrap();
        let decoded: DecisionResponse = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, response);
    }
}
