//! What the local host promises, asserted against a real process.

#![expect(
    clippy::unwrap_used,
    reason = "a test asserts, so a panic is how it reports the failure"
)]

use super::process::boundary;
use super::*;
use crate::error::ErrorKind;
use crate::sandbox::{ExecPolicy, Files, NetMode, NetPolicy, Resources, Sandbox, SessionSpec};

// Named only by the tests that run a program, so they are imported where such a program exists.
#[cfg(unix)]
use crate::sandbox::{ExecOptions, ExitReason, OutputChunk, Session, SessionExit, SessionStream};

/// The manager most tests start from: a confine that asks for no boundary at all.
async fn open() -> Arc<dyn SessionManager> {
    Sandbox::new(Local::new())
        .open(&Confine::default())
        .await
        .unwrap()
}

fn spec(id: &str, argv: &[&str]) -> SessionSpec {
    SessionSpec {
        id: id.to_owned(),
        argv: argv.iter().map(|arg| (*arg).to_owned()).collect(),
        stdin: true,
        ..SessionSpec::default()
    }
}

#[tokio::test]
async fn a_local_backend_cannot_enforce_a_file_boundary() {
    let sandbox = Sandbox::new(Local::new());
    let confine = Confine {
        files: Files::read_only(),
        ..Confine::default()
    };
    let Err(error) = sandbox.open(&confine).await else {
        panic!("a host with no OS file boundary must refuse one");
    };
    assert_eq!(error.kind, ErrorKind::Unsupported, "{error:?}");
    assert!(error.message.contains("file boundary"), "{error}");
}

#[tokio::test]
async fn a_local_backend_cannot_enforce_a_read_boundary() {
    // The failure this guards: a read list is a boundary too, so a host with no OS file boundary that
    // accepted it would report a confinement while drawing nothing.
    let sandbox = Sandbox::new(Local::new());
    let confine = Confine {
        files: Files {
            read: vec!["/data".to_owned()],
            ..Files::default()
        },
        ..Confine::default()
    };
    let Err(error) = sandbox.open(&confine).await else {
        panic!("a host with no OS file boundary must refuse a read list");
    };
    assert_eq!(error.kind, ErrorKind::Unsupported, "{error:?}");
    assert!(error.message.contains("file boundary"), "{error}");
}

#[tokio::test]
async fn a_local_backend_cannot_enforce_a_network_posture() {
    let sandbox = Sandbox::new(Local::new());
    let confine = Confine {
        net: NetPolicy {
            mode: NetMode::DenyAll,
            ..NetPolicy::default()
        },
        ..Confine::default()
    };
    let Err(error) = sandbox.open(&confine).await else {
        panic!("a host with no OS network boundary must refuse one");
    };
    assert_eq!(error.kind, ErrorKind::Unsupported, "{error:?}");
    assert!(error.message.contains("network mode"), "{error}");
}

#[tokio::test]
async fn a_local_backend_cannot_enforce_a_deadline() {
    // The failure this guards: a confine that declares a deadline and a host that keeps no clock is a
    // session that runs as long as it likes while its configuration says otherwise.
    let sandbox = Sandbox::new(Local::new());
    let confine = Confine {
        exec: ExecPolicy {
            timeout_millis: Some(1_000),
            ..ExecPolicy::default()
        },
        ..Confine::default()
    };
    let Err(error) = sandbox.open(&confine).await else {
        panic!("a host with no clock must refuse a deadline rather than run past it");
    };
    assert_eq!(error.kind, ErrorKind::Unsupported, "{error:?}");
    assert_eq!(error.field.as_deref(), Some("exec.timeout_millis"));
}

#[tokio::test]
async fn a_local_backend_cannot_enforce_an_output_cap() {
    let sandbox = Sandbox::new(Local::new());
    let confine = Confine {
        resources: Resources {
            max_output_bytes: Some(1 << 20),
            ..Resources::default()
        },
        ..Confine::default()
    };
    let Err(error) = sandbox.open(&confine).await else {
        panic!(
            "a host that keeps every byte must refuse a cap rather than report one it never applied"
        );
    };
    assert_eq!(error.kind, ErrorKind::Unsupported, "{error:?}");
    assert_eq!(error.field.as_deref(), Some("resources.max_output_bytes"));
}

