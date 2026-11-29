#![expect(
    clippy::unwrap_used,
    reason = "a test asserts, so a panic is how it reports the failure"
)]

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use async_trait::async_trait;

use super::*;
use crate::message::{Content, ToolName};

fn definition(name: &str) -> crate::message::ToolDefinition {
    crate::message::ToolDefinition {
        name: ToolName::new(name).unwrap(),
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
        _arguments: &str,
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

    fn needs(&self) -> &'static [Kind] {
        &[Kind::Skills]
    }

    async fn execute(
        &self,
        _binding: Binding<'_>,
        _arguments: &str,
    ) -> crate::error::Result<Content> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(Content::text("ran"))
    }
}

#[tokio::test]
async fn a_tool_receives_only_what_it_declared() {
    let set = CapSet::new();
    let view = set.view();
    // Nothing declared, nothing handed out.
    assert!(view.file_tree().is_none());
    assert!(view.skills().is_none());
}

#[tokio::test]
async fn a_missing_capability_is_a_gap_this_caller_can_see() {
    let mut registry = Registry::new();
    registry.register(Arc::new(Needy {
        calls: AtomicU32::new(0),
    }));

    let empty = CapSet::new();
    assert_eq!(registry.unsatisfied(&empty), vec!["needy".to_owned()]);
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
        .call("needy", &empty.view(), "{}")
        .await
        .unwrap_err();
    assert_eq!(error.kind, crate::ErrorKind::Unsupported);
    assert!(error.message.contains("skills"), "{error:?}");
    assert_eq!(
        needy.calls.load(Ordering::SeqCst),
        0,
        "a refused call never reaches the tool"
    );
}

#[tokio::test]
async fn a_call_by_name_reaches_the_tool() {
    let mut registry = Registry::new();
    registry.register(Arc::new(Plain {
        calls: AtomicU32::new(0),
    }));

    let set = CapSet::new();
    let content = registry.call("plain", &set.view(), "{}").await.unwrap();
    assert_eq!(content.as_text(), "ok");
}

#[tokio::test]
async fn a_name_nobody_registered_is_refused_by_name() {
    let registry = Registry::new();
    let set = CapSet::new();
    let error = registry.call("ghost", &set.view(), "{}").await.unwrap_err();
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

    struct Tree;

    impl FileTree for Tree {
        fn read(&self, _path: &str) -> crate::error::Result<Vec<u8>> {
            Ok(Vec::new())
        }
        fn write(&self, _path: &str, _bytes: &[u8]) -> crate::error::Result<()> {
            Ok(())
        }
        fn roots(&self) -> (Vec<String>, Vec<String>) {
            (Vec::new(), Vec::new())
        }
    }

    set.provide(Capability::FileTree(Arc::new(Tree)));
    let allow = Allow::of(&[]);
    let narrowed = set.view().narrowed(&allow);
    assert!(narrowed.file_tree().is_none());
    assert!(narrowed.is_empty());
}
