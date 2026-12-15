//! Creation of empty editable ADT objects.
//!
//! Creation deliberately produces a *shell* and nothing else: the object is
//! registered in its package, left inactive, and its source is filled in
//! afterwards by `fractal edit set`. That keeps this workflow small, keeps
//! source writing in the one place that already guards it with a lock and a
//! read-back, and preserves the save-only discipline — creating an object
//! never activates it.
//!
//! Each object family needs its own payload, media type, and collection, so a
//! new type is unverified until a real create has been observed for it:
//! pinning a payload in a test proves what Fractal sends, never what SAP
//! accepts. This codebase has been bitten by an assumption baked into its own
//! fixtures before — see the package `nodestructure` field encoding.

use super::package_authorization::{PackageAuthorizationError, authorize_known_package};
use crate::config::EditPolicy;
use reqwest::header::{HeaderMap, HeaderValue};
use thiserror::Error;

use super::{
    adt_object_identity::AdtObjectIdentity,
    client::{SapClient, SapClientError},
    editable_source::{
        AdtEditTargetValidationError, EditableAdtObjectType, EditableAdtSourceIdentity,
        validate_adt_edit_target,
    },
    metadata_object::MetadataObjectWriteError,
};
use crate::{
    reportable_error::{ReportableError, sap_http_status},
    suggested_command,
};

/// One object to create, with the metadata SAP requires at creation time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdtObjectCreationRequest {
    pub object_type: EditableAdtObjectType,
    pub name: String,
    pub package: String,
    pub description: String,
    pub transport: Option<String>,
}

/// The shell SAP created, confirmed to exist by a read-back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdtObjectCreationResult {
    pub identity: AdtObjectIdentity,
    pub package: String,
    pub description: String,
    pub transport: Option<String>,
    /// A write after the create left its lock behind; see
    /// `still_locked_warning`.
    pub still_locked: bool,
}

/// A failure while creating an editable ADT object.
#[derive(Debug, Error)]
pub enum AdtObjectCreationError {
    #[error(transparent)]
    Validation(#[from] AdtEditTargetValidationError),
    #[error(transparent)]
    PackageNotAllowed(#[from] PackageAuthorizationError),
    #[error("invalid package name '{0}'")]
    InvalidPackage(String),
    #[error("a new object needs a non-blank description")]
    BlankDescription,
    /// A media type that cannot be sent as a header at all, which would be a
    /// mistake in this crate rather than anything SAP said.
    #[error("'{0}' is not a usable media type")]
    UnusableMediaType(String),
    #[error("a service binding needs a service definition and a binding type")]
    MissingBindingDetails,
    #[error("only a service binding takes a service definition and a binding type")]
    UnexpectedBindingDetails,
    #[error("the ADT object-creation request failed: {source}")]
    CreateRequest {
        identity: Box<AdtObjectIdentity>,
        #[source]
        source: SapClientError,
    },
    /// The name is taken. Separated from a general failure because retrying
    /// cannot help and the remedy is a different command.
    #[error("{} {} already exists", identity.object_type.as_str(), identity.name)]
    AlreadyExists {
        identity: Box<AdtObjectIdentity>,
        #[source]
        source: SapClientError,
    },
    #[error(
        "SAP accepted the creation request, but the new object could not be read back: {source}"
    )]
    Verification {
        identity: Box<AdtObjectIdentity>,
        #[source]
        source: SapClientError,
    },
    /// The object exists, but writing its description into it failed.
    #[error("{} {} was created, but its description could not be stored: {source}", identity.object_type.as_str(), identity.name)]
    DescriptionNotStored {
        identity: Box<AdtObjectIdentity>,
        #[source]
        source: Box<MetadataObjectWriteError>,
    },
}

