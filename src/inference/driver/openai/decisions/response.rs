//! What the decision endpoint answers with.

use serde_json::Value;

use super::super::responses;
use crate::error::{Error, ErrorKind, Result};
use crate::inference::{
    Candidate, DecisionResponse, ModelRef, Outcome, Probability, Question, Receipt, Verdict,
};

/// Read the verdicts in question order, together with the model and the batch's token account.
pub(crate) fn parse(
    body: &Value,
    vendor: &str,
    requested: &ModelRef,
    questions: &[Question],
    request_id: Option<String>,
) -> Result<DecisionResponse> {
    let answers = body["answers"].as_array().ok_or_else(|| {
        Error::new(
            ErrorKind::Unusable,
            "the decision answer carries no answers array",
        )
        .at("answers")
    })?;
    if answers.len() != questions.len() {
        // The wire answers by position. Checking here keeps a short answer from becoming a valid
        // answer to fewer questions before `Provider` can compare it with the batch it sent.
        return Err(Error::new(
            ErrorKind::Unusable,
            format!(
                "{} questions were answered {} times",
                questions.len(),
                answers.len()
            ),
        )
        .at("answers"));
    }

    let mut verdicts = Vec::with_capacity(answers.len());
    for (index, (answer, question)) in answers.iter().zip(questions).enumerate() {
        let at = format!("answers[{index}]");
        let verdict = match answer["type"].as_str().unwrap_or_default() {
            "predicate" => {
                check_name(answer, question, index)?;
                Verdict::Predicate {
                    p_true: probability(&answer["probability"], &at, "probability")?,
                }
            }
            "choice" => {
                check_name(answer, question, index)?;
                let choice = answer["choice"].as_str().ok_or_else(|| {
                    Error::new(
                        ErrorKind::Unusable,
                        "a choice answer is not a string, though this driver offered only strings",
                    )
                    .at(&at)
                })?;
                Verdict::Choice {
                    choice: choice.to_owned(),
                    confidence: confidence(answer, &at)?,
                    candidates: candidates(answer, &at, Distribution::Choice)?,
                }
            }
            "score" => {
                check_name(answer, question, index)?;
                Verdict::Score {
                    value: probability(&answer["score"], &at, "score")?,
                    confidence: confidence(answer, &at)?,
                    candidates: candidates(answer, &at, Distribution::Score)?,
                }
            }
            "refusal" => {
                check_name(answer, question, index)?;
                // The wire states only that the model declined; a reason here would be ours.
                Verdict::Refused { reason: None }
            }
            other => {
                return Err(Error::new(
                    ErrorKind::Unusable,
                    format!("answer {index} is a {other:?} this driver does not read"),
                )
                .at(at));
            }
        };
        verdicts.push(verdict);
    }

    let model = match body["model"].as_str() {
        Some(answered) if !answered.is_empty() => {
            crate::inference::driver::openai::answering_model(vendor, answered)?
        }
        Some(_) | None => requested.clone(),
    };
    Ok(DecisionResponse {
        model,
        verdicts,
        outcome: Outcome {
            receipt: Receipt {
                request_id,
                // This endpoint names no response object, so there is no id to report.
                response_id: None,
            },
            usage: responses::response::usage(&body["usage"])?,
        },
    })
}

/// The answer names the question it occupies, so a missing or different name contradicts the order.
fn check_name(answer: &Value, question: &Question, index: usize) -> Result<()> {
    if answer["name"].as_str() == Some(question.name.as_str()) {
        return Ok(());
    }
    Err(Error::new(
        ErrorKind::Unusable,
        format!("answer {index} does not name question {:?}", question.name),
    )
    .at(format!("answers[{index}].name")))
}

/// Which field carries a candidate's label on the two distribution shapes.
#[derive(Debug, Clone, Copy)]
enum Distribution {
    Choice,
    Score,
}

/// Read the reported distribution, preserving its order and leaving an absent one empty.
fn candidates(answer: &Value, at: &str, distribution: Distribution) -> Result<Vec<Candidate>> {
    if answer["probabilities"].is_null() {
        return Ok(Vec::new());
    }
    let probabilities = answer["probabilities"].as_array().ok_or_else(|| {
        Error::new(
            ErrorKind::Unusable,
            "an answer's probabilities are not an array",
        )
        .at(at)
    })?;
    let label = match distribution {
        Distribution::Choice => "value",
        Distribution::Score => "label",
    };
    probabilities
        .iter()
        .map(|candidate| {
            let label = candidate[label].as_str().ok_or_else(|| {
                Error::new(
                    ErrorKind::Unusable,
                    format!("a {label} candidate is not labelled by a string"),
                )
                .at(at)
            })?;
            Ok(Candidate {
                label: label.to_owned(),
                probability: probability(&candidate["probability"], at, "candidate probability")?,
            })
        })
        .collect()
}

/// Confidence is absent when the provider did not report it, never a measured zero.
fn confidence(answer: &Value, at: &str) -> Result<Option<Probability>> {
    if answer["confidence"].is_null() {
        return Ok(None);
    }
    probability(&answer["confidence"], at, "confidence").map(Some)
}

/// Convert a bounded JSON number to parts per million without correcting a broken answer.
fn probability(value: &Value, at: &str, name: &str) -> Result<Probability> {
    let number = value.as_f64().ok_or_else(|| {
        Error::new(
            ErrorKind::Unusable,
            format!("an answer's {name} is not a number"),
        )
        .at(at)
    })?;
    if !number.is_finite() || !(0.0..=1.0).contains(&number) {
        return Err(Error::new(
            ErrorKind::Unusable,
            format!("an answer's {name} must be between 0 and 1"),
        )
        .at(at));
    }
    let parts = (number * 1_000_000.0).round() as u32;
    Probability::from_parts(parts).ok_or_else(|| {
        Error::new(
            ErrorKind::Unusable,
            format!("an answer's {name} is outside the probability range"),
        )
        .at(at)
    })
}
