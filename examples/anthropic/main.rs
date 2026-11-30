//! Run with `ANTHROPIC_API_KEY=... cargo run --example anthropic --features anthropic`.
//!
//! Three calls and not seven, because this wire has one endpoint: the differences a reader needs to
//! see — a tool result travelling inside a user message, an answer assembled out of increments — are
//! inside `POST /v1/messages` rather than between routes. Change the model name below to what your
//! deployment serves.

use std::io::Write as _;

use purr_kit::inference::driver::anthropic::{
    Anthropic, Auth, CacheControl, Config, MessagesOptions, Thinking, ThinkingDisplay, ToolChoice,
};
use purr_kit::inference::{GenerateResponse, ModelRef, ModelRequest, Provider, StreamEvent};
use purr_kit::{
    CacheTtl, Content, Error, ErrorKind, Message, Part, Role, ToolDefinition, ToolName, ToolResult,
};
use serde_json::json;

mod receipt;

/// The model every call below asks for: change it to what your account or gateway serves.
const MODEL: &str = "anthropic/claude-sonnet-4-5";

type ExampleResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let key = match std::env::var("ANTHROPIC_API_KEY") {
        Ok(key) if !key.is_empty() => key,
        _ => {
            eprintln!(
                "Set ANTHROPIC_API_KEY, then run: cargo run --example anthropic --features anthropic"
            );
            return;
        }
    };
    // This host wants the credential in `x-api-key` and a version in `anthropic-version`; the driver
    // sends the version for every caller, so only the credential is the application's to hold.
    let config = Config::new(Auth::Header {
        name: "x-api-key".to_owned(),
        value: key,
    });
    let driver = match Anthropic::new(config) {
        Ok(driver) => driver,
        Err(error) => {
            eprintln!("Could not build the Anthropic driver: {error}");
            return;
        }
    };
    let provider = driver.provider();

    attempt("text", text_turn(&provider)).await;
    attempt("tool", tool_round_trip(&provider)).await;
    attempt("stream", streamed_turn(&provider)).await;

    // The same driver, read for what an answer carries rather than for what it can do.
    attempt("receipt", receipt::run(&provider)).await;
}

/// What one answer's identifiers and account look like, on one line.
fn account(response: &GenerateResponse) {
    println!(
        "  model={} request_id={:?} response_id={:?} input={} output={} cache_read={:?} cache_write={:?} uncached={:?} reasoning={:?}",
        response.model,
        response.outcome.receipt.request_id,
        response.outcome.receipt.response_id,
        response.outcome.usage.input_tokens,
        response.outcome.usage.output_tokens,
        response.outcome.usage.input.cache_read_tokens,
        response.outcome.usage.input.cache_write_tokens,
        response.outcome.usage.input.uncached_tokens,
        response.outcome.usage.details.output.reasoning_tokens,
    );
}

/// Report a call's failure without hiding the calls that follow it.
async fn attempt(label: &str, call: impl std::future::Future<Output = ExampleResult>) {
    if let Err(error) = call.await {
        eprintln!("{label}: model={MODEL} failed: {error}");
    }
}

async fn text_turn(provider: &Provider) -> ExampleResult {
    let response = provider
        .generate(ModelRequest {
            model: Some(ModelRef::new(MODEL)?),
            messages: vec![Message::user(
                "In one sentence, what can an application build with purr-kit?",
            )]
            .into(),
            ..ModelRequest::default()
        })
        .await?;
    println!(
        "text: model={} response_id={:?} text={:?} input_tokens={} output_tokens={}",
        response.model,
        response.outcome.receipt.response_id,
        response.message.content.as_text(),
        response.outcome.usage.input_tokens,
        response.outcome.usage.output_tokens
    );
    account(&response);
    Ok(())
}

async fn tool_round_trip(provider: &Provider) -> ExampleResult {
    let read_file = ToolDefinition {
        name: ToolName::new("read_file")?,
        description: "Read a UTF-8 text file at the given path.".to_owned(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "The file path to read" }
            },
            "required": ["path"],
            "additionalProperties": false
        }),
    };
    let mut conversation = vec![Message::user(
        "Call read_file exactly once for hello.txt, then wait for its contents. Do not answer from memory.",
    )];
    let first = provider
        .generate(ModelRequest {
            model: Some(ModelRef::new(MODEL)?),
            messages: conversation.clone().into(),
            tools: vec![read_file.clone()].into(),
            ..ModelRequest::default()
        })
        .await?;
    let call = first
        .message
        .content
        .tool_calls()
        .into_iter()
        .next()
        .cloned()
        .ok_or_else(|| {
            Error::new(
                ErrorKind::Unusable,
                "the model answered without calling read_file",
            )
        })?;
    println!(
        "tool-call: model={} name={} arguments={} stop={:?}",
        first.model,
        call.name,
        call.arguments.raw(),
        first.finish
    );

    // The application owns tool execution. Keep the whole assistant turn so the `tool_use` block —
    // and any thinking signature it carries — is replayed verbatim, then answer that call by id.
    conversation.push(first.message);
    let result = ToolResult::ok(
        call.id,
        Content::text("Hello from a file read by the application.\n"),
    );
    // This wire has no tool role: the result is a `tool_result` block inside a *user* message, and N
    // results of one assistant turn travel in one message rather than in N.
    conversation.push(Message {
        role: Role::Tool,
        content: Content::new([Part::ToolResult { result }]),
        metadata: None,
    });
    let final_answer = provider
        .generate(ModelRequest {
            model: Some(ModelRef::new(MODEL)?),
            messages: conversation.into(),
            tools: vec![read_file].into(),
            ..ModelRequest::default()
        })
        .await?;
    println!(
        "tool-result: model={} final_text={:?} (the result went back as a tool_result block in a user message)",
        final_answer.model,
        final_answer.message.content.as_text()
    );
    Ok(())
}

async fn streamed_turn(provider: &Provider) -> ExampleResult {
    let mut stream = provider
        .generate_stream(ModelRequest {
            model: Some(ModelRef::new(MODEL)?),
            messages: vec![Message::user(
                "Count from one to five, with one word per number.",
            )]
            .into(),
            ..ModelRequest::default()
        })
        .await?;
    print!("stream-fragments: model={MODEL} text=");
    std::io::stdout().flush()?;
    while let Some(event) = stream.next().await {
        match event {
            Ok(StreamEvent::Text { text, .. }) => {
                print!("{text}");
                std::io::stdout().flush()?;
            }
            Ok(_) => {}
            Err(error) => {
                println!();
                stream.close().await;
                return Err(error.into());
            }
        }
    }
    println!();

    // The fragments above are only a preview: `message_stop` carries nothing on this wire, so the
    // answer exists only once the driver has assembled it from what arrived.
    let response = stream.result()?;
    println!(
        "stream: model={} final_text={:?} input_tokens={} output_tokens={}",
        response.model,
        response.message.content.as_text(),
        response.outcome.usage.input_tokens,
        response.outcome.usage.output_tokens
    );
    account(&response);
    Ok(())
}
