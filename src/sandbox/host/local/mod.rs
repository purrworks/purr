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

#[cfg(test)]
mod tests;

use std::sync::Arc;

use async_trait::async_trait;

use super::supervisor::{Spawn, Supervisor};
use crate::error::Result;
use crate::sandbox::{
    Backend, BackendCapabilities, Confine, Enforcement, SessionFeatures, SessionManager,
    SessionSpec,
};

/// The host that starts a process, with no boundary around it.
pub struct Local {
    supervisor: Supervisor,
}

impl Local {
    /// The host, as a value.
    #[must_use]
    pub fn new() -> Self {
        Self {
            supervisor: Supervisor::new(Arc::new(Plain)),
        }
    }
}

impl Default for Local {
    fn default() -> Self {
        Self::new()
    }
}

/// This host's half of the supervisor: no confinement, and no claims.
struct Plain;

impl Spawn for Plain {
    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            // The one `true` is the environment, which the supervisor sets on the child itself.
            // Everything else stays `false`, which is what makes `Sandbox::open` refuse a boundary
            // rather than run without it.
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

    fn argv(&self, spec: &SessionSpec) -> Result<Vec<String>> {
        // Nothing goes in front of the command line, because this host confines by starting the
        // process as it was asked for.
        Ok(spec.argv.clone())
    }
}

#[async_trait]
impl Backend for Local {
    fn capabilities(&self) -> BackendCapabilities {
        self.supervisor.capabilities()
    }

    async fn open(&self, confine: &Confine) -> Result<Arc<dyn SessionManager>> {
        self.supervisor.open(confine).await
    }
}
