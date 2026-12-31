//! What a caller names an object by, turned into its ADT URI.
//!
//! A URI is used as given, a source suffix dropped. `TYPE:NAME` is built from
//! the type's collection where it has one. A bare name, or a type whose URI
//! the name alone does not give (a function module's group), is looked up by
//! SAP's repository search. The search leaves out a function group's
//! includes, so an include it does not find is looked for in the group its
//! name gives.

use thiserror::Error;

use super::{
    adt_object_uri::{ADT_ROOT, SOURCE_SUFFIX},
    client::SapClient,
    function_group::group_include_uri,
    object_search::{ObjectSearchError, find_by_name},
    repository_kind::{RepositoryKind, RepositoryKindParseError},
};
use crate::reportable_error::{Report, ReportableError};
use crate::suggested_command;

#[derive(Debug, Error)]
pub enum ObjectAddressError {
    #[error(transparent)]
    Spec(#[from] ObjectSpecError),
    #[error(transparent)]
    Type(#[from] RepositoryKindParseError),
    #[error("could not look up {address}: {source}")]
    Search {
        address: String,
        #[source]
        source: ObjectSearchError,
    },
    #[error("no object is named {address}")]
    NotFound {
        address: String,
        name: String,
        kind: Option<RepositoryKind>,
    },
    #[error("{name} names {} objects: {}", candidates.len(), candidates.join(", "))]
    Ambiguous {
        name: String,
        candidates: Vec<String>,
    },
}

impl ReportableError for ObjectAddressError {
    fn report(&self) -> Report {
        match self {
            Self::Spec(error) => error.report(),
            Self::Type(error) => error.report(),
            Self::Search { source, .. } => source.report(),
            Self::NotFound { name, kind, .. } => Report::new("object_not_found")
                .with_hint("Check the name, or search for it.")
                .with_command(kind.map_or_else(
                    || suggested_command::object_search_any(name),
                    |kind| suggested_command::object_search(kind.as_str(), name),
                )),
            Self::Ambiguous { .. } => {
                Report::new("object_name_ambiguous").with_hint("Pass one of them as TYPE:NAME.")
            }
        }
    }
}

/// The ADT URI of an object named by its URI, `TYPE:NAME`, or name.
///
/// # Errors
///
/// Returns [`ObjectAddressError`] for an unknown type, a failed search, or a
/// name that matches no object or several.
pub async fn object_uri(sap: &SapClient, address: &str) -> Result<String, ObjectAddressError> {
    let address = address.trim();
    if address.starts_with(ADT_ROOT) {
        let uri = address.trim_end_matches('/');
        return Ok(uri.strip_suffix(SOURCE_SUFFIX).unwrap_or(uri).to_owned());
    }
    let (kind, name) = if address.contains(':') {
        let (kind, name) = parse_object_spec(address)?;
        let kind = RepositoryKind::parse(&kind)?;
        if let Some(uri) = kind.object_uri(&name) {
            return Ok(uri);
        }
        (Some(kind), name)
    } else {
        (None, address.to_owned())
    };
    let name = name.as_str();
    let hits =
        find_by_name(sap, name, kind)
            .await
            .map_err(|source| ObjectAddressError::Search {
                address: address.to_owned(),
                source,
            })?;
    match hits.as_slice() {
        [] if kind.is_none_or(|kind| kind == RepositoryKind::Incl) => group_include(sap, name)
            .await
            .ok_or_else(|| ObjectAddressError::NotFound {
                address: address.to_owned(),
                name: name.to_ascii_uppercase(),
                kind,
            }),
        [] => Err(ObjectAddressError::NotFound {
            address: address.to_owned(),
            name: name.to_ascii_uppercase(),
            kind,
        }),
        [(_, uri)] => Ok(uri.clone()),
        many => Err(ObjectAddressError::Ambiguous {
            name: name.to_ascii_uppercase(),
            candidates: many
                .iter()
                .map(|(kind, _)| format!("{}:{}", kind.as_str(), name.to_ascii_uppercase()))
                .collect(),
        }),
    }
}

/// The URI of the function group include `name`, where the group its name
/// gives has one by that name.
async fn group_include(sap: &SapClient, name: &str) -> Option<String> {
    let uri = group_include_uri(name)?;
    sap.get_text(&uri).await.ok().map(|_| uri)
}

/// Splits `TYPE:NAME` at the first colon. A namespaced name keeps its slashes.
///
/// # Errors
///
/// Returns [`ObjectSpecError`] when either side of the colon is empty.
pub fn parse_object_spec(spec: &str) -> Result<(String, String), ObjectSpecError> {
    match spec.split_once(':') {
        Some((object_type, name)) if !object_type.trim().is_empty() && !name.trim().is_empty() => {
            Ok((object_type.trim().to_owned(), name.trim().to_owned()))
        }
        _ => Err(ObjectSpecError(spec.to_owned())),
    }
}

#[derive(Debug, thiserror::Error)]
#[error("'{0}' is not TYPE:NAME")]
pub struct ObjectSpecError(pub String);

impl ReportableError for ObjectSpecError {
    fn report(&self) -> Report {
        Report::new("invalid_object_spec")
            .with_hint("Write the object as its type, a colon, and its name, with no spaces, such as DDLS:ZRAP_R_TRAVEL.")
    }
}

#[cfg(test)]
mod tests {
    use super::{ReportableError, parse_object_spec};

    #[test]
    fn a_namespaced_name_keeps_its_slashes() {
        assert_eq!(
            parse_object_spec("DDLS:/ACME/CHILD").unwrap(),
            ("DDLS".to_owned(), "/ACME/CHILD".to_owned())
        );
    }

    #[test]
    fn a_malformed_object_says_how_to_write_it() {
        for bad in ["ZSAMPLE_PARENT", "DDLS:", ":ZSAMPLE", "DDLS ZSAMPLE"] {
            let error = parse_object_spec(bad).unwrap_err();
            assert_eq!(error.code(), "invalid_object_spec", "{bad}");
            let hint = error.hint().unwrap();
            assert!(hint.contains("DDLS:ZRAP_R_TRAVEL"), "{hint}");
        }
    }
}
