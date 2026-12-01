//! The host every build has: it starts a real process and confines nothing.
//!
//! Two limits follow from that, and both are declared rather than worked around. A pty is a kernel
//! allocation on a master device, not a flag on a pipe, so [`Local`] reports `tty: false` and refuses
//! a session that asks for one instead of handing back a pipe and calling it a terminal. A file, a
//! network, or a resource boundary is the operating system's to draw, and this host draws none:
//! `Sandbox::open` reads that from `capabilities` and refuses the confinement at construction.
//!
//! Every method here blocks the calling thread. `Session` is async for the backends that can be, and
//! this one has no runtime to be async on: `std::process` and `std::io` are blocking, and the crate's
//! only asynchronous dependency arrives with a driver feature. A caller that awaits these methods on
//! an executor's own thread stalls it, so a session is driven from a blocking task.

use std::collections::BTreeMap;
use std::io::{self, Write};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

use async_trait::async_trait;

use crate::error::{Error, ErrorKind, Result};
use crate::sandbox::{
    Backend, BackendCapabilities, Confine, Enforcement, ExitReason, OutputChunk, Session,
    SessionExit, SessionFeatures, SessionInfo, SessionManager, SessionOutput, SessionSpec,
    SessionStream,
};

/// How much one read takes off a pipe, and so the largest chunk a page can carry.
const CHUNK_BYTES: usize = 8 * 1024;

/// How long a `wait` sleeps between looks at the child.
///
/// Polling rather than blocking inside `Child::wait`, because that call needs the lock `terminate`
/// needs, and a `wait` holding it would keep a caller from ending the process it is waiting for.
const EXIT_POLL: Duration = Duration::from_millis(5);

/// The host that starts a process, with no boundary around it.
#[derive(Debug, Clone, Copy, Default)]
pub struct Local;

impl Local {
    /// The host, as a value.
    #[must_use]
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl Backend for Local {
    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            // The one `true` is the environment, which this host sets on the child itself. Everything
            // else stays `false`, which is what makes `Sandbox::open` refuse a boundary rather than
            // run without it.
            enforcement: Enforcement {
                env_allow_list: true,
                ..Enforcement::default()
            },
            features: SessionFeatures {
                signal: true,
                ..SessionFeatures::default()
            },
        }
    }

    async fn open(&self, confine: &Confine) -> Result<Arc<dyn SessionManager>> {
        let manager: Arc<dyn SessionManager> = Arc::new(LocalManager::new(confine.clone()));
        Ok(manager)
    }
}

/// One boundary's worth of local processes.
///
/// Held behind an `Arc` because a handle is shared: `close` takes `&self` rather than consuming the
/// manager, so two holders may both ask for it.
pub struct LocalManager {
    confine: Confine,
    sessions: Mutex<BTreeMap<String, LocalSession>>,
    closed: AtomicBool,
}

impl LocalManager {
    /// Built by [`Backend::open`] and nowhere else, so a boundary exists only after the check in
    /// `Sandbox::open` has read what this host can enforce.
    fn new(confine: Confine) -> Self {
        Self {
            confine,
            sessions: Mutex::new(BTreeMap::new()),
            closed: AtomicBool::new(false),
        }
    }

    fn lock_sessions(&self) -> Result<MutexGuard<'_, BTreeMap<String, LocalSession>>> {
        self.sessions
            .lock()
            .map_err(|_| Error::internal("the session table's lock was poisoned"))
    }
}

