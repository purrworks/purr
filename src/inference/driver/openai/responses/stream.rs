//! An answer as it arrives, and the object it commits to at the end.
//!
//! Two jobs, deliberately kept apart. An **event** is something to show a caller — a fragment of text,
//! a tool call whose name came first and whose arguments are still arriving. The **terminal event**
//! carries the whole response object, which is the same shape a non-streaming call returns, so the
//! answer is [`response::parse`]'d there and nowhere else. Increments therefore cannot drift from the
//! answer: they were never the answer.
//!
//! That is what makes "ignore an event this driver does not recognise" safe. It would stop being safe
//! the moment the assembled answer came from the increments.

use std::collections::HashMap;

use serde_json::Value;

use super::response;
use crate::error::{Error, ErrorKind, Result};
use crate::inference::driver::frames::StreamAssembler;
use crate::inference::driver::openai::http;
use crate::inference::{GenerateResponse, ModelRef, StreamEvent, Warning};

/// Where a wire index becomes a part index.
///
/// purr's `index` is "the position of this part in the final assistant message". The wire's
/// `output_index` is the position of an *item*, and one item may produce zero, one or several parts: a
/// `message` contributes one part per content part, everything else contributes exactly one. So the
/// two are related and not equal, and this is the only place that knows it.
#[derive(Debug, Default)]
struct Indexer {
    next: u32,
    parts: HashMap<(u32, u32), u32>,
}

impl Indexer {
    /// The part index for one (output item, content part) pair, allocated on first sight.
    fn part(&mut self, output: u32, content: u32) -> u32 {
        if let Some(at) = self.parts.get(&(output, content)) {
            return *at;
        }
        let at = self.next;
        self.next += 1;
        self.parts.insert((output, content), at);
        at
    }
}

/// Frames in, events out, and the answer that the last frame settles.
#[derive(Debug)]
#[doc(hidden)]
pub struct Assembler {
    indexer: Indexer,
    /// Set by the terminal event: the answer, or why there is none.
    answer: Option<Result<GenerateResponse>>,
    /// Set by an error frame that ended the stream early.
    failure: Option<Error>,
    /// The last sequence number seen, for the monotonicity check.
    sequence: Option<u64>,
    /// The model the call named, for an answer that does not name one back.
    requested: ModelRef,
    /// The vendor label this driver answers to.
    vendor: String,
    /// What the request itself could not carry, prepended to the answer's warnings.
    warnings: Vec<Warning>,
    /// The provider's request id, from the response headers, for the opening event and the receipt.
    request_id: Option<String>,
}

impl Assembler {
    /// One frame, as a bench feeds it.
    #[doc(hidden)]
    pub fn apply_for_bench(&mut self, data: &str) -> Result<Option<StreamEvent>> {
        self.apply(data)
    }

    /// One per call.
    pub fn new(
        vendor: impl Into<String>,
        requested: ModelRef,
        request_id: Option<String>,
        warnings: Vec<Warning>,
    ) -> Self {
        Self {
            indexer: Indexer::default(),
            answer: None,
            failure: None,
            sequence: None,
            requested,
            vendor: vendor.into(),
            warnings,
            request_id,
        }
    }

    /// Whether the answer is settled.
    #[doc(hidden)]
    pub fn settled(&self) -> bool {
        self.answer.is_some() || self.failure.is_some()
    }

