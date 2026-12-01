//! One boundary's sessions: the table, its lifetime and the processes they run.

use std::collections::BTreeMap;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;

use async_trait::async_trait;

use super::process::{Log, Run, pump, spawn_error};
use super::session::LocalSession;
use crate::error::{Error, ErrorKind, Result};
use crate::sandbox::{Confine, Session, SessionInfo, SessionManager, SessionSpec, SessionStream};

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
    /// Built by [`Backend::open`](crate::sandbox::Backend::open) and nowhere else, so a boundary
    /// exists only after the check in `Sandbox::open` has read what this host can enforce.
    pub(super) fn new(confine: Confine) -> Self {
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
