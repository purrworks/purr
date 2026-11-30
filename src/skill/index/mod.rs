//! Implementations of [`SkillIndex`](crate::skill::SkillIndex) that read a store.
//!
//! This is where a third-party crate may be named, because reading a store is the one part of a
//! catalogue that cannot be written without knowing the store's format. The core parses nothing: a
//! `SKILL.md` body is bytes, and its frontmatter is YAML, so the parser lives here behind a feature
//! rather than in the dependency list every caller pays for.

#[cfg(feature = "skill-directory")]
mod directory;
#[cfg(feature = "skill-directory")]
mod live;
#[cfg(feature = "skill-directory")]
mod rank;

#[cfg(feature = "skill-directory")]
pub use directory::Directory;
#[cfg(feature = "skill-directory")]
pub use live::{Live, Refresh};
