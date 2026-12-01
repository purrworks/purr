//! One session handle: the process, the output cursor and the input side.

use std::io::Write;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use async_trait::async_trait;

use super::process::{Run, input_error};
use crate::error::{Error, Result};
use crate::sandbox::{Session, SessionExit, SessionOutput};

/// How long a `wait` sleeps between looks at the child.
///
/// Polling rather than blocking inside `Child::wait`, because that call needs the lock `terminate`
/// needs, and a `wait` holding it would keep a caller from ending the process it is waiting for.
const EXIT_POLL: Duration = Duration::from_millis(5);

/// One process, and every handle that ends it.
///
/// A clone is a second handle on the same process rather than a second process: the manager holds one
/// so `list`, `terminate` and `close` act on the sessions a caller started.
#[derive(Clone)]
pub struct LocalSession {
    pub(super) id: String,
    pub(super) argv: Vec<String>,
    pub(super) pid: u32,
    pub(super) run: Arc<Run>,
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
