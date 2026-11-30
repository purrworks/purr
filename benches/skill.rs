//! What a catalogue costs, at the sizes a deployment actually has.
//!
//! A plain `main` rather than a criterion harness: the numbers that decide whether this code is
//! acceptable are two (build once, query per turn), and a dependency for printing them would be the
//! largest thing in the crate.
//!
//! Run with `cargo bench --features skill-directory`.

#![expect(
    clippy::expect_used,
    reason = "a benchmark that cannot build its fixture has no number to report"
)]

use std::fs;
use std::hint::black_box;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use purr::skill::index::Directory;
use purr::skill::{Query, SkillIndex};

/// A directory that removes itself.
struct Root(PathBuf);

impl Root {
    fn new(skills: usize) -> Self {
        let path = std::env::temp_dir().join(format!("purr-bench-{}-{skills}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("a temporary root");
        for index in 0..skills {
            let directory = path.join(format!("skill-{index:04}"));
            fs::create_dir_all(&directory).expect("a skill directory");
            fs::write(directory.join("SKILL.md"), manifest(index)).expect("a SKILL.md");
        }
        Self(path)
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A body shaped like a real one: a name, a sentence, and a few sentences of body text.
fn manifest(index: usize) -> String {
    format!(
        "---\nname: skill-{index:04}\ndescription: Does thing {index} with documents and tables\n\
         metadata:\n  version: 1.{index}\n---\n\n# Skill {index}\n\n{}\n",
        "Read the input, decide what it is, then write the output. ".repeat(8)
    )
}

/// The median of a few runs: a single sample on a shared machine measures the machine.
fn median(mut samples: Vec<Duration>) -> Duration {
    samples.sort();
    samples[samples.len() / 2]
}

fn time<T>(runs: usize, mut work: impl FnMut() -> T) -> Duration {
    let mut samples = Vec::with_capacity(runs);
    for _ in 0..runs {
        let start = Instant::now();
        black_box(work());
        samples.push(start.elapsed());
    }
    median(samples)
}

fn report(label: &str, elapsed: Duration) {
    let micros = elapsed.as_secs_f64() * 1e6;
    println!("{label:<46} {micros:>10.1} µs");
}

fn main() {
    for size in [50, 200, 1000, 5000] {
        let root = Root::new(size);
        let path: &Path = &root.0;

        report(
            &format!("Directory::open, {size} skills"),
            time(5, || Directory::open(path).expect("open")),
        );

        let directory = Directory::open(path).expect("open");
        for (label, query) in [
            ("one word in the description", "documents"),
            ("two words", "tables documents"),
            ("a name prefix", "skill-04"),
            ("a miss", "kubernetes"),
            ("every skill (empty query)", ""),
        ] {
            report(
                &format!("search {label}, {size} skills"),
                time(50, || directory.search(Query::new(query)).expect("search")),
            );
        }
        report(
            &format!("search with limit(5), {size} skills"),
            time(50, || {
                directory
                    .search(Query::new("documents").limit(5))
                    .expect("search")
            }),
        );
    }
}