#[tokio::test]
async fn a_local_session_asking_for_a_pty_is_refused() {
    // The failure this guards: a pty that was never allocated looks exactly like a pipe until a
    // caller tries to resize it or read one merged stream out of it.
    let manager = open().await;
    let tty = SessionSpec {
        tty: true,
        ..spec("tty", &["/bin/sh", "-c", "true"])
    };
    let Err(error) = manager.start(tty).await else {
        panic!("a host that cannot allocate a pty must refuse one");
    };
    assert_eq!(error.kind, ErrorKind::Unsupported, "{error:?}");
    assert_eq!(error.field.as_deref(), Some("tty"));
}

#[test]
fn a_chunk_boundary_never_splits_a_character() {
    assert_eq!(
        boundary("café".as_bytes()),
        5,
        "complete characters are all output"
    );
    assert_eq!(boundary(&[0xC3]), 0, "half a character waits for the rest");
    assert_eq!(boundary(&[b'c', 0xC3]), 1);
    assert_eq!(
        boundary(&[0xFF, b'a']),
        1,
        "bytes that are not UTF-8 are output too"
    );
}

/// The tests that need a program to run.
///
/// A Unix shell and `sleep` are programs every Unix has, and naming one is cheaper than a fixture
/// that compiles a helper binary; the host itself is not Unix-only, so what it does with a process
/// is asserted where such a process exists.
#[cfg(unix)]
mod processes {
    use std::collections::BTreeMap;
    use std::time::Duration;

    use super::*;
    use crate::sandbox::EnvPolicy;

    /// Read a session to its end, checking the cursor the whole way.
    ///
    /// The cursor is the contract every `read` has to keep, so the assertions live in the helper
    /// that several tests use rather than in one of them.
    async fn drain(session: &dyn Session) -> Vec<OutputChunk> {
        let mut chunks: Vec<OutputChunk> = Vec::new();
        let mut cursor = 0;
        loop {
            let page = session.read(cursor, 4096).await.unwrap();
            if page.chunks.is_empty() {
                assert!(page.eof, "a page with no chunks is the end of the output");
                assert!(
                    page.tail_lost.is_none(),
                    "a session that ended cleanly lost nothing"
                );
                break;
            }
            for (offset, chunk) in page.chunks.iter().enumerate() {
                assert_eq!(
                    chunk.seq,
                    cursor + offset as u64,
                    "a page continues at the cursor: {chunk:?}"
                );
            }
            cursor = page.next_seq;
            chunks.extend(page.chunks);
            if page.eof {
                break;
            }
        }
        chunks
    }

    /// The bytes one stream produced, in order.
    fn text(chunks: &[OutputChunk], stream: SessionStream) -> Vec<u8> {
        chunks
            .iter()
            .filter(|chunk| chunk.stream == stream)
            .flat_map(|chunk| chunk.bytes.clone())
            .collect()
    }

    #[tokio::test]
    async fn a_local_manager_refuses_a_session_it_cannot_start() {
        let manager = open().await;
        let Err(error) = manager.start(SessionSpec::default()).await else {
            panic!("a session with no command must be refused");
        };
        assert_eq!(error.kind, ErrorKind::Invalid, "{error:?}");
        assert_eq!(error.field.as_deref(), Some("argv"));

        let running = manager
            .start(spec("once", &["/bin/sleep", "30"]))
            .await
            .unwrap();
        let Err(error) = manager.start(spec("once", &["/bin/sleep", "30"])).await else {
            panic!("an id already in the table must be refused");
        };
        assert_eq!(error.kind, ErrorKind::Conflict, "{error:?}");
        assert_eq!(error.field.as_deref(), Some("id"));

        // A spec that asked for no input side has none, rather than a `write` that reports success
        // into nothing.
        let quiet = manager
            .start(SessionSpec {
                stdin: false,
                ..spec("quiet", &["/bin/sleep", "30"])
            })
            .await
            .unwrap();
        let Err(error) = quiet.write(b"x").await else {
            panic!("a session with no input side must refuse a write");
        };
        assert_eq!(error.kind, ErrorKind::Unsupported, "{error:?}");

        quiet.close().await.unwrap();
        running.close().await.unwrap();
    }

