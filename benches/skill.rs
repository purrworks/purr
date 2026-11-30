//! What a catalogue costs, at the sizes a deployment actually has.
//!
//! A plain `main` rather than a criterion harness: the numbers that decide whether this code is
//! acceptable are two (build once, query per turn), and a dependency for printing them would be the
//! largest thing in the crate.
//!
//! Run with `cargo bench --features skill-directory`.
//!
//! Three of the rows are subtractions rather than measurements, which is where the interesting content
//! is:
//!
//! - `open` covers `read_dir`, `metadata`, `read_to_string`, the YAML parse, the sort **and** building
//!   the ranker, so it is one number for four costs. The row above it is the floor — reading every file
//!   and discarding it — and the difference is parsing plus indexing. At 5000 skills that difference is
//!   about 40 ms of 134 ms, which is why the ranker stays eager: making it lazy would buy a third of
//!   that at the cost of interior mutability, for a cost paid once per process.
//! - `every skill (empty query)` ranks nothing: it is the clone of the whole catalogue.
//! - `one word − empty` is therefore rank plus sort, and `one word − limit(5)` is the clone of the
//!   matches only. `limit` does **not** make ranking cheaper — every document is still scored; it only
//!   caps what is cloned.
//!
//! The fixture's descriptions all contain `documents` and `tables`, so those two queries match every
//! skill (`df = N`): the worst case for ranking, not the typical one. `tables 4` matches a tenth.

#![expect(
    clippy::expect_used,
    reason = "a benchmark that cannot build its fixture has no number to report"
)]

use std::fs;
use std::hint::black_box;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use purr::skill::index::{Directory, Live};
use purr::skill::{Query, SkillIndex};

/// A directory that removes itself.
struct Root(PathBuf);

impl Root {
    fn new(skills: usize) -> Self {
        Self::with_body(skills, 400)
    }

    /// A root whose bodies are `body` bytes: real skills are not all five hundred bytes.
    fn with_body(skills: usize, body: usize) -> Self {
        // The nonce keeps two concurrent runs from deleting each other's fixture mid-measurement.
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let nonce = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "purr-bench-{}-{nonce}-{skills}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("a temporary root");
        for index in 0..skills {
            let directory = path.join(format!("skill-{index:04}"));
            fs::create_dir_all(&directory).expect("a skill directory");
            fs::write(directory.join("SKILL.md"), manifest(index, body)).expect("a SKILL.md");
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
fn manifest(index: usize, body: usize) -> String {
    format!(
        "---\nname: skill-{index:04}\ndescription: Does thing {index} with documents and tables\n\
         metadata:\n  version: 1.{index}\n---\n\n# Skill {index}\n\n{}\n",
        "Read the input, decide what it is, then write the output. ".repeat(body / 58 + 1)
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
    // Bodies cost bytes, and bytes are what a read pays for. Comparing one size at two body lengths
    // says whether reading only the frontmatter would buy anything.
    for body in [400, 100_000] {
        let root = Root::with_body(1000, body);
        report(
            &format!("open, 1000 skills, {body}-byte bodies"),
            time(5, || Directory::open(&root.0).expect("open")),
        );
    }

    for size in [50, 200, 1000, 5000] {
        let root = Root::new(size);
        let path: &Path = &root.0;

        // The floor: reading every `SKILL.md` and throwing it away. `open` minus this is parsing plus
        // indexing, which is the part that could be made lazier.
        report(
            &format!("read every SKILL.md, no parsing, {size} skills"),
            time(5, || {
                let mut total = 0;
                for entry in std::fs::read_dir(path).expect("read_dir") {
                    let entry = entry.expect("entry");
                    if entry.path().is_dir() {
                        total += std::fs::read_to_string(entry.path().join("SKILL.md"))
                            .expect("read")
                            .len();
                    }
                }
                total
            }),
        );

        report(
            &format!("Directory::open, {size} skills"),
            time(5, || Directory::open(path).expect("open")),
        );

        // A live catalogue: one rebuild plus the diff, which is what a caller pays per reload.
        let live = Live::open(path).expect("open");
        report(
            &format!("Live::refresh, {size} skills"),
            time(5, || {
                let refresh = live.refresh().expect("refresh");
                assert!(refresh.is_empty(), "nothing changed between rebuilds");
                refresh
            }),
        );

        let directory = Directory::open(path).expect("open");
        for (label, query) in [
            ("every skill matches (one word)", "documents"),
            ("every skill matches (two words)", "tables documents"),
            ("a tenth of the catalogue", "tables 4"),
            ("a single skill (one exact term)", "0004"),
            ("a name prefix", "skill-04"),
            ("a miss", "kubernetes"),
            ("every skill (empty query, clone only)", ""),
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