#[async_trait]
impl SessionManager for LocalManager {
    /// Start one session, in this boundary's environment.
    ///
    /// The child inherits nothing: `EnvPolicy.allow` is the whole of what it sees, an empty list is an
    /// empty environment (which is what `EnvPolicy` says), and `inject` is set on top. One
    /// consequence is worth naming: with no `PATH` a bare `argv[0]` is resolved through the
    /// operating system's default search path — `/bin:/usr/bin` on Unix — not the caller's, so an
    /// allow-list that runs a command by name lists `PATH`, or the argv names an absolute path. An
    /// allow-list entry this host does not have is absent rather than an error, because a variable
    /// that is not passed through is exactly what "not passed through" means.
    ///
    /// A per-call `timeout_millis` and the `Resources` ceilings are not applied: this host has no
    /// clock of its own and no OS limit, so a deadline is the caller's `terminate` and a ceiling is
    /// refused where a boundary is declared.
    async fn start(&self, spec: SessionSpec) -> Result<Box<dyn Session>> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(Error::new(ErrorKind::Conflict, "this manager is closed").at("id"));
        }
        if spec.tty {
            return Err(Error::unsupported(
                "this host cannot allocate a pty: a pty is a kernel master device, not a flag on a pipe",
            )
            .at("tty"));
        }
        let Some((program, arguments)) = spec.argv.split_first() else {
            return Err(Error::invalid("a session needs a command").at("argv"));
        };

        // Held across the spawn so an id is claimed once: two sessions under one id would leave the
        // first running in a table that can no longer reach it.
        let mut sessions = self.lock_sessions()?;
        if sessions.contains_key(&spec.id) {
            return Err(Error::new(
                ErrorKind::Conflict,
                format!("a session named {:?} is already running", spec.id),
            )
            .at("id"));
        }

        let mut command = Command::new(program);
        command
            .args(arguments)
            .env_clear()
            .stdin(if spec.stdin {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for name in &self.confine.env.allow {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        for (name, value) in &self.confine.env.inject {
            command.env(name, value);
        }
        if let Some(work_dir) = &spec.options.work_dir {
            command.current_dir(work_dir);
        }

        let mut child = command
            .spawn()
            .map_err(|error| spawn_error(program, &error))?;
        let pid = child.id();
        let stdin = child.stdin.take();
        let Some(stdout) = child.stdout.take() else {
            return Err(
                Error::internal("a spawned process has no standard output pipe").at("argv"),
            );
        };
        let Some(stderr) = child.stderr.take() else {
            return Err(Error::internal("a spawned process has no standard error pipe").at("argv"));
        };

        let run = Arc::new(Run {
            child: Mutex::new(child),
            exit: Mutex::new(None),
            stdin: Mutex::new(stdin),
            log: Mutex::new(Log {
                chunks: Vec::new(),
                open: 2,
            }),
            wake: Condvar::new(),
            terminated: AtomicBool::new(false),
        });
        // Detached rather than joined: a grandchild that inherited a pipe keeps it open after this
        // process ends, and a `close` that waited for the pump would wait for the grandchild.
        let out = Arc::clone(&run);
        let err = Arc::clone(&run);
        thread::spawn(move || pump(stdout, SessionStream::Stdout, out));
        thread::spawn(move || pump(stderr, SessionStream::Stderr, err));

        let session = LocalSession {
            id: spec.id,
            argv: spec.argv,
            pid,
            run,
        };
        sessions.insert(session.id.clone(), session.clone());
        Ok(Box::new(session))
    }

    async fn list(&self) -> Result<Vec<SessionInfo>> {
        let sessions = self.lock_sessions()?;
        let mut listed = Vec::with_capacity(sessions.len());
        for session in sessions.values() {
            let exit = session.run.poll_exit()?;
            listed.push(SessionInfo {
                id: session.id.clone(),
                argv: session.argv.clone(),
                pid: Some(session.pid),
                running: exit.is_none(),
                exit,
            });
        }
        Ok(listed)
    }

    async fn terminate(&self, id: &str) -> Result<()> {
        let sessions = self.lock_sessions()?;
        let Some(session) = sessions.get(id) else {
            return Err(
                Error::not_found(format!("no session named {id:?} in this boundary")).at("id"),
            );
        };
        session.run.terminate()
    }

    async fn close(&self) -> Result<()> {
        // Set before anything is ended, so a `start` that races this one is refused rather than
        // beginning a session in a boundary that is being released.
        self.closed.store(true, Ordering::SeqCst);
        let mut sessions = self.lock_sessions()?;
        // Every session is ended even when one refuses, and the first failure is what `close`
        // reports: one stuck process is not a reason to leave the rest running.
        let mut failure: Option<Error> = None;
        for session in sessions.values() {
            if let Err(error) = session.run.terminate()
                && failure.is_none()
            {
                failure = Some(error);
            }
        }
        sessions.clear();
        match failure {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
}

/// One process, and every handle that ends it.
///
/// A clone is a second handle on the same process rather than a second process: the manager holds one
/// so `list`, `terminate` and `close` act on the sessions a caller started.
#[derive(Clone)]
pub struct LocalSession {
    id: String,
    argv: Vec<String>,
    pid: u32,
    run: Arc<Run>,
}

#[async_trait]
impl Session for LocalSession {
    fn id(&self) -> &str {
        &self.id
    }

    fn pid(&self) -> Option<u32> {
        Some(self.pid)
    }

    /// Wait for output after the cursor, or for the output to end.
    ///
    /// This is what a blocking pipe read does, so it is also why the host is driven from a blocking
    /// task: a quiet process is a call that has not returned yet.
    async fn read(&self, after_seq: u64, max_bytes: usize) -> Result<SessionOutput> {
        let mut log = self.run.lock_log()?;
        loop {
            let page = log.page(after_seq, max_bytes);
            if !page.chunks.is_empty() || page.eof {
                return Ok(page);
            }
            log =
                self.run.wake.wait(log).map_err(|_| {
                    Error::internal("a session's output lock was poisoned").at("read")
                })?;
        }
    }

    async fn write(&self, bytes: &[u8]) -> Result<()> {
        let mut input = self.run.lock_stdin()?;
        let Some(stdin) = input.as_mut() else {
            return Err(Error::unsupported("this session has no input side").at("stdin"));
        };
        stdin.write_all(bytes).map_err(input_error)?;
        stdin.flush().map_err(input_error)
    }

    async fn close_input(&self) -> Result<()> {
        // Dropping the handle is the close: the write end of the pipe going away is what a child reads
        // as the end of its input.
        *self.run.lock_stdin()? = None;
        Ok(())
    }

    async fn terminate(&self) -> Result<()> {
        self.run.terminate()
    }

    async fn wait(&self) -> Result<SessionExit> {
        loop {
            if let Some(exit) = self.run.poll_exit()? {
                return Ok(exit);
            }
            thread::sleep(EXIT_POLL);
        }
    }

    async fn close(&self) -> Result<()> {
        self.close_input().await?;
        self.run.terminate()
    }
}

/// What every handle on one process shares.
struct Run {
    /// The child, behind a lock held only for the calls that need it: `kill`, `try_wait`, and nothing
    /// blocking.
    child: Mutex<Child>,
    /// The exit, once it has been reaped. `try_wait` on a reaped process answers from the child's own
    /// cache, but the reason a signal ended it is only readable here.
    exit: Mutex<Option<SessionExit>>,
    /// The input side, `None` once it has been closed or when the spec asked for none.
    stdin: Mutex<Option<ChildStdin>>,
    /// The output read so far.
    log: Mutex<Log>,
    /// Wakes a `read` when output arrives or a stream ends.
    wake: Condvar,
    /// Whether this host ended the process, which is what tells `Terminated` from `Signaled`.
    terminated: AtomicBool,
}

impl Run {
    fn lock_log(&self) -> Result<MutexGuard<'_, Log>> {
        self.log
            .lock()
            .map_err(|_| Error::internal("a session's output lock was poisoned"))
    }

    fn lock_stdin(&self) -> Result<MutexGuard<'_, Option<ChildStdin>>> {
        self.stdin
            .lock()
            .map_err(|_| Error::internal("a session's input lock was poisoned"))
    }

    /// Add one chunk of output, at the next sequence number.
    fn push(&self, stream: SessionStream, bytes: Vec<u8>) {
        if let Ok(mut log) = self.log.lock() {
            let seq = log.chunks.len() as u64;
            log.chunks.push(OutputChunk { seq, stream, bytes });
        }
        self.wake.notify_all();
    }

    /// Say that one stream has ended.
    fn end_stream(&self) {
        if let Ok(mut log) = self.log.lock() {
            log.open = log.open.saturating_sub(1);
        }
        self.wake.notify_all();
    }

    /// The exit, when the process has been reaped; `None` while it runs.
    fn poll_exit(&self) -> Result<Option<SessionExit>> {
        let mut exit = self
            .exit
            .lock()
            .map_err(|_| Error::internal("a session's exit lock was poisoned"))?;
        if let Some(exit) = *exit {
            return Ok(Some(exit));
        }
        let reaped = self
            .lock_child()?
            .try_wait()
            .map_err(|error| Error::internal(format!("waiting for a session failed: {error}")))?;
        let Some(status) = reaped else {
            return Ok(None);
        };
        let collected = exit_of(status, self.terminated.load(Ordering::SeqCst));
        *exit = Some(collected);
        Ok(Some(collected))
    }

    /// End the process, if it is still running.
    fn terminate(&self) -> Result<()> {
        let mut child = self.lock_child()?;
        let running = child
            .try_wait()
            .map_err(|error| Error::internal(format!("waiting for a session failed: {error}")))?
            .is_none();
        if !running {
            // Already gone: there is nothing to signal, and `poll_exit` records what it was.
            return Ok(());
        }
        self.terminated.store(true, Ordering::SeqCst);
        child
            .kill()
            .map_err(|error| Error::internal(format!("ending a session failed: {error}")))
    }

    fn lock_child(&self) -> Result<MutexGuard<'_, Child>> {
        self.child
            .lock()
            .map_err(|_| Error::internal("a session's process lock was poisoned"))
    }
}