    #[tokio::test]
    async fn a_local_session_that_asks_for_a_bound_is_refused() {
        // The failure this guards: an option nothing reads is a bound the caller believes it set, and
        // a session that runs past it looks exactly like one that kept it.
        let manager = open().await;
        let asked = |resources: Resources| ExecOptions {
            resources,
            ..ExecOptions::default()
        };
        let cases = [
            (
                "options.timeout_millis",
                ExecOptions {
                    timeout_millis: Some(1_000),
                    ..ExecOptions::default()
                },
            ),
            (
                "options.stdin",
                ExecOptions {
                    stdin: Some(b"early".to_vec()),
                    ..ExecOptions::default()
                },
            ),
            (
                "options.resources.cpu_millicores",
                asked(Resources {
                    cpu_millicores: 500,
                    ..Resources::default()
                }),
            ),
            (
                "options.resources.memory_bytes",
                asked(Resources {
                    memory_bytes: Some(1 << 30),
                    ..Resources::default()
                }),
            ),
            (
                "options.resources.disk_bytes",
                asked(Resources {
                    disk_bytes: Some(1 << 30),
                    ..Resources::default()
                }),
            ),
            (
                "options.resources.max_output_bytes",
                asked(Resources {
                    max_output_bytes: Some(1 << 20),
                    ..Resources::default()
                }),
            ),
        ];

        for (field, options) in cases {
            let refused = manager
                .start(SessionSpec {
                    options,
                    ..spec("bound", &["/bin/sleep", "30"])
                })
                .await;
            let Err(error) = refused else {
                panic!("this host cannot keep {field}, so it must refuse the session");
            };
            assert_eq!(error.kind, ErrorKind::Unsupported, "{field}: {error:?}");
            assert_eq!(error.field.as_deref(), Some(field), "{field}: {error:?}");
        }
        assert!(
            manager.list().await.unwrap().is_empty(),
            "a refused session must leave no process behind"
        );
    }

    #[tokio::test]
    async fn a_local_backend_can_enforce_an_environment_allow_list() {
        let mut inject = BTreeMap::new();
        inject.insert("PURR_KIT_INJECTED".to_owned(), "yes".to_owned());
        let confine = Confine {
            env: EnvPolicy {
                allow: vec!["HOME".to_owned()],
                inject,
            },
            ..Confine::default()
        };
        let manager = Sandbox::new(Local::new()).open(&confine).await.unwrap();
        let session = manager.start(spec("env", &["/usr/bin/env"])).await.unwrap();
        let (_, output) = session.collect().await.unwrap();

        let printed = String::from_utf8(text(&output.chunks, SessionStream::Stdout)).unwrap();
        let names: Vec<&str> = printed
            .lines()
            .filter_map(|line| line.split_once('=').map(|(name, _)| name))
            .collect();
        // A test that read no environment at all would pass the loop below for the wrong reason.
        assert!(names.contains(&"PURR_KIT_INJECTED"), "{printed}");
        assert!(names.contains(&"HOME"), "{printed}");
        let home = std::env::var("HOME").unwrap();
        assert!(
            printed.contains(&format!("HOME={home}")),
            "a listed variable is passed through: {printed}"
        );
        for name in &names {
            assert!(
                *name == "HOME" || *name == "PURR_KIT_INJECTED",
                "{name} is not on the allow-list, so the child must not see it:\n{printed}"
            );
        }
    }

    /// Whether one `PATH` value names an executable with this program name.
    ///
    /// The lookup `execvp` does, written out because the test's claim is about which `PATH` decides and
    /// this is the only way to say it without naming a platform.
    fn path_names(path: &std::ffi::OsStr, program: &str) -> bool {
        use std::os::unix::fs::PermissionsExt;

        std::env::split_paths(path).any(|dir| {
            std::fs::metadata(dir.join(program))
                .is_ok_and(|entry| entry.is_file() && entry.permissions().mode() & 0o111 != 0)
        })
    }

