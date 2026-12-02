//! A real MCP server, in this process, driven through [`Mcp`](super::Mcp).
//!
//! The pair of streams a test hands to [`Mcp::stream`](super::Mcp::stream) is a `tokio::io::duplex`,
//! so the server below is the one a caller would reach over a pipe or a socket: it decodes frames,
//! runs the router and answers on the wire. Nothing here mocks the protocol, which is the point —
//! what these tests hold is this crate's mapping, and a mapping tested against a mock proves only that
//! the mock agrees with it.
//!
//! What is not exercised here is a child process and an HTTP endpoint. A child's handshake needs a
//! server binary this crate does not ship, so `Mcp::child` is covered up to the rule it shares with
//! every target — construction connects to nothing — and the reconnect below is asserted on the
//! transport that cannot come back, which is the harder half of the same rule. The HTTP transport's
//! endpoint is the SDK's rather than this adapter's; what this adapter adds to it is the mapping, the
//! listing and the connection state, and those are the same on every wire.

#![expect(
    clippy::unwrap_used,
    reason = "a test asserts, so a panic is how it reports the failure"
)]

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, ListToolsResult,
    PaginatedRequestParams, Resource, ResourceContents, ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer, ServerHandler, ServiceExt};
use serde_json::json;

use crate::error::ErrorKind;
use crate::message::{
    Content, MediaSource, Part, ToolArguments, ToolCall, ToolDefinition, ToolName,
};
use crate::tool::{CapSet, Mcp, Registry, Source};

use super::transport::{Streams, Target};

/// A server whose answers are the blocks this adapter has to map, and which counts what it was asked.
struct Server {
    /// How many `tools/list` requests arrived, so a test can see whether a listing reconnected.
    listings: Arc<AtomicU32>,
    /// How many `tools/call` requests arrived, so a test can see whether a call was repeated.
    calls: Arc<AtomicU32>,
    /// Whether this server also lists a tool whose name this crate cannot carry.
    bad_name: bool,
}

impl Server {
    fn new() -> Self {
        Self {
            listings: Arc::new(AtomicU32::new(0)),
            calls: Arc::new(AtomicU32::new(0)),
            bad_name: false,
        }
    }
}

/// The schema every listed tool carries, as a server would write it.
fn schema() -> rmcp::model::JsonObject {
    serde_json::from_value(json!({
        "type": "object",
        "properties": {"text": {"type": "string"}},
        "required": ["text"],
    }))
    .unwrap()
}

/// One tool as a server lists it: a name, a description and a schema with a property in it.
fn listed(name: &str, description: &str) -> Tool {
    Tool::new(name.to_owned(), description.to_owned(), schema())
}

impl ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        self.listings.fetch_add(1, Ordering::SeqCst);
        let mut tools = vec![
            listed("echo", "Echo the text back"),
            listed("failing", "Fail, and say why"),
            listed("structured", "Answer with structured content"),
            listed("blob", "Answer with a resource that is not base64"),
        ];
        if self.bad_name {
            tools.push(listed("not a name", "A name no provider can carry"));
        }
        Ok(ListToolsResult::with_all_items(tools))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let result = match request.name.as_ref() {
            "echo" => {
                let text = request
                    .arguments
                    .as_ref()
                    .and_then(|arguments| arguments.get("text"))
                    .and_then(|text| text.as_str())
                    .unwrap_or("<no text>");
                CallToolResult::success(vec![ContentBlock::text(text)])
            }
            "failing" => {
                let mut result =
                    CallToolResult::success(vec![ContentBlock::text("it did not work")]);
                result.is_error = Some(true);
                result
            }
            "structured" => {
                let mut result = CallToolResult::success(Vec::new());
                result.structured_content = Some(json!({"answer": 42}));
                result
            }
            "blob" => CallToolResult::success(vec![ContentBlock::resource(
                ResourceContents::BlobResourceContents {
                    uri: "file:///tmp/notes.bin".to_owned(),
                    mime_type: Some("application/octet-stream".to_owned()),
                    blob: "not base64!".to_owned(),
                    meta: None,
                },
            )]),
            other => {
                return Err(ErrorData::invalid_params(
                    format!("{other} is not a tool of this server"),
                    None,
                ));
            }
        };
        Ok(result.into())
    }
}

