//! Options one driver understands, kept typed until the moment they are erased.
//!
//! # The problem this exists for
//!
//! A request has to be one type, so that a `Generator` can be a trait object; but a provider's
//! options are not one type, and two of them differ per operation. The same vendor offers
//! `image { size, quality }` and `text { temperature, top_p }`, and a single struct holding both would
//! carry `size` on a text call.
//!
//! So the options are **typed at both ends and erased only in between**: whoever builds the call
//! inserts a concrete value, whoever serves it asks for that concrete type back. A misspelled name is
//! not a value that fails at runtime; it is not code that compiles.
//!
//! # What this costs
//!
//! A request carrying `Options` cannot derive `Serialize`: a `Box<dyn Any>` has no wire form. That is
//! the honest price. An application that must persist a request chooses its own representation,
//! instead of the whole request being modelled around a value the crate never reads.

use std::any::Any;
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

/// One driver's options for one of its operations.
///
/// Implemented by the driver's own crate, next to the operation it configures. The id is a literal, so
/// it cannot be assembled from user input by mistake.
pub trait ProviderOptions: Clone + Send + Sync + 'static {
    /// A stable name, `vendor/operation`, such as `openai/text` or `openai/image`.
    ///
    /// It appears in error messages and in the list a driver declares it accepts, which is what turns
    /// "this driver ignored your settings" into "this driver does not know that name".
    const ID: &'static str;
}

/// A value behind the erasure, with the two things a request needs from it: a downcast and a clone.
///
/// `Box<dyn Any>` carries neither on its own. Cloning matters because a request is cloned: a fallback
/// chain sends one conversation to several models, and rebuilding the options for each attempt would
/// make a retry a different call.
trait Erased: Send + Sync {
    fn as_any(&self) -> &dyn Any;
    fn clone_box(&self) -> Box<dyn Erased>;
}

impl<T: ProviderOptions> Erased for T {
    fn as_any(&self) -> &dyn Any {
        self
    }

    fn clone_box(&self) -> Box<dyn Erased> {
        Box::new(self.clone())
    }
}

/// The typed options of one call, keyed by name.
///
/// One value per name, because two values for one operation have no meaning: a driver asks for the
/// type it serves, and either finds it or does not.
#[derive(Default)]
pub struct Options(BTreeMap<&'static str, Box<dyn Erased>>);

impl Clone for Options {
    fn clone(&self) -> Self {
        Self(
            self.0
                .iter()
                .map(|(id, value)| (*id, value.clone_box()))
                .collect(),
        )
    }
}

impl Options {
    /// Empty.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Add one driver's options, replacing whatever was under the same name.
    ///
    /// Nothing is validated beyond the type system: `T::ID` is a literal in the driver's crate, so
    /// there is no syntax to get wrong.
    pub fn insert<T: ProviderOptions>(&mut self, value: T) -> &mut Self {
        self.0.insert(T::ID, Box::new(value));
        self
    }

    /// The options of one type, when this call carries them.
    #[must_use]
    pub fn get<T: ProviderOptions>(&self) -> Option<&T> {
        self.0
            .get(T::ID)
            .and_then(|value| value.as_any().downcast_ref())
    }

    /// Take the options of one type out of the set.
    pub fn take<T: ProviderOptions>(&mut self) -> Option<T> {
        self.0
            .remove(T::ID)
            .and_then(|value| value.clone_box().as_any().downcast_ref::<T>().cloned())
    }

    /// Whether anything is carried under this name.
    #[must_use]
    pub fn contains(&self, id: &str) -> bool {
        self.0.contains_key(id)
    }

    /// Every name in the set, in a stable order.
    pub fn ids(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.0.keys().copied()
    }

    /// Whether there is nothing here.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// How many entries there are.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }
}

impl std::fmt::Debug for Options {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The values are `dyn Any`: printing them would need a bound this type deliberately does not
        // have, and printing nothing but names is what a reader of a request actually needs.
        formatter
            .debug_struct("Options")
            .field("ids", &self.0.keys().collect::<Vec<_>>())
            .finish()
    }
}

/// Refuse options a driver does not recognise.
///
/// Called before dispatch rather than inside it: a driver that silently ignored an unknown name would
/// be the state this module exists to prevent, and a driver that checked on its own would duplicate
/// the same five lines.
///
/// # Errors
///
/// The set carries a name this driver does not accept. The error names the option, so the caller can
/// see which of several was wrong.
pub fn accept(options: &Options, accepts: &[&str]) -> Result<()> {
    for id in options.ids() {
        if !accepts.contains(&id) {
            return Err(
                Error::invalid(format!("this driver does not understand the option {id}"))
                    .at(format!("options.{id}")),
            );
        }
    }
    Ok(())
}

