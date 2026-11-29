//! The tools a caller registers, and the one place a call becomes an execution.
//!
//! A registry is what the application hands its own tools to. It answers three questions and no
//! others: is there a tool by this name, did it declare a capability this program can serve, and what
//! did it return.
//!
//! # Why the binding is narrowed here
//!
//! A tool's `needs()` is a promise, and the registry is where it is kept: the binding handed to a tool
//! is narrowed to exactly the kinds that tool declared, even though the set holds more. A tool that did
//! not declare a kind therefore cannot reach one, and the refusal happens by absence rather than by a
//! check the tool could be written to bypass.

use std::sync::Arc;

use async_trait::async_trait;

use crate::error::{Error, ErrorKind, Result};
use crate::message::{Content, ToolDefinition};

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

    /// The capabilities it will read. Declaring nothing is what makes a tool testable with no
    /// scaffolding at all.
    fn needs(&self) -> &'static [crate::tool::Kind] {
        &[]
    }

    /// Advisory metadata.
    fn meta(&self) -> ToolMeta {
        ToolMeta::default()
    }

    /// Run one call.
    ///
    /// `Err` is the natural authoring style: a dispatcher turns every failure into content the model
    /// reads, because the error text is the recovery information.
    ///
    /// # Errors
    ///
    /// The tool could not do the work.
    async fn execute(&self, binding: Binding<'_>, arguments: &str) -> Result<Content>;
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

    /// Every definition, in registration order.
    #[must_use]
    pub fn definitions(&self) -> Vec<ToolDefinition> {
        self.tools.iter().map(|tool| tool.definition()).collect()
    }

    /// The tools whose declared needs the set cannot satisfy.
    ///
    /// The construction-time check: a caller compares this with what it assembled, so a deployment gap
    /// is reported once rather than discovered by a model whose call failed for no visible reason.
    #[must_use]
    pub fn unsatisfied(&self, capabilities: &CapSet) -> Vec<String> {
        self.tools
            .iter()
            .filter(|tool| !capabilities.missing(tool.needs()).is_empty())
            .map(|tool| tool.definition().name.to_string())
            .collect()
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
    /// No tool has that name, the tool declared a capability this set does not carry, or the tool
    /// itself failed.
    pub async fn call(
        &self,
        name: &str,
        capabilities: &CapView<'_>,
        arguments: &str,
    ) -> Result<Content> {
        let tool = self.get(name).ok_or_else(|| {
            Error::new(ErrorKind::NotFound, format!("no tool named {name}")).at("tool")
        })?;

        // A tool that declared a capability the caller does not carry is a gap in the assembly. Handing
        // it a binding anyway would let it answer as though the capability were merely empty.
        let missing = tool.needs().to_vec();
        let allow = Allow::of(&missing);
        let narrowed = capabilities.narrowed(&allow);
        let absent: Vec<&str> = missing
            .iter()
            .copied()
            .filter(|kind| !capabilities.permits(*kind))
            .map(|kind| kind.as_str())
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
