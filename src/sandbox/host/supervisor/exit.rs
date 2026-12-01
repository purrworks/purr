//! A finished process, as an exit.

use std::process::ExitStatus;

use crate::sandbox::{ExitReason, SessionExit};

/// A finished process, as an exit.
///
/// On Unix a death by signal has no code, and the signal is the only field that says which; a signal
/// this supervisor sent is a termination, and one nobody here sent is the operating system's report.
#[cfg(unix)]
pub(super) fn exit_of(status: ExitStatus, terminated: bool) -> SessionExit {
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
pub(super) fn exit_of(status: ExitStatus, terminated: bool) -> SessionExit {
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
