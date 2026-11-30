//! The core has three dependencies, and every implementation is a feature a caller turns on.
//!
//! `docs/architecture.md` claims the core needs nothing beyond `serde`, `serde_json` and `async-trait`,
//! and `Cargo.toml`'s empty `default` is what lets a caller rely on it. Neither is checkable by a doc
//! comment: a fourth required entry would be invisible to every reader who trusted the sentence. So the
//! claim is asserted where a change to it would fail.
//!
//! An implementation's dependency is a different thing. It is `optional`, it is reached through
//! `dep:`, and it is therefore absent from a build that did not ask for it — which is what makes the
//! two runs of `make test` mean something. `--no-default-features` compiles the core alone;
//! `--all-features` compiles every implementation. A dependency that leaked from one into the other
//! compiles in the second run and fails in the first.
//!
//! This file used to read `[dependencies]` and expect exactly three names, which held only while there
//! was no implementation at all. It now separates the two lists, and checks something stronger than
//! either alone: every optional dependency is reachable from a feature, so none of them can be sitting
//! in the manifest where nobody can turn it on.
//!
//! What it deliberately does not do is count the implementations. A number here would be a second fact
//! to update whenever one is added, in a test whose subject is the core.

#![expect(
    clippy::unwrap_used,
    reason = "a test asserts, so a panic is how it reports the failure"
)]

use std::path::Path;

/// The three crates the core always has.
const EXPECTED: [&str; 3] = ["async-trait", "serde", "serde_json"];

/// One entry of a manifest section, with its continuation lines joined.
#[derive(Debug)]
struct Entry {
    name: String,
    body: String,
}

impl Entry {
    fn is_optional(&self) -> bool {
        self.body.contains("optional = true")
    }
}

/// Whether a value is still open: one `{` or `[` without its partner.
fn unbalanced(body: &str) -> bool {
    let opens = body.matches('{').count() + body.matches('[').count();
    let closes = body.matches('}').count() + body.matches(']').count();
    opens > closes
}

/// The entries of one section, in the order a change would read them.
///
/// A parser for one file, because the alternative is a TOML dependency in a test that exists to count
/// dependencies.
fn section(source: &str, wanted: &str) -> Vec<Entry> {
    let mut entries: Vec<Entry> = Vec::new();
    let mut inside = false;
    let mut current: Option<Entry> = None;

    for line in source.lines() {
        let trimmed = line.trim();
        if line.starts_with('[') {
            inside = line.trim_end() == wanted;
            continue;
        }
        if !inside {
            continue;
        }
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        // A wrapped inline table closes on a line of its own, at column zero, so indentation alone
        // does not say whether this is a new entry. Unbalanced brackets do.
        let open = current
            .as_ref()
            .is_some_and(|entry| unbalanced(&entry.body));
        if line.starts_with(char::is_whitespace) || open {
            // A continuation of the entry above: a multi-line table or an array.
            if let Some(entry) = current.as_mut() {
                entry.body.push('\n');
                entry.body.push_str(trimmed);
            }
            continue;
        }
        if let Some(entry) = current.take() {
            entries.push(entry);
        }
        if let Some((key, value)) = line.split_once('=') {
            current = Some(Entry {
                name: key.trim().to_owned(),
                body: value.trim().to_owned(),
            });
        }
    }
    if let Some(entry) = current {
        entries.push(entry);
    }
    entries
}

fn manifest() -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    std::fs::read_to_string(path).unwrap()
}

#[test]
fn the_core_depends_on_exactly_three_crates() {
    let dependencies = section(&manifest(), "[dependencies]");
    let required: Vec<&Entry> = dependencies.iter().filter(|e| !e.is_optional()).collect();

    // A test that read nothing would pass for the wrong reason, so the parse is checked first: some
    // implementation dependency is present and was recognised as one. The count is `>` rather than
    // `== n + 1` because the number of implementations is not this test's business — a fourth one
    // would otherwise fail a test about the core, which is the wrong reason to go red.
    assert!(
        dependencies.len() > EXPECTED.len(),
        "parsed no optional dependency: {:?}",
        dependencies.iter().map(|e| &e.name).collect::<Vec<_>>()
    );
    assert!(
        dependencies.iter().any(Entry::is_optional),
        "expected an implementation dependency, parsed {:?}",
        dependencies.iter().map(|e| &e.name).collect::<Vec<_>>()
    );
    assert_eq!(required.len(), EXPECTED.len(), "required: {required:?}");

    for expected in EXPECTED {
        assert!(
            required.iter().any(|entry| entry.name == expected),
            "{expected} is missing from the required dependencies"
        );
    }
    for entry in &required {
        assert!(
            EXPECTED.contains(&entry.name.as_str()),
            "{} is a new core dependency; an implementation's crate belongs behind a feature, and this \
             list is the one a caller relies on",
            entry.name
        );
    }
}

#[test]
fn every_optional_dependency_can_be_turned_on() {
    // The other half of "the core is three crates": a dependency behind no feature is not inert, it is
    // unreachable — installed by nothing, documented by nobody.
    let source = manifest();
    let optional: Vec<_> = section(&source, "[dependencies]")
        .into_iter()
        .filter(Entry::is_optional)
        .collect();
    assert!(
        !optional.is_empty(),
        "expected an implementation dependency to check"
    );

    let features = section(&source, "[features]");
    for entry in &optional {
        let wanted = format!("dep:{}", entry.name);
        assert!(
            features
                .iter()
                .any(|feature| feature.body.contains(&wanted)),
            "{} is optional but no feature names it as `{wanted}`",
            entry.name
        );
    }
}

#[test]
fn the_core_has_no_default_features() {
    // `default = []` is what makes `--no-default-features` mean "the core alone". A default that
    // enabled an implementation would make the first of the two runs a second copy of the second.
    let source = manifest();
    assert!(
        source.contains("default = []"),
        "the crate must declare an empty default feature set"
    );
}
