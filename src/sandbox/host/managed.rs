//! The session manager whose lifetime is also the egress proxy's.

use std::sync::Arc;

use async_trait::async_trait;

use super::proxy::Proxy;
use crate::error::Result;
use crate::sandbox::{Session, SessionInfo, SessionManager, SessionSpec};

/// A manager with an egress proxy whose lifetime is the boundary's.
pub(in crate::sandbox::host) struct Managed {
    inner: Arc<dyn SessionManager>,
    proxy: Proxy,
}

impl Managed {
    /// Wrap the supervisor's manager so the proxy stops with it, on `close` and on `Drop`.
    pub(in crate::sandbox::host) fn new(inner: Arc<dyn SessionManager>, proxy: Proxy) -> Self {
        Self { inner, proxy }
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
        self.proxy.stop();
        result
    }
}

impl Drop for Managed {
    fn drop(&mut self) {
        self.proxy.stop();
    }
}
