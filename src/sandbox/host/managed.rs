//! The session manager whose lifetime is also its egress transport's.

use std::sync::Arc;

use async_trait::async_trait;

#[cfg(all(feature = "sandbox-bwrap", target_os = "linux"))]
use super::proxy::Proxy;
use crate::error::Result;
use crate::sandbox::{Session, SessionInfo, SessionManager, SessionSpec};

/// A resource the manager owns for exactly as long as the boundary exists.
///
/// bwrap's proxy is a Unix listener and seatbelt's is a loopback one, so the two hosts hold
/// different transports with the same lifetime: it must outlive the manager's sessions and must not
/// outlive the boundary. A session still held after its manager closed has lost its egress path,
/// which is the same fact as "the boundary is gone".
pub(in crate::sandbox::host) trait Guard: Send + Sync {
    /// Release it now. Calling this more than once is harmless.
    fn stop(&self);
}

#[cfg(all(feature = "sandbox-bwrap", target_os = "linux"))]
impl Guard for Proxy {
    fn stop(&self) {
        Proxy::stop(self);
    }
}

/// A manager with an egress transport whose lifetime is the boundary's.
pub(in crate::sandbox::host) struct Managed {
    inner: Arc<dyn SessionManager>,
    guard: Box<dyn Guard>,
}

impl Managed {
    /// Wrap the supervisor's manager so the transport stops with it, on `close` and on `Drop`.
    pub(in crate::sandbox::host) fn new(
        inner: Arc<dyn SessionManager>,
        guard: impl Guard + 'static,
    ) -> Self {
        Self {
            inner,
            guard: Box::new(guard),
        }
    }
}

#[async_trait]
impl SessionManager for Managed {
    async fn start(&self, spec: SessionSpec) -> Result<Box<dyn Session>> {
        self.inner.start(spec).await
    }

    async fn list(&self) -> Result<Vec<SessionInfo>> {
        self.inner.list().await
    }

    async fn terminate(&self, id: &str) -> Result<()> {
        self.inner.terminate(id).await
    }

    async fn close(&self) -> Result<()> {
        let result = self.inner.close().await;
        self.guard.stop();
        result
    }
}

impl Drop for Managed {
    fn drop(&mut self) {
        self.guard.stop();
    }
}