    /// Feed one `data:` payload, and take the event it is worth showing if it is worth showing one.
    ///
    /// # Errors
    ///
    /// The payload is not an event, or its sequence number went backwards, or it reports a failure.
    #[doc(hidden)]
    pub fn apply(&mut self, data: &str) -> Result<Option<StreamEvent>> {
        // A frame is parsed once and borrowed throughout: the event's strings are read in place,
        // and the only clones are the fragments a caller actually takes away. The rest of the cost is
        // two integer lookups and one hash insert per new part, which is why this is linear in frames
        // and not in the size of the conversation.
        let event: Value = serde_json::from_str(data).map_err(|error| {
            Error::new(
                ErrorKind::Unusable,
                format!("a stream frame is not an event: {error}"),
            )
            .at("event")
        })?;
        if let Some(sequence) = event["sequence_number"].as_u64() {
            if self.sequence.is_some_and(|last| sequence <= last) {
                return Err(self.remember(Error::new(
                    ErrorKind::Unusable,
                    format!("a stream event arrived out of order ({sequence})"),
                )));
            }
            self.sequence = Some(sequence);
        }

        let kind = event["type"].as_str().unwrap_or_default();
        match kind {
            "response.created" => Ok(Some(StreamEvent::Start {
                request_id: self.request_id.clone(),
                response_id: event["response"]["id"].as_str().map(str::to_owned),
            })),
            "response.output_item.added" => {
                let output = index_of(&event, "output_index");
                let item = &event["item"];
                match item["type"].as_str().unwrap_or_default() {
                    // A function call is one part, and the name arrives before the arguments do.
                    "function_call" => {
                        let index = self.indexer.part(output, 0);
                        Ok(Some(StreamEvent::ToolCall {
                            index,
                            id: item["call_id"].as_str().map(str::to_owned),
                            name: item["name"].as_str().map(str::to_owned),
                            args: String::new(),
                        }))
                    }
                    // Everything else allocates silently: a `message` allocates per content part, and
                    // `reasoning` has one summary arriving in fragments.
                    _ => {
                        self.indexer.part(output, 0);
                        Ok(None)
                    }
                }
            }
            "response.content_part.added" => {
                self.indexer.part(
                    index_of(&event, "output_index"),
                    index_of(&event, "content_index"),
                );
                Ok(None)
            }
            "response.output_text.delta" | "response.refusal.delta" => {
                let index = self.indexer.part(
                    index_of(&event, "output_index"),
                    index_of(&event, "content_index"),
                );
                Ok(Some(StreamEvent::Text {
                    index,
                    text: event["delta"].as_str().unwrap_or_default().to_owned(),
                }))
            }
            "response.function_call_arguments.delta" => {
                let index = self.indexer.part(index_of(&event, "output_index"), 0);
                Ok(Some(StreamEvent::ToolCall {
                    index,
                    id: None,
                    name: None,
                    args: event["delta"].as_str().unwrap_or_default().to_owned(),
                }))
            }
            "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
                // One `Reasoning` part per reasoning item, whichever half of it is talking.
                let index = self.indexer.part(index_of(&event, "output_index"), 0);
                Ok(Some(StreamEvent::Reasoning {
                    index,
                    text: event["delta"].as_str().unwrap_or_default().to_owned(),
                    signature: None,
                    id: event["item_id"].as_str().map(str::to_owned),
                    source: Some("openai".to_owned()),
                }))
            }
            "response.completed" | "response.incomplete" => self.settle(&event["response"]),
            "response.failed" => self.settle(&event["response"]),
            "error" => Err(self.remember(error_frame(&event))),
            // Everything else is an event about a tool this driver does not declare, or one purr has
            // no vocabulary for. Safe to skip precisely because the terminal event carries the whole
            // object; see the module note.
            _ => Ok(None),
        }
    }

    /// Parse the terminal object and turn it into the last event of the stream.
    fn settle(&mut self, body: &Value) -> Result<Option<StreamEvent>> {
        let answer = response::parse(body, &self.vendor, &self.requested, self.request_id.clone())
            .map(|mut answer| {
                let mut warnings = std::mem::take(&mut self.warnings);
                warnings.append(&mut answer.warnings);
                answer.warnings = warnings;
                answer
            });
        match answer {
            Ok(answer) => {
                let finish = answer.finish;
                self.answer = Some(Ok(answer));
                Ok(Some(StreamEvent::End { finish }))
            }
            Err(error) => Err(self.remember(error)),
        }
    }

    /// Keep the first failure, because it is the one that explains the rest.
    fn remember(&mut self, error: Error) -> Error {
        if self.failure.is_none() {
            self.failure = Some(error.clone());
        }
        error
    }

    /// The answer, once the stream is done.
    ///
    /// Three endings, and the middle one is the point: a stream that produced an error reports that
    /// error rather than the truncation that followed it, and a stream nobody finished reading is
    /// truncated rather than handed over half-built.
    #[doc(hidden)]
    pub fn into_answer(self) -> Result<GenerateResponse> {
        if let Some(answer) = self.answer {
            return answer;
        }
        if let Some(error) = self.failure {
            return Err(error);
        }
        Err(Error::new(
            ErrorKind::Truncated,
            "the stream ended before the response it was assembling",
        )
        .at("stream"))
    }
}

/// An index field, which is a small non-negative integer on the wire.
fn index_of(event: &Value, key: &str) -> u32 {
    event[key]
        .as_u64()
        .and_then(|value| u32::try_from(value).ok())
        .unwrap_or_default()
}

/// A top-level `error` frame, as one of this crate's failures.
fn error_frame(event: &Value) -> Error {
    let code = event["code"].as_str();
    let kind = code
        .and_then(http::kind_of_code)
        .unwrap_or(ErrorKind::Unavailable);
    let message = event["message"].as_str().unwrap_or("the stream failed");
    let mut error = Error::new(kind, message.to_owned());
    if let Some(param) = event["param"].as_str() {
        error = error.at(param);
    }
    error
}

/// The assembler a bench drives, with the same defaults a real call has.
#[doc(hidden)]
#[must_use]
pub fn stream_assembler_for_bench(vendor: &str) -> Assembler {
    let requested = ModelRef::new(format!("{vendor}/gpt-5"))
        .unwrap_or_else(|_| unreachable!("a vendor and a model always form a reference"));
    Assembler::new(vendor, requested, None, Vec::new())
}

impl StreamAssembler for Assembler {
    fn apply(&mut self, data: &str) -> Result<Option<StreamEvent>> {
        Assembler::apply(self, data)
    }

    fn settled(&self) -> bool {
        Assembler::settled(self)
    }

    fn result(self: Box<Self>) -> Result<GenerateResponse> {
        (*self).into_answer()
    }
}
