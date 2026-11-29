//! Everything one call is bound to.
//!
//! A parameter rather than a field on the tool, and nothing here is read from ambient state: a tool
//! that held its capabilities could not be shared between two callers, and one that read them from the
//! environment could be handed authority its caller never granted.

use std::sync::Arc;

use crate::error::{Error, Result};

use super::capability::CapView;

/// The file boundary: the roots a tool may read and write through.
///
/// A capability, not a path check. A tool that used `std::fs` instead would bypass the boundary
/// entirely, which is why the handle is the only way in.
pub trait FileTree: Send + Sync {
    /// Read one file, as bytes.
    ///
    /// # Errors
    ///
    /// The path is outside the boundary, or could not be read.
    fn read(&self, path: &str) -> Result<Vec<u8>>;

    /// Write one file.
    ///
    /// # Errors
    ///
    /// The path is outside the boundary, or could not be written.
    fn write(&self, path: &str, bytes: &[u8]) -> Result<()>;

    /// The readable roots, and the writable ones.
    fn roots(&self) -> (Vec<String>, Vec<String>);
}

/// What one call may reach.
///
/// The zero value is **not** "unrestricted": [`Binding::valid`] is false and a dispatcher refuses it.
/// A binding is only ever assembled by whoever owns the capabilities.
#[derive(Clone, Copy)]
pub struct Binding<'a> {
    caps: Option<CapView<'a>>,
}

impl<'a> Binding<'a> {
    /// Assemble the authority for one call.
    #[must_use]
    pub fn new(caps: CapView<'a>) -> Self {
        Self { caps: Some(caps) }
    }

    /// A binding that carries nothing, which is what a tool gets when nothing was assembled.
    #[must_use]
    pub fn empty() -> Self {
        Self { caps: None }
    }

    /// Whether anything was assembled at all.
    #[must_use]
    pub fn valid(&self) -> bool {
        self.caps.is_some()
    }

    /// The capabilities this call may read.
    #[must_use]
    pub fn caps(&self) -> CapView<'a> {
        self.caps.unwrap_or_else(CapView::empty)
    }

    /// The file boundary, when the tool declared it.
    #[must_use]
    pub fn file_tree(&self) -> Option<&'a Arc<dyn FileTree>> {
        self.caps.and_then(|caps| caps.file_tree())
    }

    /// The skill catalogue, when the tool declared it.
    #[must_use]
    pub fn skills(&self) -> Option<&'a Arc<dyn crate::skill::SkillIndex>> {
        self.caps.and_then(|caps| caps.skills())
    }

    /// A model, when the tool declared it.
    ///
    /// # Errors
    ///
    /// The binding carries no capabilities at all.
    pub fn models(&self) -> Result<&'a Arc<dyn crate::inference::Generator>> {
        self.caps
            .ok_or_else(|| Error::internal("a binding without capabilities"))?
            .models()
    }
}
