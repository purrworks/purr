#![expect(
    clippy::unwrap_used,
    reason = "a test asserts, so a panic is how it reports the failure"
)]

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use async_trait::async_trait;

use super::*;
use crate::message::{Content, ToolArguments, ToolName};

/// A capability purr-kit does not ship, to prove that adding one does not change this crate.
trait Ledger: Send + Sync {
    fn entries(&self) -> u32;
}

impl Capability for dyn Ledger {
    const NAME: &'static str = "test/ledger";
}

struct Notebook(u32);

impl Ledger for Notebook {
    fn entries(&self) -> u32 {
        self.0
    }
}

fn empty_args() -> ToolArguments {
    ToolArguments::empty()
}

fn tool_name(name: &str) -> ToolName {
    ToolName::new(name).unwrap()
}

fn definition(name: &str) -> crate::message::ToolDefinition {
    crate::message::ToolDefinition {
        name: tool_name(name),
        description: format!("Run {name}"),
        input_schema: serde_json::json!({"type": "object"}),
    }
}

struct Plain {
    calls: AtomicU32,
}

#[async_trait]
impl Tool for Plain {
    fn definition(&self) -> crate::message::ToolDefinition {
        definition("plain")
    }

    async fn execute(
        &self,
        _binding: Binding<'_>,
        _arguments: &ToolArguments,
    ) -> crate::error::Result<Content> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(Content::text("ok"))
    }
}

struct Needy {
    calls: AtomicU32,
}

#[async_trait]
impl Tool for Needy {
    fn definition(&self) -> crate::message::ToolDefinition {
        definition("needy")
    }

    fn needs(&self) -> &'static [&'static str] {
        &[<dyn Ledger as Capability>::NAME]
    }

    async fn execute(
        &self,
        _binding: Binding<'_>,
        _arguments: &ToolArguments,
    ) -> crate::error::Result<Content> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(Content::text("ran"))
    }
}

/// A tool that answers under a name given at construction, for tests about ordering.
struct Arrived {
    name: &'static str,
    calls: AtomicU32,
}

#[async_trait]
impl Tool for Arrived {
    fn definition(&self) -> crate::message::ToolDefinition {
        definition(self.name)
    }

    async fn execute(
        &self,
        _binding: Binding<'_>,
        _arguments: &ToolArguments,
    ) -> crate::error::Result<Content> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(Content::text(self.name))
    }
}

#[test]
fn a_tool_receives_only_what_it_declared() {
    let mut set = CapSet::new();
    set.provide::<dyn Ledger>(Arc::new(Notebook(3)));

    let allow = Allow::of(&[]);
    let binding = Binding::new(set.view().narrowed(&allow));

    assert!(
        binding.get::<dyn Ledger>().is_err(),
        "a capability it did not declare is absent from its binding"
    );
    assert!(
        set.view().get::<dyn Ledger>().is_ok(),
        "the set does carry it, so the absence is the narrowing rather than the assembly"
    );
}

#[test]
fn one_value_is_found_by_its_name_and_no_other() {
    let mut set = CapSet::new();
    set.provide::<dyn Ledger>(Arc::new(Notebook(3)));

    assert!(set.has(<dyn Ledger as Capability>::NAME));
    assert!(!set.has("something/else"));
    assert_eq!(
        set.get::<dyn Ledger>().map(|ledger| ledger.entries()),
        Some(3)
    );
}

#[test]
fn providing_the_same_name_twice_replaces_it() {
    let mut set = CapSet::new();
    set.provide::<dyn Ledger>(Arc::new(Notebook(7)));
    set.provide::<dyn Ledger>(Arc::new(Notebook(9)));

    assert_eq!(set.view().len(), 1, "one value per name");
    assert_eq!(
        set.view().get::<dyn Ledger>().unwrap().entries(),
        9,
        "the second value is the one left"
    );
}

#[tokio::test]
async fn a_missing_capability_is_a_gap_this_caller_can_see() {
    let mut registry = Registry::new();
    registry.register(Arc::new(Needy {
        calls: AtomicU32::new(0),
    }));

    let empty = CapSet::new();
    assert_eq!(registry.unsatisfied(&empty), vec![tool_name("needy")]);
}