impl ReportableError for AdtObjectCreationError {
    fn code(&self) -> &'static str {
        match self {
            Self::Validation(error) => error.code(),
            Self::PackageNotAllowed(error) => error.code(),
            Self::InvalidPackage(_) => "invalid_package_name",
            Self::BlankDescription => "blank_object_description",
            Self::UnusableMediaType(_) => "unusable_media_type",
            Self::MissingBindingDetails => "missing_binding_details",
            Self::UnexpectedBindingDetails => "unexpected_binding_details",
            Self::CreateRequest { .. } => "edit_create_request_failed",
            Self::AlreadyExists { .. } => "edit_create_object_exists",
            Self::Verification { .. } => "edit_create_verification_failed",
            Self::DescriptionNotStored { .. } => "edit_create_description_not_stored",
        }
    }

    fn status(&self) -> Option<u16> {
        sap_http_status(match self {
            Self::CreateRequest { source, .. }
            | Self::AlreadyExists { source, .. }
            | Self::Verification { source, .. } => Some(source),
            Self::DescriptionNotStored { source, .. } => return source.status(),
            _ => None,
        })
    }

    fn hint(&self) -> Option<String> {
        Some(match self {
            Self::Validation(error) => return error.hint(),
            Self::PackageNotAllowed(error) => return error.hint(),
            Self::InvalidPackage(_) => {
                "Use an existing package name containing letters, digits, underscore, or slash, or $TMP for local objects."
                    .to_owned()
            }
            Self::BlankDescription => {
                "Pass --description with a short summary; SAP stores it as the object's text."
                    .to_owned()
            }
            Self::UnusableMediaType(_) => {
                "This is a defect in Fractal's object-type table, not something SAP reported."
                    .to_owned()
            }
            Self::MissingBindingDetails => {
                "Pass --service-definition and --binding-type. A binding exists to expose one service definition over one protocol, and SAP refuses to create it without both."
                    .to_owned()
            }
            Self::UnexpectedBindingDetails => {
                "Drop --service-definition and --binding-type, or create a SRVB instead; no other object type has them."
                    .to_owned()
            }
            Self::CreateRequest { source, .. } => format!(
                "The object was not created. If it already exists, use `fractal edit set` instead. {}",
                source.hint().unwrap_or_default()
            ),
            // Deliberately no "retry" advice: the name is taken, and it will
            // still be taken next time.
            Self::AlreadyExists { .. } => {
                "The name is already in use, so creating it again cannot succeed. Use `fractal edit set` to change the existing object, or `fractal delete` to remove it first."
                    .to_owned()
            }
            Self::Verification { identity, .. } => format!(
                "SAP reported success but the object could not be read back; inspect it before retrying, because a second create would fail if the first one landed. Run `{}`.",
                suggested_command::object_xml(&identity.object_uri)
            ),
            Self::DescriptionNotStored { source, .. } => format!(
                "The object exists, so do not create it again. Read it with `object xml`, add adtcore:description=\"...\" to the root element, and write it with `fractal edit set-xml`. {}",
                source.hint().unwrap_or_default()
            ),
        })
    }

    fn suggested_command(&self) -> Option<String> {
        match self {
            Self::PackageNotAllowed(error) => error.suggested_command(),
            // A create that failed may mean the object already exists.
            Self::CreateRequest { identity, .. } => Some(suggested_command::object_search(
                identity.object_type.as_str(),
                &identity.name,
            )),
            // It definitely exists, so point at the object itself rather than
            // at a search for it.
            Self::AlreadyExists { identity, .. } => Some(suggested_command::edit_read(
                identity.object_type.as_str(),
                &identity.name,
                None,
                "active",
            )),
            Self::Verification { identity, .. } | Self::DescriptionNotStored { identity, .. } => {
                Some(suggested_command::object_xml(&identity.object_uri))
            }
            _ => None,
        }
    }
}

/// Whether SAP's refusal says the name is already taken.
///
/// There is no machine-readable marker for this, so the message is matched.
/// Neither the status nor any single phrase is usable — each object family's
/// handler answers differently. Observed on a live system:
///
/// | type | status | message |
/// |---|---|---|
/// | program | 500 | `A program or include already exists with the name X` |
/// | class | 400 | `Resource CLASS X does already exist.` |
/// | data definition | 400 | `Resource Data Definition X does already exist.` |
///
/// "already exist" is the substring common to all three, which also covers
/// both "already exists" and "does already exist". Matching more narrowly
/// would classify only the family it was written against.
fn reports_an_existing_object(error: &SapClientError) -> bool {
    matches!(
        error,
        SapClientError::Http { message, .. }
            if message.to_ascii_lowercase().contains("already exist")
    )
}

