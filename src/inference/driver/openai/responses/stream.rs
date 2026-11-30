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
use std::pin::Pin;
use std::time::Duration;

use async_trait::async_trait;
use eventsource_stream::{EventStreamError, Eventsource};
use futures_util::StreamExt;
use serde_json::Value;
use tokio::time::timeout;

use super::response;
use crate::error::{Error, ErrorKind, Result};
use crate::inference::driver::openai::http;
use crate::inference::{GenerateResponse, ModelRef, Stream, StreamEvent, Warning};

/// What the SSE reader yields, boxed so the `Stream` impl does not have to name a tower of generics.
type Frames = Pin<
    Box<
        dyn futures_util::Stream<
                Item = std::result::Result<
                    eventsource_stream::Event,
                    EventStreamError<reqwest::Error>,
                >,
            > + Send,
    >,
>;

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

/// One call's stream: frames in, events out, an answer at the end.
pub(crate) struct ResponseStream {
    assembler: Assembler,
    frames: Frames,
    idle: Duration,
    ended: bool,
}

impl ResponseStream {
    /// Wrap a live event stream.
    pub(crate) fn new(assembler: Assembler, response: reqwest::Response, idle: Duration) -> Self {
        Self {
            assembler,
            frames: Box::pin(response.bytes_stream().eventsource()),
            idle,
            ended: false,
        }
    }
}

#[async_trait]
impl Stream for ResponseStream {
    async fn next(&mut self) -> Option<Result<StreamEvent>> {
        if self.ended {
            return None;
        }
        loop {
            let frame = match timeout(self.idle, self.frames.next()).await {
                // A stream that says nothing for the whole idle window is a timeout, and that is a
                // different fact from a stream that ended: one may be retried, the other must not be
                // mistaken for an answer.
                Err(_) => {
                    self.ended = true;
                    return Some(Err(Error::new(
                        ErrorKind::Timeout,
                        format!("the stream said nothing for {:?}", self.idle),
                    )
                    .at("stream")));
                }
                Ok(None) => {
                    self.ended = true;
                    // A clean end without a terminal event is a truncated answer: this wire ends a
                    // stream with `response.completed`, not with a closed connection.
                    return if self.assembler.settled() {
                        None
                    } else {
                        Some(Err(Error::new(
                            ErrorKind::Truncated,
                            "the stream ended before the response it was assembling",
                        )
                        .at("stream")))
                    };
                }
                Ok(Some(Err(error))) => {
                    self.ended = true;
                    return Some(Err(Error::new(
                        ErrorKind::Unusable,
                        format!("the event stream broke: {error}"),
                    )
                    .at("stream")));
                }
                Ok(Some(Ok(frame))) => frame,
            };
            if frame.data.is_empty() || frame.data == "[DONE]" {
                continue;
            }
            match self.assembler.apply(&frame.data) {
                Ok(Some(event)) => {
                    if matches!(event, StreamEvent::End { .. }) {
                        self.ended = true;
                    }
                    return Some(Ok(event));
                }
                Ok(None) => continue,
                Err(error) => {
                    self.ended = true;
                    return Some(Err(error));
                }
            }
        }
    }

    fn result(self: Box<Self>) -> Result<GenerateResponse> {
        let this = *self;
        this.assembler.into_answer()
    }

    async fn close(self: Box<Self>) {
        // Dropping the response closes the connection; there is nothing to flush and no answer to
        // wait for.
    }
}