#[tokio::test]
async fn a_call_for_a_tool_that_needs_more_is_refused_and_never_runs() {
    let needy = Arc::new(Needy {
        calls: AtomicU32::new(0),
    });
    let mut registry = Registry::new();
    let counted: Arc<Needy> = Arc::clone(&needy);
    registry.register(counted);

    let empty = CapSet::new();
    let error = registry
        .call(&tool_name("needy"), &empty.view(), &empty_args())
        .await
        .unwrap_err();
    assert_eq!(error.kind, crate::ErrorKind::Unsupported);
    assert!(
        error.message.contains(<dyn Ledger as Capability>::NAME),
        "{error:?}"
    );
    assert_eq!(
        needy.calls.load(Ordering::SeqCst),
        0,
        "a refused call never reaches the tool"
    );
}

#[tokio::test]
async fn a_call_by_typed_name_reaches_the_tool() {
    let mut registry = Registry::new();
    registry.register(Arc::new(Plain {
        calls: AtomicU32::new(0),
    }));

    let set = CapSet::new();
    let content = registry
        .call(&tool_name("plain"), &set.view(), &empty_args())
        .await
        .unwrap();
    assert_eq!(content.as_text(), "ok");
}

#[tokio::test]
async fn a_name_nobody_registered_is_refused_by_name() {
    let registry = Registry::new();
    let set = CapSet::new();
    let error = registry
        .call(&tool_name("ghost"), &set.view(), &empty_args())
        .await
        .unwrap_err();
    assert_eq!(error.kind, crate::ErrorKind::NotFound);
    assert!(error.message.contains("ghost"), "{error:?}");
    assert_eq!(error.field.as_deref(), Some("tool"));
}

#[test]
fn registering_the_same_name_twice_replaces_rather_than_shadows() {
    let mut registry = Registry::new();
    registry.register(Arc::new(Plain {
        calls: AtomicU32::new(0),
    }));
    registry.register(Arc::new(Plain {
        calls: AtomicU32::new(0),
    }));
    assert_eq!(registry.definitions().len(), 1);
}

#[test]
fn a_narrowed_view_hides_what_was_not_declared() {
    let mut set = CapSet::new();
    set.provide::<dyn Ledger>(Arc::new(Notebook(3)));

    let allow = Allow::of(&[]);
    let narrowed = set.view().narrowed(&allow);
    assert!(!narrowed.has(<dyn Ledger as Capability>::NAME));
    assert!(narrowed.get::<dyn Ledger>().is_err());
    assert!(narrowed.is_empty());
    assert_eq!(set.view().len(), 1, "the set itself still holds it");
}

#[test]
fn an_application_adds_a_capability_purr_kit_does_not_ship() {
    // The point of a trait rather than an enum: purr-kit names no capability at all, and a tool reads this
    // one exactly as it would read any other.
    let mut set = CapSet::new();
    set.provide::<dyn Ledger>(Arc::new(Notebook(7)));

    let allow = Allow::of(&[<dyn Ledger as Capability>::NAME]);
    let binding = Binding::new(set.view().narrowed(&allow));

    let ledger = binding.get::<dyn Ledger>().unwrap();
    assert_eq!(ledger.entries(), 7);
    assert_eq!(binding.caps().len(), 1);
}

#[test]
fn a_binding_that_was_never_assembled_hands_out_nothing() {
    let binding = Binding::empty();
    assert!(!binding.valid());
    assert!(binding.get::<dyn Ledger>().is_err());
    assert!(binding.caps().is_empty());
}

#[test]
fn every_unsatisfied_name_is_reported_once_in_a_stable_order() {
    let set = CapSet::new();
    assert_eq!(set.missing(&[]), Vec::<&str>::new());
    assert_eq!(
        set.missing(&["b", "a", "b"]),
        vec!["a", "b"],
        "sorted and deduplicated, so a report does not depend on declaration order"
    );
}