/// Which knob a report is about.
///
/// One vocabulary for warnings and errors, so "the output was adjusted" and "the tools were dropped"
/// point at the same coordinates.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "field", rename_all = "snake_case")]
pub enum Field {
    /// The model reference.
    Model,
    /// The conversation sent.
    Messages,
    /// The per-call instructions.
    Instructions,
    /// What to produce.
    Output,
    /// The tool set offered.
    Tools,
    /// The output token ceiling.
    MaxOutputTokens,
    /// One driver's options.
    Extension {
        /// Which one, as [`ProviderOptions::ID`].
        id: String,
    },
}

/// A requested field the driver could not honour **in full**.
///
/// Informational: the response is still usable. A field that could not be honoured *at all* is an
/// error, not a warning, because otherwise "degraded" becomes a bucket that hides refusals.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Warning {
    /// Which knob was adjusted.
    pub field: Field,
    /// A stable machine label, such as `"quantized"` or `"not_supported"`.
    pub code: String,
    /// The explanation a human reads.
    pub message: String,
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[derive(Debug, Clone, PartialEq)]
    struct Text {
        temperature: f32,
    }

    impl ProviderOptions for Text {
        const ID: &'static str = "test/text";
    }

    #[derive(Debug, Clone, PartialEq)]
    struct Image {
        size: u32,
    }

    impl ProviderOptions for Image {
        const ID: &'static str = "test/image";
    }

    #[test]
    fn one_type_is_found_by_its_own_type() {
        let mut options = Options::new();
        options.insert(Text { temperature: 0.2 });

        assert_eq!(options.get::<Text>(), Some(&Text { temperature: 0.2 }));
        assert!(
            options.get::<Image>().is_none(),
            "a text call carries no image options"
        );
    }

    #[test]
    fn two_operations_of_one_driver_keep_separate_options() {
        // The case a single struct per vendor would get wrong: `size` on a text call.
        let mut options = Options::new();
        options.insert(Text { temperature: 0.0 });
        options.insert(Image { size: 1024 });
        assert_eq!(
            options.ids().collect::<Vec<_>>(),
            vec!["test/image", "test/text"]
        );
        assert_eq!(options.len(), 2);
    }

    #[test]
    fn inserting_the_same_name_twice_replaces_it() {
        let mut options = Options::new();
        options.insert(Text { temperature: 0.9 });
        options.insert(Text { temperature: 0.1 });
        assert_eq!(options.len(), 1);
        assert_eq!(options.get::<Text>().unwrap().temperature, 0.1);
    }

    #[test]
    fn taking_the_options_leaves_the_set_empty() {
        let mut options = Options::new();
        options.insert(Text { temperature: 0.5 });
        assert_eq!(options.take::<Text>(), Some(Text { temperature: 0.5 }));
        assert!(options.is_empty());
        assert!(options.take::<Text>().is_none());
    }

    #[test]
    fn a_driver_refuses_a_name_it_does_not_accept() {
        let mut options = Options::new();
        options.insert(Text { temperature: 0.2 });
        accept(&options, &["test/text"]).unwrap();

        options.insert(Image { size: 512 });
        let error = accept(&options, &["test/text"]).unwrap_err();
        assert_eq!(error.kind, crate::ErrorKind::Invalid);
        assert_eq!(error.field.as_deref(), Some("options.test/image"));
    }

    #[test]
    fn an_empty_set_is_accepted_by_any_driver() {
        accept(&Options::new(), &[]).unwrap();
    }

    #[test]
    fn options_survive_a_clone_because_a_request_is_cloned_for_a_retry() {
        let mut options = Options::new();
        options.insert(Text { temperature: 0.3 });
        let copy = options.clone();
        assert_eq!(copy.get::<Text>(), Some(&Text { temperature: 0.3 }));
    }

    #[test]
    fn the_debug_form_names_the_options_without_printing_values() {
        let mut options = Options::new();
        options.insert(Text { temperature: 0.2 });
        let text = format!("{options:?}");
        assert!(text.contains("test/text"), "{text}");
        assert!(!text.contains("0.2"), "{text}");
    }
}