/// Creates an empty editable object and confirms that it exists.
///
/// The object is left inactive and without caller-supplied source: fill it with
/// `fractal edit set`, then activate it explicitly. HTTP success is not trusted
/// on its own — the object's metadata is read back before this reports success,
/// matching every other mutating workflow in this crate.
///
/// # Errors
///
/// Returns [`AdtObjectCreationError`] for identity, namespace, transport,
/// package, or description validation, an unsupported object type, a failed
/// creation request, or a failed read-back.
pub async fn create_adt_object(
    sap: &mut SapClient,
    policy: &EditPolicy,
    request: &AdtObjectCreationRequest,
) -> Result<AdtObjectCreationResult, AdtObjectCreationError> {
    let target = validate_adt_edit_target(
        request.object_type,
        &request.name,
        policy,
        request.transport.as_deref(),
    )?;
    let identity = target.identity;
    let transport = target.transport;
    let package = validate_package_name(&request.package)?;
    let description = request.description.trim();
    if description.is_empty() {
        return Err(AdtObjectCreationError::BlankDescription);
    }

    let (media_type, body) = creation_payload(&identity, &package, description);
    let collection_path = identity.object_type.collection_path();

    create_validated_adt_object(
        sap,
        policy,
        identity.into(),
        AdtObjectCreatePayload {
            collection_path,
            media_type,
            body: &body,
        },
        &package,
        description,
        transport,
    )
    .await
}

/// What SAP needs in order to create one object, once its identity is settled.
///
/// Every field here is family-specific, which is exactly why it is a parameter:
/// each object family has its own collection, media type and XML envelope, and
/// nothing else about creating differs between them.
pub struct AdtObjectCreatePayload<'a> {
    pub collection_path: &'a str,
    pub media_type: &'a str,
    pub body: &'a str,
}

/// Creates an object from a settled identity and payload, and proves it exists.
///
/// This is the shared half of creating: POST, classify a refusal, then read the
/// object back, because HTTP success is not proof. Families differ only in
/// validation and payload, so those stay with them and this is written once.
///
/// # Errors
///
/// Returns [`AdtObjectCreationError`] when SAP refuses the request — separating
/// a taken name from any other refusal — or when the new object cannot be read
/// back afterwards.
pub async fn create_validated_adt_object(
    sap: &mut SapClient,
    policy: &EditPolicy,
    identity: AdtObjectIdentity,
    payload: AdtObjectCreatePayload<'_>,
    package: &str,
    description: &str,
    transport: Option<String>,
) -> Result<AdtObjectCreationResult, AdtObjectCreationError> {
    authorize_known_package(policy, &identity.name, package)?;

    let mut headers = HeaderMap::new();
    headers.insert(
        "Content-Type",
        HeaderValue::from_str(payload.media_type).map_err(|_| {
            AdtObjectCreationError::UnusableMediaType(payload.media_type.to_owned())
        })?,
    );

    let mut query = Vec::new();
    if let Some(transport) = &transport {
        query.push(("corrNr", transport.as_str()));
    }
    sap.post_text(payload.collection_path, &query, Some(payload.body), headers)
        .await
        .map_err(|source| {
            let identity = Box::new(identity.clone());
            if reports_an_existing_object(&source) {
                AdtObjectCreationError::AlreadyExists { identity, source }
            } else {
                AdtObjectCreationError::CreateRequest { identity, source }
            }
        })?;

    // HTTP success is not proof. Read the object's metadata back before
    // reporting that it exists.
    sap.get_text(&identity.object_uri).await.map_err(|source| {
        AdtObjectCreationError::Verification {
            identity: Box::new(identity.clone()),
            source,
        }
    })?;

    Ok(AdtObjectCreationResult {
        identity,
        package: package.to_owned(),
        description: description.to_owned(),
        transport,
        still_locked: false,
    })
}

