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

mod manager;
mod process;
mod session;
#[cfg(test)]
mod tests;

pub use manager::LocalManager;
pub use session::LocalSession;

use std::sync::Arc;

use async_trait::async_trait;

use crate::error::Result;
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
        let manager: Arc<dyn SessionManager> = Arc::new(LocalManager::new(confine.clone()));
        Ok(manager)
    }
}
