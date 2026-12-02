//! `error!` must not exist in this crate.
//!
//! The rule is that a failure a caller must handle is an `Err`; a failure logged instead is one nobody
//! acts on. A rule nobody can check is a preference, so the source is read and the word is looked for.
//! The precedent is `tests/core_dependencies.rs`, which reads the manifest for the same reason: the
//! claim is about the crate, and no unit test can make it.
//!
//! It scans for the *call*, `error!(`, rather than for the word: `ErrorKind`, an `error` variable and
//! a doc comment about errors are all fine, and a test that failed on those would be a test people
//! switch off.

#![expect(
    clippy::unwrap_used,
    reason = "a test asserts, so a panic is how it reports the failure"
)]

use std::path::{Path, PathBuf};

/// Every `.rs` file under `src/`, in a stable order.
fn sources() -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut queue = vec![Path::new(env!("CARGO_MANIFEST_DIR")).join("src")];
    while let Some(directory) = queue.pop() {
        for entry in std::fs::read_dir(&directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                queue.push(path);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                found.push(path);
            }
        }
    }
    found.sort();
    found
}

#[test]
fn no_source_file_logs_at_the_error_level() {
    let files = sources();
    // A test that read no files would pass for the wrong reason, and this one deletes a rule if it
    // does: the scan is the whole subject.
    assert!(
        files.len() > 10,
        "found only {} source files under src/, so the scan read nothing",
        files.len()
    );

    let mut offenders = Vec::new();
    for path in &files {
        let source = std::fs::read_to_string(path).unwrap();
        for (index, line) in source.lines().enumerate() {
            // A doc comment naming the rule is a sentence about it, not a call.
            if line.trim_start().starts_with("//") {
                continue;
            }
            if line.contains("error!(") {
                offenders.push(format!("{}:{}", path.display(), index + 1));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "a failure the caller must handle is an `Err`, not a log line: {offenders:?}"
    );
}
