//! One session handle: the process, the output cursor and the input side.

use std::sync::Arc;

use async_trait::async_trait;
use tokio::io::AsyncWriteExt;

use super::process::{Input, Run, input_error};
use crate::error::{Error, ErrorKind, Result};
use crate::sandbox::{SessionExit, SessionOutput};

/// One process, and every handle that ends it.
///
/// A clone is a second handle on the same process rather than a second process: the manager holds one
/// so `list`, `terminate` and `close` act on the sessions a caller started.
#[derive(Clone)]
pub(super) struct Session {
    id: String,
    argv: Vec<String>,
    pid: u32,
    run: Arc<Run>,
}

impl Session {
    /// One handle on one running process.
    ///
    /// A constructor rather than a struct literal, so the fields stay private: the manager starts a
    /// process and hands it over, and has no business reading what the session keeps about it.
    pub(super) fn new(id: String, argv: Vec<String>, pid: u32, run: Arc<Run>) -> Self {
        Self { id, argv, pid, run }
    }

    /// The handle's own id, for the manager's table.
    pub(super) fn key(&self) -> &str {
        &self.id
    }

    /// What the manager records for a listing, without reading the session's fields.
    pub(super) fn snapshot(&self) -> (String, Vec<String>, u32) {
        (self.id.clone(), self.argv.clone(), self.pid)
    }

    /// The process this handle speaks for, by reference to the one `Arc` that owns it.
    ///
    /// A clone is what lets the manager drop its table before it awaits a process: a guard held across
    /// an await is a future that cannot be sent to another thread.
    pub(super) fn process(&self) -> &Arc<Run> {
        &self.run
    }
}

#[async_trait]
impl crate::sandbox::Session for Session {
    fn id(&self) -> &str {
        &self.id
    }

    fn pid(&self) -> Option<u32> {
        Some(self.pid)
    }

    /// Wait for output after the cursor, or for the output to end.
    ///
    /// The wait is on the log rather than on the pipes, so a page arrives as a task pushes one instead
    /// of as a pipe read returns: two pumps write into one log in the order they read.
    async fn read(&self, after_seq: u64, max_bytes: usize) -> Result<SessionOutput> {
        self.run.wait_for_output(after_seq, max_bytes).await
    }

    async fn write(&self, bytes: &[u8]) -> Result<()> {
        let mut input = self.run.lock_stdin().await;
        match &mut *input {
            Input::Open(stdin) => {
                stdin.write_all(bytes).await.map_err(input_error)?;
                stdin.flush().await.map_err(input_error)
            }
            Input::Absent => Err(Error::unsupported("this session has no input side").at("stdin")),
            Input::Closed => {
                Err(Error::new(ErrorKind::Conflict, "this session's input is closed").at("stdin"))
            }
        }
    }

    async fn close_input(&self) -> Result<()> {
        // Dropping the handle is the close: the write end of the pipe going away is what a child reads
        // as the end of its input. A write holds the handle while it is in the pipe, and a write to a
        // child that is not reading parks there with a full pipe, so this does not queue behind one —
        // it answers, because "a write is in flight" is a fact the caller can act on and a hang is not.
        let Some(mut input) = self.run.try_lock_stdin() else {
            return Err(Error::new(
                ErrorKind::Conflict,
                "a write is in flight, so the input cannot be closed yet",
            )
            .at("stdin"));
        };
        if let Input::Open(_) = *input {
            *input = Input::Closed;
        }
        Ok(())
    }

    async fn terminate(&self) -> Result<()> {
        self.run.terminate().await
    }

    async fn wait(&self) -> Result<SessionExit> {
        self.run.wait_for_exit().await
    }

    async fn close(&self) -> Result<()> {
        // The process is ended before the input is closed, because a `write` parked in `write_all`
        // holds the input side: closing it first would wait for a child that never reads, while
        // ending the process drops the read end and releases the writer.
        self.run.terminate().await?;
        self.close_input().await
    }
}
