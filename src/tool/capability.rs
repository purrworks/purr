//! What a tool may touch, and how it is handed the thing it asked for.
//!
//! A capability is **a name and a value**. The name is what a tool declares in
//! [`Tool::needs`](super::Tool::needs); the value is the object behind it. The name is a `const` on
//! a trait, so a capability purr-kit does not ship is added by implementing [`Capability`] where the
//! object is defined, and this crate is not changed. Nothing here is an enum, which is what keeps
//! that true.
//!
//! The set owns; the view borrows. [`CapSet`] holds one `Arc` per name, and a [`CapView`] hands out
//! references into that map, so nothing a tool receives can outlive the caller that assembled it.
//! That is the point of the borrow: an `Arc` placed in a tool's hand is a handle whose close nobody
//! can see, and a reference cannot be kept.
//!
//! One contract is not enforceable by the compiler: two capability types must not declare the same
//! [`Capability::NAME`]. If they did, [`CapSet::provide`] would replace the first and `get::<T>()` for
//! it would find a value of the other type and report it absent, while [`CapSet::has`] said it was
//! there. Names are written as literals in the crate that defines the capability, so the collision is
//! visible in a review.

use std::any::Any;
use std::collections::BTreeMap;
use std::sync::Arc;

use crate::error::{Error, ErrorKind, Result};

/// One thing a tool may be handed.
///
/// A trait rather than an enum, and with no implementation in this crate: *which* capabilities exist
/// is the application's decision, because a capability is a handle into the application's own world.
/// purr-kit supplies the mechanism — a typed slot a tool can read — and no opinion about what goes in it.
///
/// Implementing it is one line:
///
/// ```ignore
/// impl Capability for dyn Postgres { const NAME: &'static str = "postgres"; }
/// ```
pub trait Capability: Send + Sync + 'static {
    /// A stable name, used where a tool declares what it needs and in the error that names a gap.
    ///
    /// It is unique in the process: two types declaring one name would make a request match a value
    /// of the other type, which reads as an absent capability.
    const NAME: &'static str;
}

/// A value behind the erasure, with the one thing a caller needs from it: a downcast.
///
/// `Arc<dyn Any>` would do until the day the value is unsized: a capability is usually a trait object,
/// and `dyn Any` cannot be downcast to one. A holder generic over the value is a sized type, so
/// `downcast_ref::<Slot<dyn Postgres>>()` works and yields the `Arc` the provider put in.
trait Erased: Send + Sync {
    fn as_any(&self) -> &dyn Any;
}

struct Slot<T: Capability + ?Sized>(Arc<T>);

impl<T: Capability + ?Sized> Erased for Slot<T> {
    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// The capabilities one caller assembled, one value per name.
///
/// A builder: the caller fills it, hands out a [`CapView`], and stops touching it. The set is what
/// owns the values, which is why it is the only thing that can drop them.
#[derive(Clone, Default)]
pub struct CapSet {
    slots: BTreeMap<&'static str, Arc<dyn Erased>>,
}

impl CapSet {
    /// An empty set.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Fill one capability, replacing whatever was under the same name.
    ///
    /// Keyed by [`Capability::NAME`], which is a literal in the crate that defines the capability, so
    /// there is no syntax to get wrong: a name is either the one purr-kit publishes or the one the
    /// application wrote down.
    pub fn provide<T: Capability + ?Sized>(&mut self, value: Arc<T>) -> &mut Self {
        self.slots.insert(T::NAME, Arc::new(Slot(value)));
        self
    }

    /// The capability of one type, when this set carries it.
    #[must_use]
    pub fn get<T: Capability + ?Sized>(&self) -> Option<&Arc<T>> {
        self.slots
            .get(T::NAME)
            .and_then(|slot| slot.as_any().downcast_ref::<Slot<T>>())
            .map(|slot| &slot.0)
    }

    /// Whether anything is carried under this name.
    #[must_use]
    pub fn has(&self, name: &str) -> bool {
        self.slots.contains_key(name)
    }

    /// The declared names this set cannot satisfy, sorted so a report is stable.
    ///
    /// This is the construction-time check: a caller validates a tool's needs against the set it
    /// built, so a program that cannot serve a tool says so once, at assembly, rather than once per
    /// call.
    #[must_use]
    pub fn missing(&self, needs: &[&'static str]) -> Vec<&'static str> {
        let mut missing: Vec<&'static str> = needs
            .iter()
            .copied()
            .filter(|name| !self.has(name))
            .collect();
        missing.sort_unstable();
        missing.dedup();
        missing
    }

    /// A view that hands out everything the set holds.
    ///
    /// Not a licence: a tool still reads only the names it declared, because [`CapView::narrowed`] is
    /// how a caller hands one out.
    #[must_use]
    pub fn view(&self) -> CapView<'_> {
        CapView {
            slots: &self.slots,
            allow: None,
        }
    }
}

impl std::fmt::Debug for CapSet {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The values are `dyn Any`: printing them would need a bound this type deliberately does not
        // have, and printing the names is what a reader of a deployment actually needs.
        formatter
            .debug_struct("CapSet")
            .field("names", &self.slots.keys().collect::<Vec<_>>())
            .finish()
    }
}

/// Which names a view may hand out.
#[derive(Debug, Clone, Default)]
pub struct Allow(Vec<&'static str>);

impl Allow {
    /// Allow exactly these.
    #[must_use]
    pub fn of(needs: &[&'static str]) -> Self {
        Self(needs.to_vec())
    }

    /// Whether a name is allowed.
    #[must_use]
    pub fn permits(&self, name: &str) -> bool {
        self.0.contains(&name)
    }
}

/// A borrowed, narrowed read view over a [`CapSet`].
///
/// `get::<T>()` rather than one accessor per capability: the type asked for decides which slot is
/// read, so this one shape serves the three capabilities purr-kit ships and the ones it has never heard
/// of.
#[derive(Clone, Copy)]
pub struct CapView<'a> {
    slots: &'a BTreeMap<&'static str, Arc<dyn Erased>>,
    allow: Option<&'a Allow>,
}

static NO_SLOTS: BTreeMap<&'static str, Arc<dyn Erased>> = BTreeMap::new();

impl<'a> CapView<'a> {
    /// A view that carries nothing.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            slots: &NO_SLOTS,
            allow: None,
        }
    }

    fn permits(&self, name: &str) -> bool {
        match self.allow {
            None => true,
            Some(allow) => allow.permits(name),
        }
    }

    /// Whether this view can hand out a name.
    ///
    /// Asked before narrowing, so an error can name the capabilities this caller does not carry
    /// rather than the ones the tool asked for.
    #[must_use]
    pub fn has(&self, name: &str) -> bool {
        self.permits(name) && self.slots.contains_key(name)
    }

    /// The capability, when it is both present and permitted.
    ///
    /// # Errors
    ///
    /// The caller does not carry this capability, or did not permit it for this call.
    pub fn get<T: Capability + ?Sized>(&self) -> Result<&'a Arc<T>> {
        if self.permits(T::NAME)
            && let Some(slot) = self.slots.get(T::NAME)
            && let Some(slot) = slot.as_any().downcast_ref::<Slot<T>>()
        {
            return Ok(&slot.0);
        }
        Err(self.absent(T::NAME))
    }

    fn absent(&self, name: &str) -> Error {
        Error::new(
            ErrorKind::Unsupported,
            format!("this call does not carry the {name} capability"),
        )
    }

    /// A view narrowed to exactly these names.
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
                .keys()
                .copied()
                .filter(|name| allow.permits(name))
                .count(),
        }
    }

    /// Whether nothing is reachable.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}