/// One connection: a source, the server it reaches, and what that server was asked.
struct Connected {
    source: Mcp,
    calls: Arc<AtomicU32>,
    /// The server's task, kept so that a test can end the connection by ending it.
    server: tokio::task::JoinHandle<()>,
}

impl Connected {
    /// Connect a source to a server over a duplex pair.
    fn new(server: Server) -> Self {
        let calls = Arc::clone(&server.calls);
        let (reader, writer, task) = pair(server);
        Self {
            source: Mcp::stream("in-process", reader, writer),
            calls,
            server: task,
        }
    }
}

/// One end of a duplex pair, and the server answering on the other.
fn pair(
    server: Server,
) -> (
    tokio::io::ReadHalf<tokio::io::DuplexStream>,
    tokio::io::WriteHalf<tokio::io::DuplexStream>,
    tokio::task::JoinHandle<()>,
) {
    let (client, server_side) = tokio::io::duplex(1 << 16);
    let (reader, writer) = tokio::io::split(client);
    let (server_reader, server_writer) = tokio::io::split(server_side);
    let task = tokio::spawn(async move {
        // `serve` returns once the handshake is done; the connection lives in the service's own task,
        // so waiting is what keeps this server answering.
        if let Ok(running) = server.serve((server_reader, server_writer)).await {
            let _ = running.waiting().await;
        }
    });
    (reader, writer, task)
}

/// The definitions a source lists, in the order the server gave them.
async fn definitions(source: &Mcp) -> Vec<ToolDefinition> {
    source
        .list()
        .await
        .unwrap()
        .iter()
        .map(|tool| tool.definition())
        .collect()
}

/// The error a listing answered with, or a panic naming what came back instead.
async fn listing_error(source: &Mcp) -> crate::Error {
    match source.list().await {
        Ok(tools) => panic!("expected a refused listing, got {} tools", tools.len()),
        Err(error) => error,
    }
}

/// What a tool answers, with no capability assembled: a source's tools declare none.
async fn call(tool: &Arc<dyn crate::tool::Tool>) -> crate::Result<Content> {
    let caps = CapSet::new();
    let binding = crate::tool::Binding::new(caps.view());
    tool.execute(binding, &ToolArguments::empty()).await
}

#[tokio::test]
async fn a_listing_arrives_with_its_names_descriptions_and_schemas_intact() {
    let connected = Connected::new(Server::new());
    let definitions = definitions(&connected.source).await;

    assert_eq!(
        definitions
            .iter()
            .map(|definition| definition.name.as_str())
            .collect::<Vec<_>>(),
        ["echo", "failing", "structured", "blob"],
        "the listing is mapped whole, in the order the server gave"
    );

    let echo = definitions
        .iter()
        .find(|definition| definition.name.as_str() == "echo")
        .unwrap();
    assert_eq!(echo.description, "Echo the text back");
    assert_eq!(
        echo.input_schema,
        json!({
            "type": "object",
            "properties": {"text": {"type": "string"}},
            "required": ["text"],
        }),
        "the schema is the server's, copied rather than reinterpreted"
    );
    assert!(
        echo.input_schema.is_object(),
        "a definition's schema has to stay a JSON object"
    );
}

#[tokio::test]
async fn a_tool_a_source_lists_declares_no_capability() {
    let connected = Connected::new(Server::new());
    let tools = connected.source.list().await.unwrap();
    assert!(!tools.is_empty(), "the server listed nothing to check");
    for tool in &tools {
        assert!(
            tool.needs().is_empty(),
            "{} declares a capability, and a capability is a handle into this process",
            tool.definition().name
        );
    }
}