/// What the two pumps have taken off the pipes so far.
struct Log {
    /// Every chunk, in the order it was read.
    ///
    /// Nothing is dropped, so a chunk's sequence number is its index and a page is a slice rather than
    /// a search. A local backend never reports a gap, because it never discards output.
    chunks: Vec<OutputChunk>,
    /// Streams still writing; zero means the output has finished.
    open: usize,
}

impl Log {
    fn page(&self, after_seq: u64, max_bytes: usize) -> SessionOutput {
        let start = usize::try_from(after_seq).unwrap_or(usize::MAX);
        let mut chunks: Vec<OutputChunk> = Vec::new();
        let mut taken = 0;
        for chunk in self.chunks.get(start..).unwrap_or_default() {
            // One chunk always fits, however large it is: a page that carried nothing would read as a
            // session with nothing to say while it is saying something.
            if !chunks.is_empty() && taken + chunk.bytes.len() > max_bytes {
                break;
            }
            taken += chunk.bytes.len();
            chunks.push(chunk.clone());
        }
        let next_seq = chunks.last().map_or(after_seq, |chunk| chunk.seq + 1);
        SessionOutput {
            next_seq,
            eof: self.open == 0 && start.saturating_add(chunks.len()) >= self.chunks.len(),
            chunks,
            dropped_before: None,
        }
    }
}

