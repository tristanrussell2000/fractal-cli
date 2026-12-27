//! Validation shared by every operation that takes an ADT object URI.
//!
//! The object operations reject the same malformed URI, so the check and its
//! stable code are defined once and wrapped by each operation's error rather
//! than restated per module.

use crate::reportable_error::{Report, ReportableError};
use thiserror::Error;

pub(super) const ADT_ROOT: &str = "/sap/bc/adt/";
pub(super) const SOURCE_SUFFIX: &str = "/source/main";

/// A caller-supplied ADT object URI that cannot be requested as given.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum AdtObjectUriError {
    #[error("invalid ADT object URI: {0}")]
    NotAnAdtUri(String),
}

impl ReportableError for AdtObjectUriError {
    fn report(&self) -> Report {
        match self {
            Self::NotAnAdtUri(_) => Report::new("invalid_adt_uri").with_hint(
                "Name the object by an ADT URI under /sap/bc/adt/, by TYPE:NAME, or by its name.",
            ),
        }
    }
}

/// Verifies that a URI addresses the ADT namespace.
///
/// # Errors
///
/// Returns [`AdtObjectUriError::NotAnAdtUri`] when the URI is outside
/// `/sap/bc/adt/`.
pub fn validate_adt_object_uri(uri: &str) -> Result<(), AdtObjectUriError> {
    if uri.starts_with(ADT_ROOT) {
        Ok(())
    } else {
        Err(AdtObjectUriError::NotAnAdtUri(uri.to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reportable_error::ReportableError;

    #[test]
    fn rejects_uris_outside_the_adt_namespace() {
        let error = validate_adt_object_uri("/sap/bc/rest/thing").unwrap_err();

        assert_eq!(error.code(), "invalid_adt_uri");
        assert!(error.hint().unwrap().contains("/sap/bc/adt/"));
    }

    #[test]
    fn accepts_a_plain_object_uri() {
        assert!(validate_adt_object_uri("/sap/bc/adt/oo/classes/zcl_x").is_ok());
    }
}