#[cfg(test)]
mod tests {
    #![expect(
        clippy::unwrap_used,
        reason = "a test asserts, so a panic is how it reports the failure"
    )]

    use serde_json::json;

    use super::*;
    use crate::inference::FinishReason;
    use crate::message::Part;

    fn assembler() -> Assembler {
        Assembler::new(
            "openai",
            ModelRef::new("openai/gpt-5").unwrap(),
            Some("req_1".to_owned()),
            Vec::new(),
        )
    }

    fn completed(output: Value) -> Value {
        json!({
            "type": "response.completed",
            "sequence_number": 90,
            "response": {
                "id": "resp_1",
                "status": "completed",
                "model": "gpt-5",
                "output": output,
                "usage": {
                    "input_tokens": 5,
                    "input_tokens_details": {"cached_tokens": 0, "cache_write_tokens": 0},
                    "output_tokens": 4,
                    "output_tokens_details": {"reasoning_tokens": 0}
                }
            }
        })
    }

    fn feed(assembler: &mut Assembler, event: Value) -> Result<Option<StreamEvent>> {
        assembler.apply(&event.to_string())
    }

    #[test]
    fn parts_are_numbered_by_where_they_sit_in_the_answer_not_by_their_item() {
        // reasoning(0) → message content part(1) → function call(2). A driver that copied the wire's
        // `output_index` onto the event would number the call 1 and collide with the text.
        let mut assembler = assembler();
        feed(
            &mut assembler,
            json!({"type": "response.output_item.added", "sequence_number": 1,
                   "output_index": 0, "item": {"type": "reasoning", "id": "rs_1"}}),
        )
        .unwrap();
        let text = feed(
            &mut assembler,
            json!({"type": "response.output_text.delta", "sequence_number": 2,
                   "output_index": 1, "content_index": 0, "delta": "hi"}),
        )
        .unwrap();
        assert!(matches!(text, Some(StreamEvent::Text { index: 1, .. })));

        let call = feed(
            &mut assembler,
            json!({"type": "response.output_item.added", "sequence_number": 3,
                   "output_index": 2, "item": {"type": "function_call", "call_id": "call_1", "name": "read"}}),
        )
        .unwrap();
        match call {
            Some(StreamEvent::ToolCall {
                index, id, name, ..
            }) => {
                assert_eq!(index, 2);
                assert_eq!(id.as_deref(), Some("call_1"));
                assert_eq!(name.as_deref(), Some("read"));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_second_text_part_of_the_same_message_gets_its_own_index() {
        let mut assembler = assembler();
        for (content, sequence) in [(0, 1), (1, 2)] {
            feed(
                &mut assembler,
                json!({"type": "response.output_text.delta", "sequence_number": sequence,
                       "output_index": 0, "content_index": content, "delta": "x"}),
            )
            .unwrap();
        }
        let third = feed(
            &mut assembler,
            json!({"type": "response.output_text.delta", "sequence_number": 3,
                   "output_index": 0, "content_index": 0, "delta": "y"}),
        )
        .unwrap();
        assert!(matches!(third, Some(StreamEvent::Text { index: 0, .. })));
    }

    #[test]
    fn the_assembled_answer_comes_from_the_terminal_event() {
        // The increments say one thing and the object says another; the object wins, because it is the
        // answer and they were only ever a preview.
        let mut assembler = assembler();
        feed(
            &mut assembler,
            json!({"type": "response.output_text.delta", "sequence_number": 1,
                   "output_index": 0, "content_index": 0, "delta": "half"}),
        )
        .unwrap();
        let end = feed(
            &mut assembler,
            completed(
                json!([{"type": "message", "content": [{"type": "output_text", "text": "whole"}]}]),
            ),
        )
        .unwrap();
        assert!(matches!(
            end,
            Some(StreamEvent::End {
                finish: FinishReason::Stop
            })
        ));
        let answer = assembler.into_answer().unwrap();
        assert_eq!(answer.message.content.as_text(), "whole");
        assert_eq!(answer.outcome.usage.input_tokens, 5);
    }

    #[test]
    fn a_stream_that_never_settles_is_truncated_rather_than_handed_over_half_built() {
        let mut assembler = assembler();
        feed(
            &mut assembler,
            json!({"type": "response.output_text.delta", "sequence_number": 1,
                   "output_index": 0, "content_index": 0, "delta": "half"}),
        )
        .unwrap();
        let error = assembler.into_answer().unwrap_err();
        assert_eq!(error.kind, ErrorKind::Truncated);
        assert_eq!(error.field.as_deref(), Some("stream"));
    }

    #[test]
    fn a_failure_frame_survives_into_the_answer_rather_than_becoming_a_truncation() {
        let mut assembler = assembler();
        let error = feed(
            &mut assembler,
            json!({"type": "error", "sequence_number": 1, "code": "rate_limit_exceeded",
                   "message": "slow down", "param": null}),
        )
        .unwrap_err();
        assert_eq!(error.kind, ErrorKind::Budget);

        let answer = assembler.into_answer().unwrap_err();
        assert_eq!(answer.kind, ErrorKind::Budget, "not Truncated");
        assert!(answer.message.contains("slow down"), "{answer:?}");
    }

    #[test]
    fn a_failed_response_is_the_error_the_non_streaming_call_would_have_returned() {
        let mut assembler = assembler();
        let error = feed(
            &mut assembler,
            json!({"type": "response.failed", "sequence_number": 1,
                   "response": {"status": "failed",
                                "error": {"code": "server_error", "message": "boom", "param": null}}}),
        )
        .unwrap_err();
        assert_eq!(error.kind, ErrorKind::Unavailable);
        assert_eq!(
            assembler.into_answer().unwrap_err().kind,
            ErrorKind::Unavailable
        );
    }

    #[test]
    fn an_event_nobody_reads_is_skipped_without_error() {
        // Safe because the terminal object is the answer; the comment says what would end that.
        let mut assembler = assembler();
        for (sequence, kind) in [
            "response.in_progress",
            "response.web_search_call.searching",
            "response.output_text.done",
            "response.function_call_arguments.done",
        ]
        .into_iter()
        .enumerate()
        {
            let event = feed(
                &mut assembler,
                json!({"type": kind, "sequence_number": sequence as u64 + 1}),
            )
            .unwrap();
            assert!(event.is_none(), "{kind}");
        }
    }

    #[test]
    fn an_out_of_order_sequence_number_is_refused() {
        let mut assembler = assembler();
        feed(
            &mut assembler,
            json!({"type": "response.created", "sequence_number": 4, "response": {"id": "resp_1"}}),
        )
        .unwrap();
        let error = feed(
            &mut assembler,
            json!({"type": "response.created", "sequence_number": 4, "response": {"id": "resp_1"}}),
        )
        .unwrap_err();
        assert_eq!(error.kind, ErrorKind::Unusable);
        assert!(error.message.contains("out of order"), "{error:?}");
    }

    #[test]
    fn the_terminal_event_carries_the_parts_the_answer_is_built_from() {
        let mut assembler = assembler();
        feed(
            &mut assembler,
            completed(json!([
                {"type": "reasoning", "id": "rs_1", "encrypted_content": "gAAA",
                 "summary": [{"type": "summary_text", "text": "thinking"}]},
                {"type": "message", "content": [{"type": "output_text", "text": "hello"}]},
                {"type": "function_call", "id": "fc_1", "call_id": "call_1",
                 "name": "read", "arguments": "{\"path\":\"a\"}"}
            ])),
        )
        .unwrap();
        let answer = assembler.into_answer().unwrap();
        assert_eq!(answer.message.content.0.len(), 3);
        assert!(matches!(
            answer.message.content.0[0],
            Part::Reasoning { .. }
        ));
        assert_eq!(answer.finish, FinishReason::ToolCalls);
        assert_eq!(answer.message.content.tool_calls()[0].id, "call_1");
    }

    #[test]
    fn what_the_request_could_not_carry_arrives_before_what_the_answer_could_not() {
        let mut assembler = Assembler::new(
            "openai",
            ModelRef::new("openai/gpt-5").unwrap(),
            None,
            vec![Warning {
                field: crate::inference::Field::Messages,
                code: "reasoning_not_replayable".to_owned(),
                message: "a reasoning part was not replayed".to_owned(),
            }],
        );
        feed(
            &mut assembler,
            json!({"type": "response.completed", "sequence_number": 1,
                   "response": {"id": "resp_1", "status": "completed", "model": "gpt-5",
                     "output": [{"type": "message", "content": [{"type": "refusal", "refusal": "no"}]}],
                     "usage": null}}),
        )
        .unwrap();
        let answer = assembler.into_answer().unwrap();
        assert_eq!(answer.warnings.len(), 2);
        assert_eq!(answer.warnings[0].code, "reasoning_not_replayable");
        assert_eq!(answer.warnings[1].code, "refused");
    }
}
