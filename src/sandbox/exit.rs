use serde::{Deserialize, Serialize};

/// Why a process ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExitReason {
    /// A normal exit, including a non-zero code.
    Exited,
    /// The OS reported death by signal.
    ///
    /// A signal is Unix's. This is never produced on Windows, where [`SessionExit::signal`] is always
    /// `None` and a forced end is [`ExitReason::Terminated`].
    Signaled,
    /// A terminate call stopped it.
    Terminated,
    /// The timeout elapsed and it was killed.
    ///
    /// The local host keeps no clock and refuses a deadline, so it does not produce this.
    TimedOut,
    /// The backend lost it — the handle outlived the process it described.
    Lost,
}

/// How one process ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionExit {
    /// The exit code, when it exited normally.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<i32>,
    /// The signal, when a signal ended it.
    ///
    /// Always `None` on Windows, where there is no signal to report, so a caller branching on
    /// [`ExitReason::Signaled`] cannot reach that branch there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal: Option<i32>,
    /// Which of the two, and why.
    pub reason: ExitReason,
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------
