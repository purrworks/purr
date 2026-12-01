//! The process one session runs on: its pipes, its output log and its exit.

use std::io;
use std::process::{Child, ChildStdin, ExitStatus};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

use crate::error::{Error, ErrorKind, Result};
use crate::sandbox::{ExitReason, OutputChunk, SessionExit, SessionOutput, SessionStream};

/// How long a waiter sleeps before looking again.
///
/// Two things have to come back and look — a `wait` for the exit, and a `read` parked on the log's
/// condvar — because the only notifier is a pump, and a pump ends only when its pipe closes. A
/// process can exit with a grandchild still holding that pipe, so neither can park forever.
pub(super) const EXIT_POLL: Duration = Duration::from_millis(5);

/// How long "the process is gone and no pump is holding anything" must stay true before a reader
/// stops.
///
/// The condition alone is not enough: a pump inside `read` on a pipe the child has just closed looks
/// exactly like one parked on a pipe a grandchild holds, and the call returns zero a moment later. The
/// window is how that moment is given to it. It costs latency only in the abandoned case, and the
/// alternative — trusting the first observation — is how a clean session was reported as a lost tail
/// under load.
const TAIL_GRACE: Duration = Duration::from_millis(500);

/// How much one read takes off a pipe, and so the largest chunk a page can carry.
const CHUNK_BYTES: usize = 8 * 1024;

/// What every handle on one process shares.
pub(super) struct Run {
    /// The child, behind a lock held only for the calls that need it: `kill`, `try_wait`, and nothing
    /// blocking.
    child: Mutex<Child>,
    /// The exit, once it has been reaped. `try_wait` on a reaped process answers from the child's own
    /// cache, but the reason a signal ended it is only readable here.
    exit: Mutex<Option<SessionExit>>,
    /// The input side, and what became of it.
    stdin: Mutex<Input>,
    /// The output read so far.
    log: Mutex<Log>,
    /// Wakes a `read` when output arrives or a stream ends.
    wake: Condvar,
    /// Whether this host ended the process, which is what tells `Terminated` from `Signaled`.
    terminated: AtomicBool,
    /// How many pumps are inside a `read` right now.
    ///
    /// A pump inside the call holds nothing — the pipe is empty and it is waiting for a writer — so
    /// when every still-open stream is in that state, no bytes are in flight and a reader may stop. A
    /// timer cannot tell that apart from a thread the scheduler has not reached, which is how a
    /// clean session was once reported as a lost tail on a saturated runner.
    reading: AtomicUsize,
    /// Whether a reader gave up on the tail, after which the pumps keep nothing more.
    ///
    /// Without this the field would be a claim the log keeps breaking: the pumps are detached and the
    /// log is not trimmed, so the grandchild's next bytes would be pushed at the very sequence number
    /// the page called unreadable, and a later read would deliver them.
    abandoned: AtomicBool,
}

impl Run {
    /// One process, with both output streams still writing.
    pub(super) fn new(child: Child, stdin: Option<ChildStdin>) -> Self {
        let stdin = match stdin {
            Some(pipe) => Input::Open(pipe),
            None => Input::Absent,
        };
        Self {
            child: Mutex::new(child),
            exit: Mutex::new(None),
            stdin: Mutex::new(stdin),
            log: Mutex::new(Log {
                chunks: Vec::new(),
                open: 2,
            }),
            wake: Condvar::new(),
            terminated: AtomicBool::new(false),
            reading: AtomicUsize::new(0),
            abandoned: AtomicBool::new(false),
        }
    }