    #[tokio::test]
    async fn a_bare_program_name_resolves_against_the_callers_path() {
        // The failure this guards: the doc said a child with no `PATH` resolved a bare `argv[0]` through a
        // platform default, so an allow-list that left `PATH` out looked independent of the host's own
        // environment. Every other test here names an absolute path, so nothing had checked it.
        let manager = open().await;
        let caller_path = std::env::var_os("PATH");
        let named = caller_path
            .as_deref()
            .is_some_and(|path| path_names(path, "sh"));

        let started = manager
            .start(spec("bare", &["sh", "-c", "printf ran"]))
            .await;

        match started {
            Ok(session) => {
                // A caller with no `PATH` of its own leaves the platform default to decide, which this
                // test cannot compute, so it judges only the run where the caller's `PATH` decides.
                assert!(
                    caller_path.is_none() || named,
                    "a bare argv started although the caller's PATH does not name it: {caller_path:?}"
                );
                let (exit, output) = session.collect().await.unwrap();
                assert_eq!(
                    text(&output.chunks, SessionStream::Stdout),
                    b"ran".to_vec(),
                    "the program the caller's PATH names is the one that ran"
                );
                assert_eq!(exit.code, Some(0), "{exit:?}");
            }
            Err(error) => {
                assert!(
                    !named,
                    "the caller's PATH names the program, so a bare argv must resolve: {error:?}"
                );
                assert_eq!(error.kind, ErrorKind::NotFound, "{error:?}");
                assert_eq!(error.field.as_deref(), Some("argv"));
            }
        }
    }

    #[tokio::test]
    async fn a_local_session_reads_output_in_order() {
        let manager = open().await;
        let session = manager
            .start(spec(
                "order",
                &[
                    "/bin/sh",
                    "-c",
                    "printf first; printf second; printf third >&2",
                ],
            ))
            .await
            .unwrap();
        let chunks = drain(session.as_ref()).await;

        assert!(chunks.len() >= 2, "both streams are reported: {chunks:?}");
        assert_eq!(
            chunks[0].seq, 0,
            "output starts at the beginning: {chunks:?}"
        );
        assert_eq!(
            text(&chunks, SessionStream::Stdout),
            b"firstsecond".to_vec(),
            "one stream arrives in the order it was written"
        );
        assert_eq!(
            text(&chunks, SessionStream::Stderr),
            b"third".to_vec(),
            "a chunk says which stream it came from"
        );
    }

    #[tokio::test]
    async fn a_local_session_can_be_terminated() {
        let manager = open().await;
        let session = manager
            .start(spec("sleep", &["/bin/sleep", "30"]))
            .await
            .unwrap();
        session.terminate().await.unwrap();
        let exit = session.wait().await.unwrap();
        assert_eq!(exit.reason, ExitReason::Terminated, "{exit:?}");
        assert_eq!(exit.code, None);
        assert_eq!(exit.signal, Some(9), "SIGKILL is what this host sends");
    }