#[tokio::test]
async fn a_call_returns_the_text_the_server_sent() {
    let connected = Connected::new(Server::new());
    let tools = connected.source.list().await.unwrap();
    let echo = tools
        .iter()
        .find(|tool| tool.definition().name.as_str() == "echo")
        .unwrap();

    let caps = CapSet::new();
    let content = echo
        .execute(
            crate::tool::Binding::new(caps.view()),
            &ToolArguments::new(r#"{"text":"hello"}"#).unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        content,
        Content::text("hello"),
        "the argument object crossed the wire as the model wrote it"
    );
    assert_eq!(connected.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_result_the_server_marks_as_an_error_reaches_the_model_as_one() {
    let connected = Connected::new(Server::new());
    let mut registry = Registry::new();
    registry.add_source(Arc::new(connected.source) as Arc<dyn Source>);
    registry.refresh().await;

    let results = registry
        .call_batch(
            &[ToolCall {
                id: "call-1".to_owned(),
                name: ToolName::new("failing").unwrap(),
                arguments: ToolArguments::empty(),
            }],
            &CapSet::new().view(),
        )
        .await;

    assert_eq!(results.len(), 1, "every call is answered");
    assert!(results[0].is_error, "{:?}", results[0]);
    assert!(
        results[0].content.as_text().contains("it did not work"),
        "the server's own words reach the model: {:?}",
        results[0].content
    );
}

#[tokio::test]
async fn a_resource_that_is_not_base64_is_refused_rather_than_read_as_empty_bytes() {
    let connected = Connected::new(Server::new());
    let tools = connected.source.list().await.unwrap();
    let blob = tools
        .iter()
        .find(|tool| tool.definition().name.as_str() == "blob")
        .unwrap();

    let error = call(blob).await.unwrap_err();
    assert_eq!(error.kind, ErrorKind::Unusable, "{error}");
    assert!(
        error.message.contains("resource"),
        "the refusal names the block it could not map: {error}"
    );
}

#[tokio::test]
async fn a_structured_answer_is_a_data_part_rather_than_an_empty_result() {
    let connected = Connected::new(Server::new());
    let tools = connected.source.list().await.unwrap();
    let structured = tools
        .iter()
        .find(|tool| tool.definition().name.as_str() == "structured")
        .unwrap();

    assert_eq!(
        call(structured).await.unwrap().0,
        vec![Part::Data {
            media_type: Some("application/json".to_owned()),
            value: json!({"answer": 42}),
        }],
        "a call that answered something does not answer nothing"
    );
}

#[tokio::test]
async fn a_tool_named_beyond_what_this_crate_can_carry_is_refused_rather_than_skipped() {
    let connected = Connected::new(Server {
        bad_name: true,
        ..Server::new()
    });

    let error = listing_error(&connected.source).await;
    assert_eq!(error.kind, ErrorKind::Invalid, "{error}");
    assert_eq!(error.field.as_deref(), Some("tool.name"), "{error}");
}

#[test]
fn a_constructor_needs_no_runtime_and_reaches_nothing() {
    // Construction is a value, not an action: no runtime to be on, no command to spawn, no URL to
    // dial. This is the rule a caller relies on when it assembles its registry before the runtime
    // exists.
    let mut command = tokio::process::Command::new("purr-kit-no-such-server");
    command.arg("--stdio");
    let child = Mcp::child("spawned", command);
    let streamed = Mcp::stream("streamed", tokio::io::empty(), tokio::io::sink());
    let http = Mcp::http("dialled", "http://127.0.0.1:1/mcp");

    for (source, name) in [
        (&child, "spawned"),
        (&streamed, "streamed"),
        (&http, "dialled"),
    ] {
        assert_eq!(
            source.name(),
            name,
            "the name is the caller's, not one read out of a handshake"
        );
    }
}

#[tokio::test]
async fn an_http_source_reports_an_endpoint_that_answers_nothing() {
    // A port on loopback with nothing behind it: the constructor records the URL, and the first
    // listing is what fails, with the source's name in the message.
    let source = Mcp::http("remote", "http://127.0.0.1:1/mcp");
    let error = listing_error(&source).await;
    assert_eq!(error.kind, ErrorKind::Unavailable, "{error}");
    assert!(error.message.contains("remote"), "{error}");
}

#[tokio::test]
async fn two_listings_reuse_the_one_connection() {
    // A second connection on these streams is impossible — the first consumed them — so a second
    // listing that answers proves the connection was reused rather than reopened.
    let connected = Connected::new(Server::new());
    assert_eq!(definitions(&connected.source).await.len(), 4);
    assert_eq!(definitions(&connected.source).await.len(), 4);
}

#[tokio::test]
async fn nothing_is_reached_before_the_first_listing() {
    // A command that does not exist: if construction spawned it, this would fail here, and a
    // constructor that touched the filesystem would be the one place a caller cannot check for it.
    let source = Mcp::child("ghost", {
        let mut command = tokio::process::Command::new("purr-kit-no-such-server");
        command.arg("--stdio");
        command
    });

    let error = listing_error(&source).await;
    assert_eq!(error.kind, ErrorKind::Unavailable, "{error}");
    assert!(
        error.message.contains("ghost"),
        "the failure names the source that could not be reached: {error}"
    );
}

#[tokio::test]
async fn a_call_through_a_lost_connection_fails_rather_than_reconnecting() {
    let mut connected = Connected::new(Server::new());
    let tools = connected.source.list().await.unwrap();
    let echo = tools
        .iter()
        .find(|tool| tool.definition().name.as_str() == "echo")
        .unwrap()
        .clone();

    // The server goes away, which ends the transport under the connection that listed these tools.
    connected.server.abort();
    let _ = (&mut connected.server).await;

    // A tool is bound to the connection that listed it: a call fails rather than reconnecting, because
    // a tool may already have run and repeating one is the caller's decision.
    let error = call(&echo).await.unwrap_err();
    assert_eq!(error.kind, ErrorKind::Unavailable, "{error}");
    assert_eq!(
        connected.calls.load(Ordering::SeqCst),
        0,
        "the call never reached a server, so nothing ran twice"
    );
}

#[tokio::test]
async fn a_lost_connection_is_replaced_by_the_next_listing() {
    let mut connected = Connected::new(Server::new());
    assert_eq!(definitions(&connected.source).await.len(), 4);
    connected.server.abort();
    let _ = (&mut connected.server).await;

    // The two streams behind a lost source cannot come back, so this swaps in a fresh pair to stand
    // for what a child process and an endpoint do by themselves: spawn or dial again. What is under
    // test is the decision `list` makes — a connection that is gone is dropped and `connect` runs a
    // second time — and the fields below are the ones that decision reads.
    let (reader, writer, _replacement) = pair(Server::new());
    {
        let mut state = connected.source.state.lock().await;
        state.target = Target::Streams(Some(Streams::new(reader, writer)));
    }

    let definitions = definitions(&connected.source).await;
    assert_eq!(definitions.len(), 4, "the replacement answered a listing");
}

#[tokio::test]
async fn a_stream_source_says_it_cannot_reconnect_instead_of_pretending() {
    let mut connected = Connected::new(Server::new());
    assert_eq!(definitions(&connected.source).await.len(), 4);
    connected.server.abort();
    let _ = (&mut connected.server).await;

    let error = listing_error(&connected.source).await;
    assert_eq!(error.kind, ErrorKind::Unavailable, "{error}");
    assert!(
        error.message.contains("cannot be reconnected"),
        "the failure says which source it is and what it cannot do: {error}"
    );
}

#[tokio::test]
async fn a_result_that_does_not_decode_is_refused_rather_than_read_as_an_empty_result() {
    // The one case a server's own types cannot express: a block whose `type` the protocol does not
    // define. The client's decoder refuses it, and what this test holds is that the refusal reaches
    // the caller as an `Err` rather than as a result with nothing in it — "the tool returned nothing"
    // is an answer the server did not give.
    let (client, server_side) = tokio::io::duplex(1 << 16);
    let (reader, writer) = tokio::io::split(client);
    let source = Mcp::stream("hand-written", reader, writer);
    let wire = tokio::spawn(undecodable(server_side));

    let tools = source.list().await.unwrap();
    assert_eq!(tools.len(), 1, "the listing itself is an ordinary one");

    let Err(error) = call(&tools[0]).await else {
        panic!("a result that did not decode must not read as an empty answer");
    };
    assert_eq!(error.kind, ErrorKind::Unusable, "{error}");
    assert!(
        error.message.contains("hologram"),
        "the failure names the tool it was answering for: {error}"
    );
    wire.abort();
}

/// A wire that answers by hand, for the one exchange a typed server cannot produce.
///
/// The protocol version is echoed from the request rather than written here, so the only thing this
/// stub knows about the protocol is the shape of three frames.
async fn undecodable(server_side: tokio::io::DuplexStream) {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

    let (read, mut write) = tokio::io::split(server_side);
    let mut lines = tokio::io::BufReader::new(read).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let Ok(frame) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        // A notification carries no id and takes no answer.
        let (Some(id), Some(method)) = (
            frame.get("id").cloned(),
            frame.get("method").and_then(|method| method.as_str()),
        ) else {
            continue;
        };
        let result = match method {
            "initialize" => json!({
                "protocolVersion": frame["params"]["protocolVersion"],
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "hand-written", "version": "0"},
            }),
            "tools/list" => json!({
                "tools": [{"name": "hologram", "description": "Answer with an unknown block", "inputSchema": {"type": "object"}}],
            }),
            _ => json!({"content": [{"type": "hologram", "data": "x"}]}),
        };
        let answer = json!({"jsonrpc": "2.0", "id": id, "result": result});
        if write
            .write_all(format!("{answer}\n").as_bytes())
            .await
            .is_err()
        {
            return;
        }
    }
}

#[tokio::test]
async fn an_inlined_payload_arrives_as_the_bytes_it_encoded() {
    let inline = MediaSource::Inline {
        media_type: "image/png".to_owned(),
        bytes: b"hello".to_vec(),
    };
    let parts = super::content::parts(&CallToolResult::success(vec![
        ContentBlock::image("aGVsbG8=", "image/png"),
        ContentBlock::audio("aGVsbG8=", "image/png"),
    ]))
    .unwrap();
    assert_eq!(
        parts.0,
        vec![
            Part::Image {
                source: inline.clone(),
            },
            Part::Audio {
                source: inline,
                format: None,
                duration_millis: None,
            },
        ],
        "a block's media type is its own, and a format or a duration nobody measured stays absent"
    );
}

#[tokio::test]
async fn a_text_resource_arrives_as_its_text_and_a_link_as_its_uri() {
    let text = super::content::parts(&CallToolResult::success(vec![ContentBlock::embedded_text(
        "file:///tmp/notes.txt",
        "the notes",
    )]))
    .unwrap();
    assert_eq!(
        text.0,
        vec![Part::Text {
            text: "the notes".to_owned(),
        }]
    );

    let link = super::content::parts(&CallToolResult::success(vec![ContentBlock::ResourceLink(
        Resource::new("https://example.invalid/notes.txt", "notes.txt"),
    )]))
    .unwrap();
    assert_eq!(
        link.0,
        vec![Part::File {
            source: MediaSource::Url {
                media_type: "application/octet-stream".to_owned(),
                url: "https://example.invalid/notes.txt".to_owned(),
            },
            name: Some("notes.txt".to_owned()),
        }]
    );
}