    pub(super) fn lock_log(&self) -> Result<MutexGuard<'_, Log>> {
        self.log
            .lock()
            .map_err(|_| Error::internal("a session's output lock was poisoned"))
    }

    /// Whether a pump is between a `read` and a `push`, and so may still be holding bytes.
    fn bytes_in_flight(&self, log: &Log) -> bool {
        // A pump inside `read` holds nothing, and neither does one that has finished; only the state
        // in between can carry bytes this host has not been handed yet.
        self.reading.load(Ordering::SeqCst) < log.open
    }

    /// Wait for output after the cursor, or for the output to end.
    ///
    /// The wait lives here rather than in the session so the condvar stays private: a caller with a
    /// guard it can park on is a caller that can park wrong.
    pub(super) fn wait_for_output(
        &self,
        log: MutexGuard<'_, Log>,
        after_seq: u64,
        max_bytes: usize,
    ) -> Result<SessionOutput> {
        let mut log = log;
        // When the "nothing is in flight" condition was first seen, so a single observation is not
        // enough to declare a tail.
        let mut quiet_since: Option<std::time::Instant> = None;
        loop {
            let exited = self.poll_exit()?.is_some();
            let abandoned = self.abandoned.load(Ordering::SeqCst);
            let page = log.page(after_seq, max_bytes, abandoned);
            // Output the pumps have taken is handed over even when the process is gone: a child that
            // exits after writing leaves its last bytes in the pipe, and dropping them would make the
            // tail loss cover something that was actually read.
            if !page.chunks.is_empty() {
                return Ok(page);
            }
            if page.eof {
                return Ok(page);
            }
            let quiet = exited && !self.bytes_in_flight(&log);
            if !quiet {
                quiet_since = None;
            } else if quiet_since.is_none() {
                quiet_since = Some(std::time::Instant::now());
            }
            if quiet_since.is_some_and(|since| since.elapsed() >= TAIL_GRACE) {
                // The process is gone and, for a whole window, no pump has been holding anything:
                // whatever the pipes still hold is held by someone else, so stopping here cannot
                // truncate output this host took.
                self.abandoned.store(true, Ordering::SeqCst);
                self.wake.notify_all();
                return Ok(SessionOutput {
                    next_seq: after_seq,
                    chunks: Vec::new(),
                    eof: true,
                    dropped_before: None,
                    tail_lost: Some(after_seq),
                });
            }
            // A bounded wait, not an unbounded one: the notifier is a pump, and a pump ends only when
            // its pipe closes. A process that exits while a grandchild holds the pipes notifies
            // nothing, so the wait has to come back and look at the exit.
            let (guard, _) = self
                .wake
                .wait_timeout(log, EXIT_POLL)
                .map_err(|_| Error::internal("a session's output lock was poisoned").at("read"))?;
            log = guard;
        }
    }

    pub(super) fn lock_stdin(&self) -> Result<MutexGuard<'_, Input>> {
        self.stdin
            .lock()
            .map_err(|_| Error::internal("a session's input lock was poisoned"))
    }

    /// Add one chunk of output, at the next sequence number.
    fn push(&self, stream: SessionStream, bytes: Vec<u8>) {
        if let Ok(mut log) = self.log.lock() {
            if self.abandoned.load(Ordering::SeqCst) {
                // The reader has said it will not look again, so keeping this would make the coordinate
                // it was given a lie.
                return;
            }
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
    pub(super) fn poll_exit(&self) -> Result<Option<SessionExit>> {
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

    /// End the process, if it is still running, and reap it.
    ///
    /// The reap is here rather than left to `poll_exit`, because `std::process::Child` neither kills nor
    /// waits when it is dropped: a session ended and then forgotten would leave a zombie for the life of
    /// the application, and `Session::close` promises a process that ended. `SIGKILL` cannot be caught,
    /// so this returns at once, and a `wait` after it reads the exit instead of polling for one.
    pub(super) fn terminate(&self) -> Result<()> {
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
            .map_err(|error| Error::internal(format!("ending a session failed: {error}")))?;
        let status = child
            .wait()
            .map_err(|error| Error::internal(format!("reaping a session failed: {error}")))?;
        let exit = exit_of(status, true);
        // The child's lock is dropped before the exit's is taken: `poll_exit` takes them in the other
        // order, so a `terminate` holding both would deadlock against it.
        drop(child);
        *self
            .exit
            .lock()
            .map_err(|_| Error::internal("a session's exit lock was poisoned"))? = Some(exit);
        Ok(())
    }

    fn lock_child(&self) -> Result<MutexGuard<'_, Child>> {
        self.child
            .lock()
            .map_err(|_| Error::internal("a session's process lock was poisoned"))
    }
}

/// What the two pumps have taken off the pipes so far.
pub(super) struct Log {
    /// Every chunk, in the order it was read.
    ///
    /// Nothing is dropped, so a chunk's sequence number is its index and a page is a slice rather than
    /// a search. A local backend never reports a gap, because it never discards output.
    chunks: Vec<OutputChunk>,
    /// Streams still writing; zero means the output has finished.
    open: usize,
}

impl Log {
    /// One page of what the pumps have taken so far.
    ///
    /// `eof` is the pipes' answer: both have closed. Whether the *process* has ended is the reader's
    /// question, because a child exits before its pumps have drained what is already in the pipe.
    fn page(&self, after_seq: u64, max_bytes: usize, abandoned: bool) -> SessionOutput {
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
        let drained = start.saturating_add(chunks.len()) >= self.chunks.len();
        SessionOutput {
            next_seq,
            // An abandoned tail ends the output as far as a caller is concerned: the pipes are still
            // open, and nothing that arrives on them will be kept.
            eof: drained && (self.open == 0 || abandoned),
            tail_lost: abandoned.then_some(after_seq),
            chunks,
            dropped_before: None,
        }
    }
}

/// The input side of one process, and what became of it.
///
/// The states are kept apart because they mean different things to a caller: a spec that asked for no
/// input side has nowhere to write, while a session whose input was closed after being asked for is a
/// conflict rather than a feature that never existed.
pub(super) enum Input {
    /// The spec asked for no input side.
    Absent,
    /// The pipe, while it is open.
    Open(ChildStdin),
    /// A pipe that was closed after a caller asked for one.
    Closed,
}

/// Read one pipe to its end, cutting what arrives into chunks.
pub(super) fn pump(mut pipe: impl io::Read, stream: SessionStream, run: Arc<Run>) {
    let mut buffer = vec![0u8; CHUNK_BYTES];
    let mut carry: Vec<u8> = Vec::new();
    loop {
        run.reading.fetch_add(1, Ordering::SeqCst);
        let read = pipe.read(&mut buffer);
        run.reading.fetch_sub(1, Ordering::SeqCst);
        match read {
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
pub(super) fn boundary(bytes: &[u8]) -> usize {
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
pub(super) fn spawn_error(program: &str, error: &io::Error) -> Error {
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
pub(super) fn input_error(error: io::Error) -> Error {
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