    /// Drive one blocking call to completion on a thread of its own.
    ///
    /// This host's methods block, so a current-thread runtime is enough: such a test needs a thread
    /// parked inside the call, not an executor another task can be awaited on.
    fn run_blocking<F: std::future::Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(future)
    }

    /// A session's exit, awaited on a thread of its own, so a `wait` that never returns fails the test
    /// instead of hanging the suite.
    fn wait_within(session: &Arc<dyn Session>, within: Duration) -> SessionExit {
        let session = Arc::clone(session);
        let (sent, received) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = sent.send(run_blocking(session.wait()));
        });
        received
            .recv_timeout(within)
            .unwrap_or_else(|_| {
                panic!("a terminated session must be reaped, so its exit is already there")
            })
            .unwrap()
    }

    /// What `ps` says about one process: `Z` while it is a zombie, empty once it is gone.
    ///
    /// A zombie is the one thing a reap leaves behind or not, and this is where a test can see it: the
    /// child the host reaped is not reachable from here.
    fn process_state(pid: u32) -> String {
        let listing = std::process::Command::new("ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .output()
            .unwrap();
        String::from_utf8_lossy(&listing.stdout).trim().to_owned()
    }

    #[test]
    fn a_terminated_session_is_reaped_and_its_exit_answers_twice() {
        // The failure this guards: `terminate` only killed, and `std::process::Child` neither kills nor
        // waits when it is dropped, so every session this host ended left a zombie behind for the life
        // of the application and a `wait` after it polled a child nobody had reaped.
        let manager = run_blocking(open());
        let session: Arc<dyn Session> =
            Arc::from(run_blocking(manager.start(spec("reaped", &["/bin/sleep", "30"]))).unwrap());
        let pid = session.pid().unwrap();
        run_blocking(session.terminate()).unwrap();

        // Read before any `wait`, which would reap the process itself and hide the answer.
        let state = process_state(pid);
        assert!(
            !state.starts_with('Z'),
            "the process was killed but not reaped, so it stays a zombie: {state:?}"
        );

        let exit = wait_within(&session, Duration::from_secs(5));
        assert_eq!(exit.reason, ExitReason::Terminated, "{exit:?}");
        assert_eq!(exit.signal, Some(9), "SIGKILL is what this host sends");
        assert_eq!(exit.code, None);

        let again = wait_within(&session, Duration::from_secs(5));
        assert_eq!(
            again, exit,
            "a second wait reads the exit the reap stored rather than polling for another"
        );
    }

    #[tokio::test]
    async fn a_local_session_can_be_written_to() {
        let manager = open().await;
        let session = manager.start(spec("cat", &["/bin/cat"])).await.unwrap();
        session.write(b"hello\n").await.unwrap();
        session.close_input().await.unwrap();
        let (exit, output) = session.collect().await.unwrap();
        assert_eq!(
            text(&output.chunks, SessionStream::Stdout),
            b"hello\n".to_vec(),
            "stdin reached the process"
        );
        assert_eq!(exit.reason, ExitReason::Exited, "{exit:?}");
        assert_eq!(exit.code, Some(0));
    }

    #[tokio::test]
    async fn a_write_after_the_input_is_closed_is_a_conflict() {
        // The failure this guards: a session that did have an input side reporting "no input side"
        // reads as a feature the spec never asked for, so a caller cannot tell it closed the pipe
        // itself.
        let manager = open().await;
        let session = manager.start(spec("closed", &["/bin/cat"])).await.unwrap();
        session.close_input().await.unwrap();
        let Err(error) = session.write(b"late").await else {
            panic!("a write into a closed input must be refused");
        };
        assert_eq!(error.kind, ErrorKind::Conflict, "{error:?}");
        assert_eq!(error.field.as_deref(), Some("stdin"));
        session.close().await.unwrap();
    }

    #[tokio::test]
    async fn a_local_manager_can_list_sessions() {
        let manager = open().await;
        let _first = manager
            .start(spec("first", &["/bin/sleep", "30"]))
            .await
            .unwrap();
        let _second = manager
            .start(spec("second", &["/bin/sleep", "30"]))
            .await
            .unwrap();

        let listed = manager.list().await.unwrap();
        assert_eq!(listed.len(), 2, "{listed:?}");
        let ids: Vec<&str> = listed.iter().map(|info| info.id.as_str()).collect();
        assert_eq!(ids, vec!["first", "second"]);
        assert_eq!(
            listed[0].argv,
            vec!["/bin/sleep".to_owned(), "30".to_owned()]
        );
        for info in &listed {
            assert!(info.running, "{info:?}");
            assert!(info.pid.is_some(), "{info:?}");
            assert!(info.exit.is_none(), "{info:?}");
        }
        manager.close().await.unwrap();
    }

    #[tokio::test]
    async fn an_ended_session_leaves_the_table_at_the_next_start() {
        // The failure this guards: `close` was the only prune, so a manager that ran a thousand short
        // sessions kept a child and every byte of output for every one of them, however long ago it
        // ended.
        let manager = open().await;
        let first = manager
            .start(spec("short", &["/bin/sh", "-c", "exit 0"]))
            .await
            .unwrap();
        let exit = first.wait().await.unwrap();
        assert_eq!(exit.reason, ExitReason::Exited, "{exit:?}");
        assert_eq!(
            manager.list().await.unwrap().len(),
            1,
            "an ended session stays listed until something forgets it"
        );

        let _next = manager
            .start(spec("next", &["/bin/sleep", "30"]))
            .await
            .unwrap();
        let listed = manager.list().await.unwrap();
        let ids: Vec<&str> = listed.iter().map(|info| info.id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["next"],
            "a session that has ended is not what the boundary still holds: {listed:?}"
        );

        // The handle outlives the entry it came from, which is why the manager holds an `Arc<Run>`
        // rather than the caller's only way to the process.
        assert_eq!(
            first.wait().await.unwrap(),
            exit,
            "a pruned session's handle still answers its exit"
        );
        manager.close().await.unwrap();
    }

    #[tokio::test]
    async fn a_local_manager_can_close_all_sessions() {
        let manager = open().await;
        let session = manager
            .start(spec("sleep", &["/bin/sleep", "30"]))
            .await
            .unwrap();

        manager.close().await.unwrap();
        manager.close().await.unwrap();

        assert!(
            manager.list().await.unwrap().is_empty(),
            "a closed manager sees inside no boundary"
        );
        let exit = session.wait().await.unwrap();
        assert_eq!(
            exit.reason,
            ExitReason::Terminated,
            "close ended the process the session still described: {exit:?}"
        );
        let Err(error) = manager.start(spec("late", &["/bin/sleep", "30"])).await else {
            panic!("a closed manager must refuse a session");
        };
        assert_eq!(error.kind, ErrorKind::Conflict, "{error:?}");
    }

    #[tokio::test]
    async fn a_start_after_close_is_refused_under_the_table_lock() {
        // The failure this guards: a `start` that reads the flag before the table's lock inserts into
        // a table `close` has cleared, and the process it leaves runs inside no boundary at all.
        let manager = open().await;
        let session = manager
            .start(spec("first", &["/bin/sleep", "30"]))
            .await
            .unwrap();
        manager.close().await.unwrap();
        session.wait().await.unwrap();

        let Err(error) = manager.start(spec("late", &["/bin/sleep", "30"])).await else {
            panic!("a boundary that has been released must refuse a session");
        };
        assert_eq!(error.kind, ErrorKind::Conflict, "{error:?}");
        assert_eq!(
            error.field, None,
            "nothing about the request is wrong: the boundary is gone"
        );
    }

    #[test]
    fn a_close_ends_a_session_whose_input_is_blocked() {
        // The failure this guards: `write` holds the input lock until the pipe drains, so a `close`
        // that closed the input before ending the process waits for a child that never reads.
        let manager = run_blocking(open());
        let session: Arc<dyn Session> = Arc::from(
            run_blocking(manager.start(spec("blocked", &["/bin/sleep", "1000"]))).unwrap(),
        );

        let writer = {
            let session = Arc::clone(&session);
            std::thread::spawn(move || {
                // More than a pipe buffer, so the write parks inside `write_all` instead of returning.
                run_blocking(session.write(&vec![b'x'; 1 << 20]))
            })
        };
        // Let the write reach the pipe, so `close` meets a writer that is already parked.
        std::thread::sleep(Duration::from_millis(200));

        let (sent, received) = std::sync::mpsc::channel();
        {
            let session = Arc::clone(&session);
            std::thread::spawn(move || {
                let _ = sent.send(run_blocking(session.close()));
            });
        }
        let closed = received.recv_timeout(Duration::from_secs(5));
        assert!(
            closed.is_ok(),
            "close must end the process rather than wait behind a blocked writer"
        );
        closed.unwrap().unwrap();

        let Err(error) = writer.join().unwrap() else {
            panic!("a write into an ended process has nowhere to go");
        };
        assert_eq!(error.kind, ErrorKind::Conflict, "{error:?}");
        assert_eq!(error.field.as_deref(), Some("stdin"));
        assert!(
            error.message.contains("process has ended"),
            "the writer was parked in the pipe, not turned away before it: {error}"
        );
    }

    #[tokio::test]
    async fn a_process_that_ends_still_hands_over_what_it_wrote() {
        // The tail rule must not become a truncation rule: a child exits before its pumps have
        // drained the pipe, so the bytes written last are read after the exit is known.
        let manager = open().await;
        let session = manager
            .start(spec("talker", &["/bin/sh", "-c", "echo out; echo err >&2"]))
            .await
            .unwrap();
        let (exit, output) = session.collect().await.unwrap();
        assert_eq!(exit.reason, ExitReason::Exited, "{exit:?}");
        assert_eq!(output.tail_lost, None, "a closed pipe is not a lost tail");
        let printed = String::from_utf8(text(&output.chunks, SessionStream::Stdout)).unwrap();
        assert!(printed.contains("out"), "{printed:?}");
        let complained = String::from_utf8(text(&output.chunks, SessionStream::Stderr)).unwrap();
        assert!(complained.contains("err"), "{complained:?}");
        manager.close().await.unwrap();
    }

    #[tokio::test]
    async fn a_process_that_ends_while_a_grandchild_holds_its_pipes_ends_the_read() {
        // `sh` forks `sleep` and exits; the grandchild inherits both write ends, so the pipes never
        // close. Waiting for them would park the reader on a process that is already gone, which is
        // what `collect` did: it never returned. The tail is what stopping costs, and it is named.
        let manager = open().await;
        let session = manager
            .start(spec("orphan", &["/bin/sh", "-c", "sleep 2 & exit 0"]))
            .await
            .unwrap();

        let (exit, output) = session.collect().await.unwrap();
        assert_eq!(exit.reason, ExitReason::Exited, "{exit:?}");
        assert!(output.eof, "the read ends even though the pipes stay open");
        assert_eq!(
            output.tail_lost,
            Some(0),
            "the position the caller asked from is where the unreadable output starts: {output:?}"
        );
        assert_eq!(
            output.next_seq, 0,
            "a lost tail adds no output, so the cursor stays where it started: {output:?}"
        );
        // `dropped_before` names a prefix a backend discarded and this names a tail it abandoned; the
        // two are different ends of the same log and must not be confused for one another.
        assert_eq!(output.dropped_before, None, "{output:?}");

        // The grandchild is still running; ending the boundary must take the session with it rather
        // than leave it to the process table.
        manager.close().await.unwrap();
    }

    #[tokio::test]
    async fn a_tail_is_named_at_the_cursor_the_reader_had_reached() {
        // The failure this guards: the coordinate is the cursor the caller asked from, so a test
        // that only ever reads from zero cannot tell it apart from a constant zero.
        let manager = open().await;
        let session = manager
            .start(spec(
                "cursor",
                &["/bin/sh", "-c", "read x; sleep 2 & echo early"],
            ))
            .await
            .unwrap();

        // One byte and then the close: `read` returns what it got at end of input, which is what lets
        // the child reach its `echo`.
        session.write(b"x").await.unwrap();
        session.close_input().await.unwrap();

        let first = session.read(0, 4096).await.unwrap();
        assert_eq!(
            text(&first.chunks, SessionStream::Stdout),
            b"early\n".to_vec(),
            "the child writes this before it exits: {first:?}"
        );
        assert!(
            !first.eof,
            "the grandchild still holds the pipes: {first:?}"
        );
        let cursor = first.next_seq;
        assert!(cursor > 0, "the first page moved the cursor: {first:?}");

        let tail = session.read(cursor, 4096).await.unwrap();
        assert!(tail.chunks.is_empty(), "{tail:?}");
        assert!(tail.eof, "{tail:?}");
        assert_eq!(
            tail.tail_lost,
            Some(cursor),
            "the coordinate is where the reader stopped, not the start of the log: {tail:?}"
        );
        assert_ne!(
            tail.tail_lost,
            Some(0),
            "a tail at zero would be the coincidence this test exists to rule out"
        );
        manager.close().await.unwrap();
    }

    #[tokio::test]
    async fn a_tail_that_was_called_lost_never_arrives_later() {
        // The claim the field makes, tested the way a review broke it: a grandchild writes *after* the
        // page said the coordinate was unreadable. If the pumps kept it, a later read at that cursor
        // would hand back the very bytes the page called lost, and `eof` would go from true to false.
        let manager = open().await;
        let session = manager
            .start(spec(
                "late",
                &["/bin/sh", "-c", "(sleep 1; echo late) & echo early"],
            ))
            .await
            .unwrap();

        let mut cursor = 0;
        let mut printed: Vec<u8> = Vec::new();
        let tail = loop {
            let page = session.read(cursor, 4096).await.unwrap();
            cursor = page.next_seq;
            printed.extend(page.chunks.iter().flat_map(|chunk| chunk.bytes.clone()));
            if page.eof {
                break page;
            }
        };
        assert_eq!(
            printed, b"early\n",
            "what the process wrote before it ended"
        );
        assert_eq!(tail.tail_lost, Some(1), "{tail:?}");

        // The grandchild writes a second later. The answer must stay what the page said.
        std::thread::sleep(std::time::Duration::from_millis(1500));
        let after = session.read(cursor, 4096).await.unwrap();
        assert!(
            after.chunks.is_empty(),
            "the lost tail arrived anyway: {after:?}"
        );
        assert!(after.eof, "{after:?}");
        assert_eq!(after.tail_lost, Some(cursor), "{after:?}");
        manager.close().await.unwrap();
    }

    #[tokio::test]
    async fn a_local_session_can_be_closed() {
        let manager = open().await;
        let session = manager
            .start(spec("sleep", &["/bin/sleep", "30"]))
            .await
            .unwrap();
        session.close().await.unwrap();
        session.close().await.unwrap();
        let exit = session.wait().await.unwrap();
        assert_eq!(
            exit.reason,
            ExitReason::Terminated,
            "a handle that outlived its process would leak one: {exit:?}"
        );
        assert!(
            manager.list().await.unwrap()[0].exit.is_some(),
            "the manager sees the exit the handle produced"
        );
    }
}