/// Read one pipe to its end, cutting what arrives into chunks.
fn pump(mut pipe: impl io::Read, stream: SessionStream, run: Arc<Run>) {
    let mut buffer = vec![0u8; CHUNK_BYTES];
    let mut carry: Vec<u8> = Vec::new();
    loop {
        match pipe.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => {
                carry.extend_from_slice(&buffer[..read]);
                let cut = boundary(&carry);
                if cut > 0 {
                    run.push(stream, carry.drain(..cut).collect());
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
    // Whatever a stream ended in the middle of is emitted rather than kept: there is no next read to
    // finish it.
    if !carry.is_empty() {
        run.push(stream, carry);
    }
    run.end_stream();
}

/// Where these bytes can be cut without splitting a character.
///
/// A chunk's bytes end on a UTF-8 boundary, so a caller decoding one chunk never has to wait for the
/// next. A sequence a pipe read cut in half waits for the rest of itself; bytes that are not UTF-8 at
/// all are output too, so they are cut where decoding stopped understanding them.
fn boundary(bytes: &[u8]) -> usize {
    match std::str::from_utf8(bytes) {
        Ok(_) => bytes.len(),
        Err(error) => match error.error_len() {
            Some(length) => error.valid_up_to() + length,
            None => error.valid_up_to(),
        },
    }
}

/// A finished process, as an exit.
///
/// On Unix a death by signal has no code, and the signal is the only field that says which; a signal
/// this host sent is a termination, and one nobody here sent is the operating system's report.
#[cfg(unix)]
fn exit_of(status: ExitStatus, terminated: bool) -> SessionExit {
    use std::os::unix::process::ExitStatusExt;

    match status.signal() {
        Some(signal) => SessionExit {
            code: None,
            signal: Some(signal),
            reason: if terminated {
                ExitReason::Terminated
            } else {
                ExitReason::Signaled
            },
        },
        None => SessionExit {
            code: status.code(),
            signal: None,
            reason: ExitReason::Exited,
        },
    }
}

/// A finished process, as an exit, where the platform reports a code and no signal.
#[cfg(not(unix))]
fn exit_of(status: ExitStatus, terminated: bool) -> SessionExit {
    SessionExit {
        code: status.code(),
        signal: None,
        reason: if terminated {
            ExitReason::Terminated
        } else {
            ExitReason::Exited
        },
    }
}

/// Why a process could not be started, said in terms of the argv that asked for it.
fn spawn_error(program: &str, error: &io::Error) -> Error {
    let message = format!("{program}: {error}");
    match error.kind() {
        io::ErrorKind::NotFound => Error::not_found(message).at("argv"),
        io::ErrorKind::PermissionDenied => Error::denied(message).at("argv"),
        _ => Error::internal(message).at("argv"),
    }
}

/// Why writing to a session failed.
///
/// A broken pipe is not a bug in this crate: the process on the other end has ended, and that is a
/// state the caller can act on.
fn input_error(error: io::Error) -> Error {
    if error.kind() == io::ErrorKind::BrokenPipe {
        Error::new(
            ErrorKind::Conflict,
            "the session's input is closed: the process has ended",
        )
        .at("stdin")
    } else {
        Error::internal(format!("writing to a session's input failed: {error}")).at("stdin")
    }
}

#[cfg(test)]
mod tests {
    #![expect(
        clippy::unwrap_used,
        reason = "a test asserts, so a panic is how it reports the failure"
    )]

    use super::*;
    use crate::sandbox::{Files, NetMode, NetPolicy, Sandbox};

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
        assert!(error.message.contains("file write boundary"), "{error}");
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
}