#[test]
fn definitions_come_out_in_name_order_whatever_the_registration_order() {
    let mut registry = Registry::new();
    registry.register(Arc::new(Arrived {
        name: "zeta",
        calls: AtomicU32::new(0),
    }));
    registry.register(Arc::new(Arrived {
        name: "alpha",
        calls: AtomicU32::new(0),
    }));

    let names: Vec<String> = registry
        .definitions()
        .iter()
        .map(|definition| definition.name.as_str().to_owned())
        .collect();
    assert_eq!(names, vec!["alpha".to_owned(), "zeta".to_owned()]);
}

#[test]
fn a_tools_own_claims_are_readable_through_the_registry() {
    struct Claiming;

    #[async_trait]
    impl Tool for Claiming {
        fn definition(&self) -> crate::message::ToolDefinition {
            definition("claiming")
        }

        fn meta(&self) -> ToolMeta {
            ToolMeta {
                rate_limit_per_minute: Some(30),
                mutates_state: true,
                self_timeout: true,
            }
        }

        async fn execute(
            &self,
            _binding: Binding<'_>,
            _arguments: &ToolArguments,
        ) -> crate::error::Result<Content> {
            Ok(Content::text("ok"))
        }
    }

    let mut registry = Registry::new();
    registry.register(Arc::new(Claiming));

    let meta = registry.meta("claiming").unwrap();
    assert_eq!(meta.rate_limit_per_minute, Some(30));
    assert!(
        meta.mutates_state,
        "a caller may retry only what says it is safe"
    );
    assert!(meta.self_timeout);
    assert!(registry.meta("nobody").is_none());
}

#[test]
fn extending_registers_every_tool_and_still_replaces_by_name() {
    let mut registry = Registry::new();
    registry.extend([
        Arc::new(Arrived {
            name: "one",
            calls: AtomicU32::new(0),
        }) as Arc<dyn Tool>,
        Arc::new(Arrived {
            name: "two",
            calls: AtomicU32::new(0),
        }),
    ]);
    assert_eq!(registry.definitions().len(), 2);

    registry.extend([Arc::new(Arrived {
        name: "one",
        calls: AtomicU32::new(0),
    }) as Arc<dyn Tool>]);
    assert_eq!(
        registry.definitions().len(),
        2,
        "a name that arrives twice is one tool"
    );
}

fn call(id: &str, name: &str) -> crate::message::ToolCall {
    crate::message::ToolCall {
        id: id.to_owned(),
        name: tool_name(name),
        arguments: ToolArguments::empty(),
    }
}

#[tokio::test]
async fn a_batch_answers_every_call_in_the_order_it_received_them() {
    // The failure this guards: a batch that returned errors would hide the calls that worked, and a
    // batch that reordered would not line up with the model's tool messages.
    let mut registry = Registry::new();
    registry.extend([Arc::new(Plain {
        calls: AtomicU32::new(0),
    }) as Arc<dyn Tool>]);

    let set = CapSet::new();
    let batch = [
        call("c1", "plain"),
        call("c2", "ghost"),
        call("c3", "plain"),
    ];
    let results = registry.call_batch(&batch, &set.view()).await;

    assert_eq!(results.len(), 3);
    assert_eq!(results[0].call_id, "c1");
    assert!(!results[0].is_error);
    assert_eq!(results[1].call_id, "c2");
    assert!(results[1].is_error, "an unknown name is answerable content");
    assert!(
        results[1].content.as_text().contains("ghost"),
        "the model reads which name failed: {:?}",
        results[1].content
    );
    assert_eq!(results[2].call_id, "c3");
    assert!(!results[2].is_error);
}

#[tokio::test]
async fn a_batch_turns_a_missing_capability_into_a_result_rather_than_a_refusal() {
    let mut registry = Registry::new();
    registry.register(Arc::new(Needy {
        calls: AtomicU32::new(0),
    }));

    let set = CapSet::new();
    let results = registry
        .call_batch(&[call("c1", "needy")], &set.view())
        .await;

    assert_eq!(results.len(), 1);
    assert!(results[0].is_error);
    assert!(
        results[0]
            .content
            .as_text()
            .contains(<dyn Ledger as Capability>::NAME),
        "{:?}",
        results[0].content
    );
}

#[tokio::test]
async fn a_batch_of_nothing_is_answered_with_nothing() {
    let registry = Registry::new();
    let set = CapSet::new();
    assert!(registry.call_batch(&[], &set.view()).await.is_empty());
}
