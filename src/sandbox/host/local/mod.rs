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
//!
//! One session owns one process, not a process tree. A descendant this host did not start outlives
//! the session that produced it, on both platforms: on Unix `kill` reaches a single pid and this host
//! puts the child in no process group of its own, and on Windows the child is started without a Job
//! Object. Ending a session therefore ends the one process it was given, which is what a terminal
//! does, and nothing that process started.

mod manager;
mod process;
mod session;
#[cfg(test)]
mod tests;

// Crate-visible rather than public: both are built only by this host and reached only through the
// traits `Backend::open` and `SessionManager::start` hand back, so exporting them would advertise two
// types a caller can neither construct nor name to any effect.
pub(crate) use manager::LocalManager;

use std::sync::Arc;

use async_trait::async_trait;

use crate::error::{Error, Result};
use crate::sandbox::{
    Backend, BackendCapabilities, Confine, Enforcement, SessionFeatures, SessionManager,
};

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
        // `Enforcement` has no flag for a deadline or an output cap, so the two bounds it cannot
        // declare are refused here rather than claimed and then dropped.
        if confine.exec.timeout_millis.is_some() {
            return Err(Error::unsupported(
                "this host has no clock of its own, so it cannot keep a deadline",
            )
            .at("exec.timeout_millis"));
        }
        if confine.resources.max_output_bytes.is_some() {
            return Err(Error::unsupported(
                "this host keeps every byte a session prints, so it cannot cap the output",
            )
            .at("resources.max_output_bytes"));
        }
        let manager: Arc<dyn SessionManager> = Arc::new(LocalManager::new(confine.clone()));
        Ok(manager)
    }
}
