//! The tools a caller registers, and the one place a call becomes an execution.
//!
//! A registry is what the application hands its own tools to. It answers three questions and no
//! others: is there a tool by this name, did it declare a capability this program can serve, and what
//! did it return.
//!
//! # Why the binding is narrowed here
//!
//! A tool's `needs()` is a promise, and the registry is where it is kept: the binding handed to a tool
//! is narrowed to exactly the names that tool declared, even though the set holds more. A tool that did
//! not declare a name therefore cannot reach one, and the refusal happens by absence rather than by a
//! check the tool could be written to bypass.

use std::sync::Arc;

use async_trait::async_trait;

use crate::error::{Error, ErrorKind, Result};
use crate::message::{Content, ToolArguments, ToolCall, ToolDefinition, ToolName, ToolResult};

use super::binding::Binding;
use super::capability::{Allow, CapSet, CapView};

/// Advisory, execution-relevant metadata.
///
/// Every field is a claim. `mutates_state: false` is the conservative direction: a caller that does not
/// know better should assume a tool **may** mutate state, so a retry is unsafe.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ToolMeta {
    /// Calls per minute this tool can sustain. Absent means no claim.
    ///
    /// An integer, not a float: a claim that compares and serialises is not a place for rounding.
    pub rate_limit_per_minute: Option<u32>,
    /// Whether it changes state beyond returning a result.
    pub mutates_state: bool,
    /// Whether it already bounds its own execution time, so a supervisor need not impose one.
    pub self_timeout: bool,
}

/// One tool an application offers.
#[async_trait]
pub trait Tool: Send + Sync {
    /// What the model is told it accepts.
    fn definition(&self) -> ToolDefinition;

    /// The capabilities it will read, by name. Declaring nothing is what makes a tool testable with
    /// no scaffolding at all.
    fn needs(&self) -> &'static [&'static str] {
        &[]
    }

    /// Advisory metadata.
    fn meta(&self) -> ToolMeta {
        ToolMeta::default()
    }

    /// Run one call.
    ///
    /// `arguments` is the object a model produced, already checked to be one: a tool decodes it into
    /// its own type and does not re-decide whether the text was JSON. `Err` is the natural authoring
    /// style, because a dispatcher turns every failure into content the model reads — the error text
    /// is the recovery information.
    ///
    /// # Errors
    ///
    /// The tool could not do the work.
    async fn execute(&self, binding: Binding<'_>, arguments: &ToolArguments) -> Result<Content>;
}

/// The tools one caller registered, in registration order.
#[derive(Clone, Default)]
pub struct Registry {
    tools: Vec<Arc<dyn Tool>>,
}

impl Registry {
    /// An empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a tool, replacing any tool with the same name.
    ///
    /// Replacing rather than appending: two tools answering to one name would make dispatch depend on
    /// registration order, and the model only ever sees one definition per name.
    pub fn register(&mut self, tool: Arc<dyn Tool>) -> &mut Self {
        let name = tool.definition().name;
        self.tools
            .retain(|registered| registered.definition().name != name);
        self.tools.push(tool);
        self
    }

    /// Register every tool in a collection, with the same replacement rule as [`Registry::register`].
    ///
    /// The shape an assembly takes: tools arrive from several places, and a loop that called
    /// `register` would be the same three lines in every application.
    pub fn extend(&mut self, tools: impl IntoIterator<Item = Arc<dyn Tool>>) -> &mut Self {
        for tool in tools {
            self.register(tool);
        }
        self
    }

    /// Every definition, in name order.
    #[must_use]
    pub fn definitions(&self) -> Vec<ToolDefinition> {
        let mut definitions: Vec<ToolDefinition> =
            self.tools.iter().map(|tool| tool.definition()).collect();
        // Sorted by name so two identical configurations produce identical prompts whatever order
        // they were registered in. A prompt whose tool order changes between runs is a cache miss and
        // a diff nobody can explain.
        definitions.sort_by(|left, right| left.name.as_str().cmp(right.name.as_str()));
        definitions
    }

    /// The tools whose declared needs the set cannot satisfy.
    ///
    /// The construction-time check: a caller compares this with what it assembled, so a deployment gap
    /// is reported once rather than discovered by a model whose call failed for no visible reason.
    #[must_use]
    pub fn unsatisfied(&self, capabilities: &CapSet) -> Vec<ToolName> {
        self.tools
            .iter()
            .filter(|tool| !capabilities.missing(tool.needs()).is_empty())
            .map(|tool| tool.definition().name)
            .collect()
    }

    /// Run a batch of calls, answering every one of them.
    ///
    /// Sequential, in the order the calls arrived. Concurrency is a caller's decision — this crate has
    /// no runtime and will not pick one — but the order of the answers is not negotiable: a model's
    /// tool messages correspond to its calls, and a reordering is a conversation that no longer lines
    /// up.
    ///
    /// A call that cannot run becomes a [`ToolResult`] with `is_error` set — an unknown name, a
    /// capability this caller does not carry, a tool that failed. Returning an error for the batch
    /// instead would hide the calls that did work, and the model reads results rather than status
    /// codes.
    pub async fn call_batch(
        &self,
        calls: &[ToolCall],
        capabilities: &CapView<'_>,
    ) -> Vec<ToolResult> {
        let mut results = Vec::with_capacity(calls.len());
        for call in calls {
            let result = match self.call(&call.name, capabilities, &call.arguments).await {
                Ok(content) => ToolResult::ok(&call.id, content),
                Err(error) => ToolResult::failed(&call.id, error.to_string()),
            };
            results.push(result);
        }
        results
    }

    /// What a tool claims about itself, when it makes any claim.
    ///
    /// The registry does not act on these: a rate limit is a caller's limiter to enforce, and
    /// `mutates_state` is a caller's decision about whether a retry is safe. Exposing them here is
    /// what keeps the declarations from being write-only.
    #[must_use]
    pub fn meta(&self, name: &str) -> Option<ToolMeta> {
        self.get(name).map(|tool| tool.meta())
    }

    /// The tool a name refers to.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&Arc<dyn Tool>> {
        self.tools
            .iter()
            .find(|tool| tool.definition().name.as_str() == name)
    }

    /// Run one call by name.
    ///
    /// # Errors
    ///
    /// No tool has that name, the tool declared a capability this caller does not carry, or the tool
    /// itself failed.
    pub async fn call(
        &self,
        name: &ToolName,
        capabilities: &CapView<'_>,
        arguments: &ToolArguments,
    ) -> Result<Content> {
        let tool = self.get(name.as_str()).ok_or_else(|| {
            Error::new(ErrorKind::NotFound, format!("no tool named {name}")).at("tool")
        })?;

        // A tool that declared a capability the caller does not carry is a gap in the assembly. Handing
        // it a binding anyway would let it answer as though the capability were merely empty.
        let absent: Vec<&str> = tool
            .needs()
            .iter()
            .copied()
            .filter(|needed| !capabilities.has(needed))
            .collect();
        if !absent.is_empty() {
            return Err(Error::new(
                ErrorKind::Unsupported,
                format!(
                    "{name} needs {}, which this caller does not provide",
                    absent.join(", ")
                ),
            )
            .at("tool"));
        }

        let allow = Allow::of(tool.needs());
        let narrowed = capabilities.narrowed(&allow);
        tool.execute(Binding::new(narrowed), arguments).await
    }
}

impl std::fmt::Debug for Registry {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Registry")
            .field(
                "tools",
                &self
                    .definitions()
                    .iter()
                    .map(|d| &d.name)
                    .collect::<Vec<_>>(),
            )
            .finish()
    }
}
