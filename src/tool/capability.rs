//! What a tool may touch, and how it is handed the thing it asked for.
//!
//! A tool declares the kinds it needs as a `&'static [Kind]`, and receives exactly those. The
//! mechanism is the type, not a check: a capability the tool did not declare is not in its view, so
//! reading it is `None` or an error rather than a value that happened to be assembled nearby.

use std::sync::Arc;

use super::binding::FileTree;
use crate::error::{Error, ErrorKind, Result};
use crate::inference::Generator;
use crate::skill::SkillIndex;

/// One capability a host fills for a tool.
///
/// An enum rather than a string-keyed bag: the identity of a capability is a variant, so a tool asks
/// for the thing it needs and a host cannot hand it a misspelt one.
#[derive(Clone)]
pub enum Capability {
    /// The file boundary.
    FileTree(Arc<dyn FileTree>),
    /// The skill catalogue.
    Skills(Arc<dyn SkillIndex>),
    /// A model a tool may call.
    Models(Arc<dyn Generator>),
}

/// Which capability, without its value.
///
/// A `Copy` discriminant, so a tool's declaration is a `&'static [Kind]`: no allocation, and no name
/// that no variant matches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Kind {
    /// [`Capability::FileTree`].
    FileTree,
    /// [`Capability::Skills`].
    Skills,
    /// [`Capability::Models`].
    Models,
}

impl Capability {
    /// Which capability this is.
    #[must_use]
    pub fn kind(&self) -> Kind {
        match self {
            Self::FileTree(_) => Kind::FileTree,
            Self::Skills(_) => Kind::Skills,
            Self::Models(_) => Kind::Models,
        }
    }
}

impl std::fmt::Debug for Capability {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "Capability::{:?}", self.kind())
    }
}

impl Kind {
    /// Its name, for an error a human reads.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::FileTree => "file tree",
            Self::Skills => "skills",
            Self::Models => "models",
        }
    }
}

/// The capabilities one caller assembled.
///
/// A builder: the caller fills it, hands out a [`CapView`], and stops touching it.
#[derive(Clone, Default)]
pub struct CapSet {
    slots: Vec<Capability>,
}

impl CapSet {
    /// An empty set.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Fill one capability, replacing any capability of the same kind.
    pub fn provide(&mut self, capability: Capability) -> &mut Self {
        self.slots.retain(|slot| slot.kind() != capability.kind());
        self.slots.push(capability);
        self
    }

    /// Whether the set carries a kind.
    #[must_use]
    pub fn has(&self, kind: Kind) -> bool {
        self.slots.iter().any(|slot| slot.kind() == kind)
    }

    /// The kinds a tool declared that this set cannot satisfy, sorted so a failed assembly reports the
    /// same list every run.
    ///
    /// This is the construction-time check: a caller validates a tool's needs against the set it built,
    /// so a program that cannot serve a tool says so once, at assembly, rather than once per call.
    #[must_use]
    pub fn missing(&self, needs: &[Kind]) -> Vec<Kind> {
        let mut missing: Vec<Kind> = needs
            .iter()
            .copied()
            .filter(|kind| !self.has(*kind))
            .collect();
        missing.sort_unstable();
        missing.dedup();
        missing
    }

    /// A view that hands out everything the set holds.
    ///
    /// Not a licence: a tool still reads only the kinds it declared, because [`CapView::narrowed`] is
    /// how a caller hands one out.
    #[must_use]
    pub fn view(&self) -> CapView<'_> {
        CapView {
            slots: &self.slots,
            allow: None,
        }
    }
}

/// Which kinds a view may hand out.
#[derive(Debug, Clone, Default)]
pub struct Allow(Vec<Kind>);

impl Allow {
    /// Allow exactly these.
    #[must_use]
    pub fn of(needs: &[Kind]) -> Self {
        Self(needs.to_vec())
    }

    /// Whether a kind is allowed.
    #[must_use]
    pub fn permits(&self, kind: Kind) -> bool {
        self.0.contains(&kind)
    }
}

/// A borrowed, narrowed read view over a [`CapSet`].
///
/// Named accessors rather than a generic `get`: the compiler knows which capability each one hands
/// back, so reading the wrong type is not a `None` at runtime.
#[derive(Clone, Copy)]
pub struct CapView<'a> {
    slots: &'a [Capability],
    allow: Option<&'a Allow>,
}

static NO_SLOTS: &[Capability] = &[];

impl<'a> CapView<'a> {
    /// A view that carries nothing.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            slots: NO_SLOTS,
            allow: None,
        }
    }

    fn find(&self, kind: Kind) -> Option<&'a Capability> {
        if let Some(allow) = self.allow
            && !allow.permits(kind)
        {
            return None;
        }
        self.slots.iter().find(|slot| slot.kind() == kind)
    }

    /// The file boundary, when the tool declared it.
    #[must_use]
    pub fn file_tree(&self) -> Option<&'a Arc<dyn FileTree>> {
        match self.find(Kind::FileTree) {
            Some(Capability::FileTree(tree)) => Some(tree),
            _ => None,
        }
    }

    /// The skill catalogue, when the tool declared it.
    #[must_use]
    pub fn skills(&self) -> Option<&'a Arc<dyn SkillIndex>> {
        match self.find(Kind::Skills) {
            Some(Capability::Skills(index)) => Some(index),
            _ => None,
        }
    }

    /// A model, when the tool declared it.
    ///
    /// `Err` rather than `None` because a tool that declared this and did not get it is a deployment
    /// gap, not a caller mistake, and a silent `None` would turn it into a mysterious empty answer.
    pub fn models(&self) -> Result<&'a Arc<dyn Generator>> {
        match self.find(Kind::Models) {
            Some(Capability::Models(models)) => Ok(models),
            _ => Err(self.absent(Kind::Models)),
        }
    }

    fn absent(&self, kind: Kind) -> Error {
        Error::new(
            ErrorKind::Unsupported,
            format!(
                "this deployment does not provide the {} capability",
                kind.as_str()
            ),
        )
    }

    /// Whether this view can hand out a kind.
    ///
    /// Asked before narrowing, so an error can name the capabilities this caller does not carry rather
    /// than the ones the tool asked for.
    #[must_use]
    pub fn permits(&self, kind: Kind) -> bool {
        self.find(kind).is_some()
    }

    /// A view narrowed to exactly these kinds.
    #[must_use]
    pub fn narrowed(&self, allow: &'a Allow) -> Self {
        Self {
            slots: self.slots,
            allow: Some(allow),
        }
    }

    /// How many capabilities are reachable.
    #[must_use]
    pub fn len(&self) -> usize {
        match self.allow {
            None => self.slots.len(),
            Some(allow) => self
                .slots
                .iter()
                .filter(|slot| allow.permits(slot.kind()))
                .count(),
        }
    }

    /// Whether nothing is reachable.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}
