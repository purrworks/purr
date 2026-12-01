//! What reading a session's output costs, at the sizes a log holds.
//!
//! A plain `main` rather than a criterion harness, for the reason `benches/skill.rs` gives: the rows
//! that matter are three, and a dependency to print them would be the largest thing in the crate.
//!
//! The process is **setup, not part of the measurement**: one child prints the output once, this waits
//! for it to end, and every row after that replays the log through `Session::read`. A `fork`+`exec` in
//! the loop would measure the machine's scheduling rather than the log, which is exactly why the host
//! has no bench that spawns per sample.
//!
//! What the rows are:
//!
//! - `one chunk` is the smallest page: the lock, the watch subscription and one cloned chunk, which is
//!   the per-call cost a caller pays whatever the page size.
//! - `a page` is 64 KiB, the size `collect` asks for, so it is the cost a drain actually pays.
//! - `replay the log` is every page from zero to the end, and it is the number that grows with the
//!   output: the two rows above are constant in the log's size, this one is not.
//!
//! Run with `cargo bench --features sandbox-local`.

#![expect(
    clippy::expect_used,
    reason = "a benchmark that cannot build its fixture has no number to report"
)]

use std::hint::black_box;
use std::time::{Duration, Instant};

use purr_kit::sandbox::host::local::Local;
use std::sync::Arc;

use purr_kit::sandbox::{Confine, Sandbox, Session, SessionManager, SessionSpec};

/// Lines the child prints. At 33 bytes a line this is about 660 KiB, which the default cap keeps.
const LINES: usize = 20_000;

/// The median of a few runs: a single sample on a shared machine measures the machine.
fn median(mut samples: Vec<Duration>) -> Duration {
    samples.sort();
    samples[samples.len() / 2]
}

fn time_rows(runs: usize, mut work: impl FnMut()) -> Duration {
    let mut samples = Vec::with_capacity(runs);
    for _ in 0..runs {
        let start = Instant::now();
        work();
        samples.push(start.elapsed());
    }
    median(samples)
}

fn report(label: &str, elapsed: Duration) {
    println!("{label:<46} {:>10.1} µs", elapsed.as_secs_f64() * 1e6);
}

/// One session whose output is already in its log, and how much of it there is.
///
/// Awaited once, outside every measurement: the rows below replay what this produced, and a process in
/// the loop would measure scheduling instead.
async fn setup() -> (Arc<dyn SessionManager>, Box<dyn Session>, usize, usize) {
    let manager = Sandbox::new(Local::new())
        .open(&Confine::default())
        .await
        .expect("a boundary");
    let argv = if cfg!(unix) {
        vec![
            "/bin/sh".to_owned(),
            "-c".to_owned(),
            format!(
                "i=0; while [ $i -lt {LINES} ]; do echo xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx; i=$((i+1)); done"
            ),
        ]
    } else {
        vec![
            "cmd".to_owned(),
            "/C".to_owned(),
            format!("for /L %i in (1,1,{LINES}) do @echo xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"),
        ]
    };
    let session = manager
        .start(SessionSpec {
            id: "bench".to_owned(),
            argv,
            ..SessionSpec::default()
        })
        .await
        .expect("a session");
    session.wait().await.expect("an exit");

    let page = session.read(0, 1 << 20).await.expect("a page");
    let chunks = page.chunks.len();
    let bytes: usize = page.chunks.iter().map(|chunk| chunk.bytes.len()).sum();
    (manager, session, chunks, bytes)
}

fn main() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime");
    // Setup is awaited once; every row below is a plain loop on this thread, so `block_on` is legal
    // here and would not be inside an async block.
    let (manager, session, chunks, bytes) = runtime.block_on(setup());
    println!("{bytes} bytes in {chunks} chunks\n");

    report(
        "one chunk",
        time_rows(200, || {
            black_box(runtime.block_on(session.read(0, 8))).expect("a page");
        }),
    );
    report(
        "a page (64 KiB)",
        time_rows(200, || {
            black_box(runtime.block_on(session.read(0, 64 * 1024))).expect("a page");
        }),
    );

    // Replaying the whole log: pages until `eof`, which is what a caller draining it pays.
    report(
        "replay the log",
        time_rows(100, || {
            let mut cursor = 0;
            loop {
                let page = runtime
                    .block_on(session.read(cursor, 64 * 1024))
                    .expect("a page");
                cursor = page.next_seq;
                if page.eof {
                    break;
                }
            }
            black_box(cursor);
        }),
    );

    runtime.block_on(manager.close()).expect("a close");
}