/// The media type and request body SAP expects for this object type.
///
/// Each object family has its own ADT collection, media type, and root
/// element; there is no generic create endpoint. The match is deliberately
/// exhaustive: a new editable type fails to compile here until someone decides
/// what its payload is.
/// The creation envelope most source-based families share.
///
/// Seven of them differ only in the root element and its namespace: a table, a
/// structure and a behavior definition are all `blue:blueSource`, while DDL,
/// service definition, metadata extension and access control each have their
/// own `<x>:<x>Source` root. The attributes are identical throughout, so they
/// are written once.
///
/// `element` is the qualified root name, such as `ddl:ddlSource`; its prefix is
/// what `namespace` is bound to. `extra_attributes` carries whatever a family
/// demands beyond the common set, already formatted with a leading space — only
/// a service definition needs any.
fn source_object_payload(
    element: &str,
    namespace: &str,
    name: &str,
    package: &str,
    description: &str,
    object_code: &str,
    extra_attributes: &str,
) -> String {
    let prefix = element.split(':').next().unwrap_or(element);
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><{element} xmlns:{prefix}=\"{namespace}\" xmlns:adtcore=\"http://www.sap.com/adt/core\"{extra_attributes} adtcore:description=\"{description}\" adtcore:name=\"{name}\" adtcore:type=\"{object_code}\"><adtcore:packageRef adtcore:name=\"{package}\"/></{element}>"
    )
}

/// The envelope a table, a structure and a behavior definition share.
fn blue_source_payload(name: &str, package: &str, description: &str, object_code: &str) -> String {
    source_object_payload(
        "blue:blueSource",
        "http://www.sap.com/wbobj/blue",
        name,
        package,
        description,
        object_code,
        "",
    )
}

fn creation_payload(
    identity: &EditableAdtSourceIdentity,
    package: &str,
    description: &str,
) -> (&'static str, String) {
    let description = xml_escape_attribute(description);
    // One spelling of each subtype code, shared with the search classifier.
    let object_code = identity.object_type.adt_object_type();
    let object_code = object_code.as_str();
    match identity.object_type {
        EditableAdtObjectType::Program => (
            "application/vnd.sap.adt.programs.programs.v2+xml",
            format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?><program:abapProgram xmlns:program=\"http://www.sap.com/adt/programs/programs\" xmlns:adtcore=\"http://www.sap.com/adt/core\" adtcore:description=\"{description}\" adtcore:name=\"{}\" adtcore:type=\"{object_code}\"><adtcore:packageRef adtcore:name=\"{package}\"/></program:abapProgram>",
                identity.name
            ),
        ),
        // A class shell is created public and final; ADT's own wizard defaults
        // the same way, and `edit set` replaces the whole source afterwards.
        EditableAdtObjectType::Class => (
            "application/vnd.sap.adt.oo.classes.v2+xml",
            format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?><class:abapClass xmlns:class=\"http://www.sap.com/adt/oo/classes\" xmlns:adtcore=\"http://www.sap.com/adt/core\" adtcore:description=\"{description}\" adtcore:name=\"{}\" adtcore:type=\"{object_code}\" class:final=\"true\" class:visibility=\"public\"><adtcore:packageRef adtcore:name=\"{package}\"/></class:abapClass>",
                identity.name
            ),
        ),
        EditableAdtObjectType::Interface => (
            "application/vnd.sap.adt.oo.interfaces.v2+xml",
            format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?><intf:abapInterface xmlns:intf=\"http://www.sap.com/adt/oo/interfaces\" xmlns:adtcore=\"http://www.sap.com/adt/core\" adtcore:description=\"{description}\" adtcore:name=\"{}\" adtcore:type=\"{object_code}\"><adtcore:packageRef adtcore:name=\"{package}\"/></intf:abapInterface>",
                identity.name
            ),
        ),
        EditableAdtObjectType::DdlSource => (
            "application/vnd.sap.adt.ddlSource+xml",
            source_object_payload(
                "ddl:ddlSource",
                "http://www.sap.com/adt/ddic/ddlsources",
                &identity.name,
                package,
                &description,
                object_code,
                "",
            ),
        ),
        // A table is not an `adtcore` object like the others: its root element
        // is the generic workbench-object wrapper, which is what a live table's
        // own metadata returns.
        // A table and a structure are the same envelope with different subtype
        // codes — SAP models a structure as a TABL/DS — so only the collection
        // and media type distinguish them.
        EditableAdtObjectType::Table => (
            "application/vnd.sap.adt.tables.v2+xml",
            blue_source_payload(&identity.name, package, &description, object_code),
        ),
        EditableAdtObjectType::Structure => (
            "application/vnd.sap.adt.structures.v2+xml",
            blue_source_payload(&identity.name, package, &description, object_code),
        ),
        // A behavior definition is `blue:blueSource` as well, despite living
        // under a wholly different collection.
        EditableAdtObjectType::BehaviorDefinition => (
            "application/vnd.sap.adt.blues.v1+xml",
            blue_source_payload(&identity.name, package, &description, object_code),
        ),
        EditableAdtObjectType::ServiceDefinition => (
            "application/vnd.sap.adt.ddic.srvd.v1+xml",
            source_object_payload(
                "srvd:srvdSource",
                "http://www.sap.com/adt/ddic/srvdsources",
                &identity.name,
                package,
                &description,
                object_code,
                // Required: SAP refuses a service definition with
                // "Service Definition type '' does not exist". `S` is a
                // definition, `X` an extension; only `S` is exposed for now,
                // and SAP lists both at /ddic/srvd/sourceTypes.
                " srvd:srvdSourceType=\"S\"",
            ),
        ),
        EditableAdtObjectType::MetadataExtension => (
            "application/vnd.sap.adt.ddic.ddlx.v1+xml",
            source_object_payload(
                "ddlx:ddlxSource",
                "http://www.sap.com/adt/ddic/ddlxsources",
                &identity.name,
                package,
                &description,
                object_code,
                "",
            ),
        ),
        EditableAdtObjectType::AccessControl => (
            "application/vnd.sap.adt.dclSource+xml",
            source_object_payload(
                "dcl:dclSource",
                "http://www.sap.com/adt/acm/dclsources",
                &identity.name,
                package,
                &description,
                object_code,
                "",
            ),
        ),
    }
}

