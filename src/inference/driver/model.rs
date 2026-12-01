//! The model-reference rules every vendor driver shares.
//!
//! A vendor label and a model name are all these helpers know: model lists, capabilities and wire
//! fields belong to the vendor that publishes them.

use crate::error::{Error, Result};
use crate::inference::{ModelId, ModelRef};

/// The model a call resolves to, refusing a name this driver cannot route.
///
/// A request that names no model uses the configured default. The vendor half of a `ModelRef` is
/// what says this driver was meant at all, so a request naming another vendor is refused at `model`.
pub(crate) fn resolve_model(
    model: Option<&ModelRef>,
    vendor: &str,
    default_model: Option<&ModelId>,
) -> Result<ModelRef> {
    let model = match model {
        Some(model) => model.clone(),
        None => {
            let id = default_model.ok_or_else(|| {
                Error::invalid("the request names no model, and this driver has no default")
                    .at("model")
            })?;
            answering_model(vendor, id.as_str())?
        }
    };
    if model.vendor() != vendor {
        // The route is wrong, and the answer is a local coordinate rather than the 404 the server
        // would eventually give for a model it has never heard of.
        return Err(Error::invalid(format!(
            "this driver answers to {vendor:?}, and the request names {model}"
        ))
        .at("model"));
    }
    Ok(model)
}

/// The reference a provider's own model name becomes, without losing a slash inside it.
///
/// A model id may contain a separator — `meta-llama/Llama-3.3-70B-Instruct` is a real one — so
/// re-parsing that name as a formatted reference would read its first half as the vendor. This
/// builds the two halves separately, which is why a response model is never round-tripped through a
/// formatted reference.
pub(crate) fn answering_model(vendor: &str, name: &str) -> Result<ModelRef> {
    let id = ModelId::new(name)?;
    ModelRef::new(format!("{vendor}/{}", id.as_str()))
}

#[cfg(test)]
mod tests {
    #![expect(
        clippy::unwrap_used,
        reason = "a test asserts, so a panic is how it reports the failure"
    )]

    use super::*;

    #[test]
    fn an_answering_model_name_with_a_slash_is_not_a_vendor_change() {
        // Providers publish ids with separators in them. Joining `vendor/name` and parsing it back
        // would take the first half as the vendor, and a wrong vendor is a wrong bill.
        let model = answering_model("openai", "meta-llama/Llama-3.3-70B-Instruct").unwrap();
        assert_eq!(model.vendor(), "openai");
        assert_eq!(model.name(), "meta-llama/Llama-3.3-70B-Instruct");
        assert_eq!(model.as_str(), "openai/meta-llama/Llama-3.3-70B-Instruct");
    }

    #[test]
    fn a_model_from_another_vendor_is_refused_at_the_model() {
        let requested = ModelRef::new("anthropic/claude-sonnet-4-5").unwrap();
        let error = resolve_model(Some(&requested), "openai", None).unwrap_err();
        assert_eq!(error.kind, crate::ErrorKind::Invalid);
        assert_eq!(error.field.as_deref(), Some("model"));
        assert!(error.message.contains("\"openai\""), "{error:?}");
    }
}
