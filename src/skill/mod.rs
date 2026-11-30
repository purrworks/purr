//! Instructions a caller can offer.
//!
//! A skill is a directory whose entry point is `SKILL.md`, following the published Agent Skills
//! layout rather than inventing one. What travels here is the catalogue entry — a name, one line, and
//! where the body lives — because that is the first level of disclosure: a prompt carries every name
//! and description, and nobody pays for the bodies until one is asked for.
//!
//! There is no `load`. A body is bytes, and the only door to bytes is the file tree, inside the same
//! boundary as everything else. A second door to the same files would be a boundary with a side
//! entrance.

mod item;
mod name;
#[cfg(test)]
mod tests;

pub use item::{Skill, SkillMeta};
pub use name::SkillName;

/// The catalogue a caller offers.
///
/// Two questions and no third: **what is there**, and **what matches**. Descriptions are one line each,
/// which is what lets a prompt carry the catalogue without carrying every body.
pub trait SkillIndex: Send + Sync {
    /// Every offered skill, in the order it should be presented.
    fn list(&self) -> Vec<Skill>;

    /// The skills matching a query.
    ///
    /// Defaulted to a case-insensitive match on the name and the description, because a caller with
    /// five skills has no reason to write a ranker. An index that can do better overrides it.
    fn search(&self, query: &str) -> Vec<Skill> {
        let query = query.to_lowercase();
        self.list()
            .into_iter()
            .filter(|skill| {
                skill.name.as_str().contains(&query)
                    || skill.description.to_lowercase().contains(&query)
            })
            .collect()
    }
}