/// Accepts an ABAP package name, including `$TMP` and slash namespaces.
pub(super) fn validate_package_name(package: &str) -> Result<String, AdtObjectCreationError> {
    let trimmed = package.trim();
    let valid = !trimmed.is_empty()
        && trimmed.chars().all(|character| {
            character.is_ascii_alphanumeric()
                || character == '_'
                || character == '/'
                || character == '$'
        });
    if valid {
        Ok(trimmed.to_ascii_uppercase())
    } else {
        Err(AdtObjectCreationError::InvalidPackage(package.to_owned()))
    }
}

fn xml_escape_attribute(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sap::editable_source::editable_source_identity;

    fn identity(object_type: EditableAdtObjectType, name: &str) -> EditableAdtSourceIdentity {
        editable_source_identity(object_type, name).unwrap()
    }

    #[test]
    fn builds_the_program_creation_payload() {
        let (media_type, body) = creation_payload(
            &identity(EditableAdtObjectType::Program, "zsample"),
            "ZPKG",
            "Sample report",
        );

        assert_eq!(
            media_type,
            "application/vnd.sap.adt.programs.programs.v2+xml"
        );
        assert!(body.contains("adtcore:name=\"ZSAMPLE\""));
        assert!(body.contains("adtcore:type=\"PROG/P\""));
        assert!(body.contains("adtcore:description=\"Sample report\""));
        assert!(body.contains("<adtcore:packageRef adtcore:name=\"ZPKG\"/>"));
    }

    fn http_failure(status: u16, message: &str) -> SapClientError {
        SapClientError::Http {
            kind: crate::sap::client::SapHttpErrorKind::Other,
            status: reqwest::StatusCode::from_u16(status).unwrap(),
            url: "https://example.test/sap/bc/adt/programs/programs".to_owned(),
            message: message.to_owned(),
        }
    }

    #[test]
    fn recognises_every_wording_a_live_system_uses_for_a_taken_name() {
        assert!(reports_an_existing_object(&http_failure(
            500,
            "A program or include already exists with the name ZSAMPLE"
        )));
        assert!(reports_an_existing_object(&http_failure(
            400,
            "Resource CLASS ZCL_SAMPLE does already exist."
        )));
        assert!(reports_an_existing_object(&http_failure(
            400,
            "Resource Data Definition ZSAMPLE_V does already exist."
        )));
    }

    #[test]
    fn does_not_claim_an_unrelated_refusal_means_the_name_is_taken() {
        // Misclassifying here tells the caller to stop and edit an object that
        // may not exist, and suppresses the retry advice that would have
        // helped.
        assert!(!reports_an_existing_object(&http_failure(
            403,
            "Not authorized to create objects in package ZPKG"
        )));
        assert!(!reports_an_existing_object(&http_failure(
            422,
            "Select a shorter name"
        )));
        assert!(!reports_an_existing_object(&SapClientError::Network {
            url: "https://example.test".to_owned(),
            message: "connection refused".to_owned(),
        }));
    }

    #[test]
    fn builds_the_class_creation_payload() {
        let (media_type, body) = creation_payload(
            &identity(EditableAdtObjectType::Class, "zcl_sample"),
            "ZPKG",
            "Sample class",
        );

        assert_eq!(media_type, "application/vnd.sap.adt.oo.classes.v2+xml");
        assert!(body.contains("adtcore:name=\"ZCL_SAMPLE\""));
        assert!(body.contains("adtcore:type=\"CLAS/OC\""));
        assert!(body.contains("class:visibility=\"public\""));
        assert!(body.contains("<adtcore:packageRef adtcore:name=\"ZPKG\"/>"));
    }

    #[test]
    fn builds_the_interface_creation_payload() {
        let (media_type, body) = creation_payload(
            &identity(EditableAdtObjectType::Interface, "zif_sample"),
            "ZPKG",
            "Sample interface",
        );

        assert_eq!(media_type, "application/vnd.sap.adt.oo.interfaces.v2+xml");
        assert!(body.contains("adtcore:name=\"ZIF_SAMPLE\""));
        assert!(body.contains("adtcore:type=\"INTF/OI\""));
        assert!(body.contains("<adtcore:packageRef adtcore:name=\"ZPKG\"/>"));
    }

    #[test]
    fn builds_the_ddl_source_creation_payload() {
        let (media_type, body) = creation_payload(
            &identity(EditableAdtObjectType::DdlSource, "zddl_sample"),
            "ZPKG",
            "Sample CDS view",
        );

        assert_eq!(media_type, "application/vnd.sap.adt.ddlSource+xml");
        assert!(body.contains("adtcore:name=\"ZDDL_SAMPLE\""));
        assert!(body.contains("adtcore:type=\"DDLS/DF\""));
    }

    #[test]
    fn escapes_a_description_that_would_break_the_payload() {
        let (_, body) = creation_payload(
            &identity(EditableAdtObjectType::Program, "zsample"),
            "ZPKG",
            r#"Reads "A" & <B>"#,
        );

        assert!(body.contains("adtcore:description=\"Reads &quot;A&quot; &amp; &lt;B&gt;\""));
    }

    #[test]
    fn builds_the_table_creation_payload() {
        let (media_type, body) = creation_payload(
            &identity(EditableAdtObjectType::Table, "ztable"),
            "ZPKG",
            "Sample table",
        );

        assert_eq!(media_type, "application/vnd.sap.adt.tables.v2+xml");
        assert!(body.contains("adtcore:name=\"ZTABLE\""));
        assert!(body.contains("adtcore:type=\"TABL/DT\""));
        assert!(body.contains("xmlns:blue=\"http://www.sap.com/wbobj/blue\""));
    }

    #[test]
    fn builds_the_structure_creation_payload() {
        // A structure shares the table's envelope but is a different subtype in
        // a different collection: sending TABL/DT here would register it as a
        // transparent table.
        let (media_type, body) = creation_payload(
            &identity(EditableAdtObjectType::Structure, "zstructure"),
            "ZPKG",
            "Sample structure",
        );

        assert_eq!(media_type, "application/vnd.sap.adt.structures.v2+xml");
        assert!(body.contains("adtcore:name=\"ZSTRUCTURE\""));
        assert!(body.contains("adtcore:type=\"TABL/DS\""));
        assert!(body.contains("xmlns:blue=\"http://www.sap.com/wbobj/blue\""));
    }

    #[test]
    fn a_structure_and_a_table_differ_only_where_sap_says_they_do() {
        let (table_type, table_body) = creation_payload(
            &identity(EditableAdtObjectType::Table, "zsample"),
            "ZPKG",
            "S",
        );
        let (structure_type, structure_body) = creation_payload(
            &identity(EditableAdtObjectType::Structure, "zsample"),
            "ZPKG",
            "S",
        );

        assert_ne!(table_type, structure_type);
        // Same envelope: the only difference in the body is the subtype code.
        assert_eq!(
            table_body.replace("TABL/DT", "TABL/XX"),
            structure_body.replace("TABL/DS", "TABL/XX")
        );
    }

    /// Each RAP family's envelope, all four read off live objects.
    ///
    /// The root element and namespace are not derivable from the type code —
    /// a behavior definition is `blue:blueSource` like a table, while the other
    /// three each have their own — so every one is pinned.
    #[test]
    fn builds_each_rap_creation_payload() {
        for (object_type, media_type, root, namespace, code) in [
            (
                EditableAdtObjectType::BehaviorDefinition,
                "application/vnd.sap.adt.blues.v1+xml",
                "<blue:blueSource",
                "http://www.sap.com/wbobj/blue",
                "BDEF/BDO",
            ),
            (
                EditableAdtObjectType::ServiceDefinition,
                "application/vnd.sap.adt.ddic.srvd.v1+xml",
                "<srvd:srvdSource",
                "http://www.sap.com/adt/ddic/srvdsources",
                "SRVD/SRV",
            ),
            (
                EditableAdtObjectType::MetadataExtension,
                "application/vnd.sap.adt.ddic.ddlx.v1+xml",
                "<ddlx:ddlxSource",
                "http://www.sap.com/adt/ddic/ddlxsources",
                "DDLX/EX",
            ),
            (
                EditableAdtObjectType::AccessControl,
                "application/vnd.sap.adt.dclSource+xml",
                "<dcl:dclSource",
                "http://www.sap.com/adt/acm/dclsources",
                "DCLS/DL",
            ),
        ] {
            let (actual_media_type, body) =
                creation_payload(&identity(object_type, "zsample"), "ZPKG", "Sample");

            assert_eq!(actual_media_type, media_type, "{}", object_type.as_str());
            assert!(body.contains(root), "{} root: {body}", object_type.as_str());
            assert!(
                body.contains(namespace),
                "{} namespace: {body}",
                object_type.as_str()
            );
            assert!(body.contains(&format!("adtcore:type=\"{code}\"")));
            assert!(body.contains("<adtcore:packageRef adtcore:name=\"ZPKG\"/>"));
        }
    }

    #[test]
    fn a_service_definition_carries_the_type_sap_demands() {
        // Without this SAP refuses the create outright, with
        // "Service Definition type '' does not exist".
        let (_, body) = creation_payload(
            &identity(EditableAdtObjectType::ServiceDefinition, "zsample"),
            "ZPKG",
            "Sample",
        );

        assert!(body.contains("srvd:srvdSourceType=\"S\""));
    }

    #[test]
    fn only_a_service_definition_carries_extra_attributes() {
        // The shared envelope must stay shared: an attribute leaking into the
        // others would be sent to families that never asked for it.
        for object_type in [
            EditableAdtObjectType::BehaviorDefinition,
            EditableAdtObjectType::MetadataExtension,
            EditableAdtObjectType::AccessControl,
            EditableAdtObjectType::DdlSource,
            EditableAdtObjectType::Table,
            EditableAdtObjectType::Structure,
        ] {
            let (_, body) = creation_payload(&identity(object_type, "zsample"), "ZPKG", "Sample");

            assert!(
                !body.contains("srvdSourceType"),
                "{} carried a service-definition attribute",
                object_type.as_str()
            );
        }
    }

    #[test]
    fn accepts_local_and_namespaced_packages() {
        assert_eq!(validate_package_name(" zpkg ").unwrap(), "ZPKG");
        assert_eq!(validate_package_name("$TMP").unwrap(), "$TMP");
        assert_eq!(validate_package_name("/acme/pkg").unwrap(), "/ACME/PKG");
    }

    #[test]
    fn rejects_a_package_name_that_could_alter_the_request() {
        for package in ["", "ZPKG ZOTHER", "ZPKG\"/>"] {
            let error = validate_package_name(package).unwrap_err();
            assert_eq!(error.code(), "invalid_package_name");
        }
    }
}
