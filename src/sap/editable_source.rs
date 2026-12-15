use crate::config::EditPolicy;
use std::string::FromUtf8Error;

use reqwest::header::HeaderMap;
use thiserror::Error;

use super::{
    adt_version::AdtVersion,
    class_include::ClassInclude,
    client::{SapClient, SapClientError},
    repository_kind::{AdtObjectType, RepositoryKind},
};
use crate::reportable_error::{Report, ReportableError, sap_http_status};
use crate::{pattern::glob_matches, source_change::source_sha256, suggested_command};

const SOURCE_SUFFIX: &str = "/source/main";

/// A source-based ADT object family supported by the safe-edit workflow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditableAdtObjectType {
    Class,
    Interface,
    Program,
    DdlSource,
    Table,
    Structure,
    BehaviorDefinition,
    ServiceDefinition,
    MetadataExtension,
    AccessControl,
}

impl EditableAdtObjectType {
    /// Parses a logical repository type such as `CLAS` or `DDLS`.
    ///
    /// # Errors
    ///
    /// Returns [`EditableAdtSourceTargetError::UnsupportedObjectType`] when the type does
    /// not have a source mapping in the initial safe-edit implementation.
    pub fn parse(value: &str) -> Result<Self, EditableAdtSourceTargetError> {
        let kind = RepositoryKind::parse(value.trim())
            .map_err(|_| EditableAdtSourceTargetError::UnsupportedObjectType(value.to_owned()))?;
        Self::try_from(kind)
    }

    #[must_use]
    pub const fn repository_kind(self) -> RepositoryKind {
        match self {
            Self::Class => RepositoryKind::Clas,
            Self::Interface => RepositoryKind::Intf,
            Self::Program => RepositoryKind::Prog,
            Self::DdlSource => RepositoryKind::Ddls,
            Self::Table => RepositoryKind::Tabl,
            Self::Structure => RepositoryKind::Stru,
            Self::BehaviorDefinition => RepositoryKind::Bdef,
            Self::ServiceDefinition => RepositoryKind::Srvd,
            Self::MetadataExtension => RepositoryKind::Ddlx,
            Self::AccessControl => RepositoryKind::Dcls,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        self.repository_kind().as_str()
    }

    /// SAP's own subtype code, which a creation payload has to carry.
    ///
    /// Spelled in [`AdtObjectType`] rather than here: the same codes are what
    /// search results are classified by, and two tables of them drift.
    #[must_use]
    pub const fn adt_object_type(self) -> AdtObjectType {
        match self {
            Self::Class => AdtObjectType::ClasOc,
            Self::Interface => AdtObjectType::IntfOi,
            Self::Program => AdtObjectType::ProgP,
            Self::DdlSource => AdtObjectType::DdlsDf,
            Self::Table => AdtObjectType::TablDt,
            // A structure is a TABL with a different subtype, not its own kind.
            Self::Structure => AdtObjectType::TablDs,
            Self::BehaviorDefinition => AdtObjectType::BdefBdo,
            Self::ServiceDefinition => AdtObjectType::SrvdSrv,
            Self::MetadataExtension => AdtObjectType::DdlxEx,
            Self::AccessControl => AdtObjectType::DclsDl,
        }
    }

    /// The ADT collection this object family lives under. Reading appends the
    /// object name; creation POSTs to the collection itself.
    #[must_use]
    pub const fn collection_path(self) -> &'static str {
        self.base_path()
    }

    const fn base_path(self) -> &'static str {
        match self {
            Self::Class => "/sap/bc/adt/oo/classes",
            Self::Interface => "/sap/bc/adt/oo/interfaces",
            Self::Program => "/sap/bc/adt/programs/programs",
            Self::DdlSource => "/sap/bc/adt/ddic/ddl/sources",
            Self::Table => "/sap/bc/adt/ddic/tables",
            Self::Structure => "/sap/bc/adt/ddic/structures",
            Self::BehaviorDefinition => "/sap/bc/adt/bo/behaviordefinitions",
            Self::ServiceDefinition => "/sap/bc/adt/ddic/srvd/sources",
            Self::MetadataExtension => "/sap/bc/adt/ddic/ddlx/sources",
            Self::AccessControl => "/sap/bc/adt/acm/dcl/sources",
        }
    }
}

impl TryFrom<RepositoryKind> for EditableAdtObjectType {
    type Error = EditableAdtSourceTargetError;

    fn try_from(kind: RepositoryKind) -> Result<Self, Self::Error> {
        match kind {
            RepositoryKind::Clas => Ok(Self::Class),
            RepositoryKind::Intf => Ok(Self::Interface),
            RepositoryKind::Prog => Ok(Self::Program),
            RepositoryKind::Ddls => Ok(Self::DdlSource),
            RepositoryKind::Tabl => Ok(Self::Table),
            RepositoryKind::Stru => Ok(Self::Structure),
            RepositoryKind::Bdef => Ok(Self::BehaviorDefinition),
            RepositoryKind::Srvd => Ok(Self::ServiceDefinition),
            RepositoryKind::Ddlx => Ok(Self::MetadataExtension),
            RepositoryKind::Dcls => Ok(Self::AccessControl),
            unsupported => Err(EditableAdtSourceTargetError::UnsupportedObjectType(
                unsupported.as_str().to_owned(),
            )),
        }
    }
}

/// Complete source and concurrency metadata returned by the edit-read boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdtSourceReadResult {
    pub identity: EditableAdtSourceIdentity,
    pub requested_version: AdtVersion,
    pub snapshot: AdtSourceSnapshot,
}

/// Exact source bytes and revision metadata observed at one workflow stage.
///
/// The three values always travel together — a hash is meaningless without the
/// bytes it was taken over — so mutation results report a snapshot per stage
/// (original, proposed, stored) rather than parallel `*_sha256`/`*_bytes`
/// fields. Command output still flattens them into its established field names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdtSourceSnapshot {
    pub source: String,
    pub sha256: String,
    pub bytes: usize,
}

impl AdtSourceSnapshot {
    #[must_use]
    pub const fn from_parts(source: String, sha256: String, bytes: usize) -> Self {
        Self {
            source,
            sha256,
            bytes,
        }
    }
}

/// The canonical identity of one editable ADT source object.
///
/// Every edit workflow resolves this before contacting SAP and every result
/// reports it, so the four fields are declared here once instead of being
/// re-declared on each result type. Command output flattens it back into the
/// same top-level JSON fields callers already receive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditableAdtSourceIdentity {
    pub object_type: EditableAdtObjectType,
    pub name: String,
    pub object_uri: String,
    pub source_uri: String,
    /// Which stream `source_uri` addresses: always set for a class, never for
    /// anything else.
    pub include: Option<ClassInclude>,
}

impl EditableAdtSourceIdentity {
    /// The `edit read` that shows this source at `version`.
    #[must_use]
    pub fn read_command(&self, version: AdtVersion) -> String {
        read_command(self.object_type.as_str(), &self.name, self.include, version)
    }

    /// A planner's refusal, with the read that shows what it was planned against.
    pub(super) fn read_current_source(&self, refused: Report) -> Report {
        let read = self.read_command(AdtVersion::Inactive);
        let hint = format!(
            "{} Run `{read}` to read the current source.",
            refused.hint.as_deref().unwrap_or_default()
        );
        refused.with_hint(hint).with_command(read)
    }

    /// A write that landed and then could not be read back.
    pub(super) fn reread_after_write(&self, unread: Report) -> Report {
        let read = self.read_command(AdtVersion::Inactive);
        unread
            .with_hint(format!("The write and unlock succeeded, but its stored result could not be verified; re-read the inactive source before making another change. Run `{read}`."))
            .with_command(read)
    }

    /// The same class, addressing one of its includes. Locking, the worklist
    /// and activation still go through the class; only the source moves.
    #[must_use]
    pub fn for_include(&self, include: ClassInclude) -> Self {
        debug_assert_eq!(self.object_type, EditableAdtObjectType::Class);
        Self {
            source_uri: include.source_uri(&self.object_uri),
            include: Some(include),
            ..self.clone()
        }
    }
}

/// The `edit read` that shows a source at `version`. A class's main include is
/// the default, so only another include is named.
#[must_use]
pub fn read_command(
    object_type: &str,
    name: &str,
    include: Option<ClassInclude>,
    version: AdtVersion,
) -> String {
    suggested_command::edit_read(
        object_type,
        name,
        include
            .filter(|include| *include != ClassInclude::Main)
            .map(ClassInclude::as_str),
        version.as_str(),
    )
}

/// A syntactically valid source object type and name.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum EditableAdtSourceTargetError {
    #[error("unsupported edit source object type '{0}'")]
    UnsupportedObjectType(String),
    #[error("invalid edit source object name '{0}'")]
    InvalidObjectName(String),
    #[error("{object_type} objects have no {} include; only classes do", include.as_str())]
    IncludeOnNonClass {
        object_type: &'static str,
        include: ClassInclude,
    },
}

impl ReportableError for EditableAdtSourceTargetError {
    fn code(&self) -> &'static str {
        match self {
            Self::UnsupportedObjectType(_) => "unsupported_edit_object_type",
            Self::InvalidObjectName(_) => "invalid_edit_object_name",
            Self::IncludeOnNonClass { .. } => "edit_include_not_a_class",
        }
    }

    fn hint(&self) -> Option<String> {
        Some(match self {
            Self::UnsupportedObjectType(_) => {
                "Use one of the supported source types: CLAS, INTF, PROG, DDLS, TABL, STRU, BDEF, SRVD, DDLX, or DCLS."
                    .to_owned()
            }
            Self::InvalidObjectName(_) => {
                "Use an ABAP object name containing letters, digits, or underscores, optionally in the form /NAMESPACE/NAME."
                    .to_owned()
            }
            Self::IncludeOnNonClass { .. } => {
                "Drop --include: an object other than a class has a single source.".to_owned()
            }
        })
    }
}

/// A failure to authorize an edit against the configured customer namespaces.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("object '{name}' is outside the configured customer namespaces")]
pub struct CustomerNamespaceError {
    pub name: String,
    pub namespaces: Vec<String>,
}

impl ReportableError for CustomerNamespaceError {
    fn code(&self) -> &'static str {
        "object_outside_customer_namespaces"
    }

    fn hint(&self) -> Option<String> {
        if self.namespaces.is_empty() {
            return Some(
                "Configure at least one customer namespace on the selected profile before editing."
                    .to_owned(),
            );
        }

        Some(format!(
            "Only objects matching these configured patterns may be edited: {}.",
            self.namespaces.join(", ")
        ))
    }
}

/// A deterministic failure while validating a transport request identifier.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("invalid transport request '{value}'")]
pub struct TransportRequestError {
    pub value: String,
}

impl ReportableError for TransportRequestError {
    fn code(&self) -> &'static str {
        "invalid_transport_request"
    }

    fn hint(&self) -> Option<String> {
        Some("Use a transport request identifier containing 1-20 ASCII letters or digits, for example AB1K900575."
            .to_owned())
    }
}

/// A failure before an ADT edit workflow is allowed to contact SAP.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum AdtEditTargetValidationError {
    #[error("invalid editable ADT object: {0}")]
    InvalidObject(#[source] EditableAdtSourceTargetError),
    #[error(transparent)]
    Namespace(#[from] CustomerNamespaceError),
    #[error(transparent)]
    InvalidTransport(#[from] TransportRequestError),
}

impl ReportableError for AdtEditTargetValidationError {
    fn code(&self) -> &'static str {
        match self {
            Self::InvalidObject(error) => error.code(),
            Self::Namespace(error) => error.code(),
            Self::InvalidTransport(error) => error.code(),
        }
    }

    fn hint(&self) -> Option<String> {
        Some(match self {
            Self::InvalidObject(error) => error.hint()?,
            Self::Namespace(error) => error.hint()?,
            Self::InvalidTransport(error) => error.hint()?,
        })
    }
}

/// Canonical object identity and optional transport shared by mutating workflows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ValidatedAdtEditTarget {
    pub(super) identity: EditableAdtSourceIdentity,
    pub(super) transport: Option<String>,
    /// Carried past validation because the package check is asynchronous: it
    /// may need one request, so it cannot run inside this synchronous step.
    pub(super) policy: EditPolicy,
}

/// A deterministic or remote failure while identifying or reading editable ADT source.
#[derive(Debug, Error)]
pub enum AdtSourceReadError {
    #[error(transparent)]
    InvalidTarget(#[from] EditableAdtSourceTargetError),
    #[error("{source}")]
    Sap {
        object_type: &'static str,
        name: String,
        #[source]
        source: SapClientError,
    },
    #[error("class '{name}' has no {} include: {source}", include.as_str())]
    IncludeNotFound {
        name: String,
        object_uri: String,
        include: ClassInclude,
        #[source]
        source: SapClientError,
    },
    #[error("SAP returned non-UTF-8 source for {object_type} object '{name}': {source}")]
    InvalidSourceEncoding {
        object_type: &'static str,
        name: String,
        #[source]
        source: FromUtf8Error,
    },
}

impl AdtSourceReadError {
    #[must_use]
    pub const fn sap_error(&self) -> Option<&SapClientError> {
        match self {
            Self::Sap { source, .. } | Self::IncludeNotFound { source, .. } => Some(source),
            Self::InvalidTarget(_) | Self::InvalidSourceEncoding { .. } => None,
        }
    }
}

impl ReportableError for AdtSourceReadError {
    fn code(&self) -> &'static str {
        match self {
            Self::InvalidTarget(error) => error.code(),
            Self::Sap { source, .. } => source.code(),
            Self::IncludeNotFound { .. } => "edit_include_not_found",
            Self::InvalidSourceEncoding { .. } => "edit_source_encoding_error",
        }
    }

    fn hint(&self) -> Option<String> {
        Some(match self {
            Self::InvalidTarget(error) => error.hint()?,
            Self::Sap { source, .. } => source.hint()?,
            // A class has no test-classes include until one is created, so
            // this is an ordinary answer and not necessarily a missing class.
            Self::IncludeNotFound { .. } => {
                "Either the class does not exist, or it has no such include. The class document lists the includes it has; `fractal edit set --include testclasses` creates the test-classes include.".to_owned()
            }
            Self::InvalidSourceEncoding { .. } => {
                "The native ADT source response must be valid UTF-8 before it can be patched safely."
                    .to_owned()
            }
        })
    }

    /// A read-only command that diagnoses this failure, if one exists.
    fn suggested_command(&self) -> Option<String> {
        match self {
            Self::Sap {
                object_type,
                name,
                source,
            } if source.is_not_found() => Some(suggested_command::object_search(object_type, name)),
            Self::Sap { source, .. } => source.suggested_command(),
            Self::IncludeNotFound { object_uri, .. } => {
                Some(suggested_command::object_xml(object_uri))
            }
            Self::InvalidTarget(_) | Self::InvalidSourceEncoding { .. } => None,
        }
    }

    fn status(&self) -> Option<u16> {
        sap_http_status(self.sap_error())
    }
}

/// Fetches the complete active or inactive source for a constrained ADT object.
///
/// The SHA-256 is calculated over the exact valid UTF-8 bytes returned by SAP.
/// Object names are mapped to known ADT roots rather than accepted as arbitrary
/// request paths.
///
/// # Errors
///
/// Returns [`AdtSourceReadError`] when the object name is invalid, SAP rejects the
/// request, or the source response is not valid UTF-8.
pub async fn read_adt_source_for_edit(
    sap: &SapClient,
    object_type: EditableAdtObjectType,
    name: &str,
    version: AdtVersion,
) -> Result<AdtSourceReadResult, AdtSourceReadError> {
    let identity = editable_source_identity(object_type, name)?;
    read_adt_source_by_identity(sap, &identity, version).await
}

/// Like [`read_adt_source_for_edit`], for one named stream of a class.
///
/// # Errors
///
/// Returns [`AdtSourceReadError`] as that does, plus
/// [`EditableAdtSourceTargetError::IncludeOnNonClass`] for an include on
/// anything but a class, and [`AdtSourceReadError::IncludeNotFound`] when the
/// class has no such include.
pub async fn read_adt_include_source_for_edit(
    sap: &SapClient,
    object_type: EditableAdtObjectType,
    name: &str,
    include: ClassInclude,
    version: AdtVersion,
) -> Result<AdtSourceReadResult, AdtSourceReadError> {
    let identity = editable_include_identity(object_type, name, include)?;
    read_adt_source_by_identity(sap, &identity, version).await
}

pub(super) async fn read_adt_source_by_identity(
    sap: &SapClient,
    identity: &EditableAdtSourceIdentity,
    version: AdtVersion,
) -> Result<AdtSourceReadResult, AdtSourceReadError> {
    read_adt_source(sap, identity, version, HeaderMap::new()).await
}

pub(super) async fn read_adt_source(
    sap: &SapClient,
    identity: &EditableAdtSourceIdentity,
    version: AdtVersion,
    headers: HeaderMap,
) -> Result<AdtSourceReadResult, AdtSourceReadError> {
    let response_bytes = sap
        .get_bytes_with_query_and_headers(
            &identity.source_uri,
            &[("version", version.as_str())],
            headers,
        )
        .await
        .map_err(|source| match identity.include {
            Some(include) if include != ClassInclude::Main && source.is_not_found() => {
                AdtSourceReadError::IncludeNotFound {
                    name: identity.name.clone(),
                    object_uri: identity.object_uri.clone(),
                    include,
                    source,
                }
            }
            _ => AdtSourceReadError::Sap {
                object_type: identity.object_type.as_str(),
                name: identity.name.clone(),
                source,
            },
        })?;
    let bytes = response_bytes.len();
    let source = String::from_utf8(response_bytes).map_err(|source| {
        AdtSourceReadError::InvalidSourceEncoding {
            object_type: identity.object_type.as_str(),
            name: identity.name.clone(),
            source,
        }
    })?;

    Ok(AdtSourceReadResult {
        identity: identity.clone(),
        requested_version: version,
        snapshot: AdtSourceSnapshot {
            sha256: source_sha256(&source),
            source,
            bytes,
        },
    })
}

pub(super) fn validate_adt_edit_target(
    object_type: EditableAdtObjectType,
    name: &str,
    policy: &EditPolicy,
    transport: Option<&str>,
) -> Result<ValidatedAdtEditTarget, AdtEditTargetValidationError> {
    validate_adt_include_edit_target(object_type, name, None, policy, transport)
}

/// [`validate_adt_edit_target`] for one stream of a class.
pub(super) fn validate_adt_include_edit_target(
    object_type: EditableAdtObjectType,
    name: &str,
    include: Option<ClassInclude>,
    policy: &EditPolicy,
    transport: Option<&str>,
) -> Result<ValidatedAdtEditTarget, AdtEditTargetValidationError> {
    let identity = include
        .map_or_else(
            || editable_source_identity(object_type, name),
            |include| editable_include_identity(object_type, name, include),
        )
        .map_err(AdtEditTargetValidationError::InvalidObject)?;
    validate_customer_namespace(&identity.name, &policy.customer_namespaces)?;
    let transport = canonicalize_transport_request(transport)?;
    Ok(ValidatedAdtEditTarget {
        identity,
        transport,
        policy: policy.clone(),
    })
}

pub(super) fn editable_source_identity(
    object_type: EditableAdtObjectType,
    name: &str,
) -> Result<EditableAdtSourceIdentity, EditableAdtSourceTargetError> {
    let name = validate_object_name(name)?;
    let path_name = name.to_ascii_lowercase().replace('/', "%2f");
    let object_uri = format!("{}/{path_name}", object_type.base_path());
    let source_uri = format!("{object_uri}{SOURCE_SUFFIX}");
    let include = (object_type == EditableAdtObjectType::Class).then_some(ClassInclude::Main);
    Ok(EditableAdtSourceIdentity {
        object_type,
        name,
        object_uri,
        source_uri,
        include,
    })
}

/// The identity of one stream of a class.
///
/// # Errors
///
/// Returns [`EditableAdtSourceTargetError::IncludeOnNonClass`] for anything
/// but a class, or the errors of [`editable_source_identity`].
pub fn editable_include_identity(
    object_type: EditableAdtObjectType,
    name: &str,
    include: ClassInclude,
) -> Result<EditableAdtSourceIdentity, EditableAdtSourceTargetError> {
    if object_type != EditableAdtObjectType::Class {
        return Err(EditableAdtSourceTargetError::IncludeOnNonClass {
            object_type: object_type.as_str(),
            include,
        });
    }
    let mut identity = editable_source_identity(object_type, name)?;
    identity.source_uri = include.source_uri(&identity.object_uri);
    identity.include = Some(include);
    Ok(identity)
}

pub(super) fn canonicalize_transport_request(
    transport: Option<&str>,
) -> Result<Option<String>, TransportRequestError> {
    let Some(transport) = transport else {
        return Ok(None);
    };
    let trimmed = transport.trim();
    if (1..=20).contains(&trimmed.len()) && trimmed.bytes().all(|byte| byte.is_ascii_alphanumeric())
    {
        Ok(Some(trimmed.to_ascii_uppercase()))
    } else {
        Err(TransportRequestError {
            value: transport.to_owned(),
        })
    }
}

/// Verifies that an object belongs to one configured customer namespace.
///
/// Matching is case-insensitive and uses the same `*` glob behavior as object
/// search. An empty pattern list denies every object.
pub(super) fn validate_customer_namespace(
    name: &str,
    namespaces: &[String],
) -> Result<(), CustomerNamespaceError> {
    if namespaces.iter().any(|pattern| glob_matches(pattern, name)) {
        return Ok(());
    }

    Err(CustomerNamespaceError {
        name: name.to_owned(),
        namespaces: namespaces.to_vec(),
    })
}

pub(super) fn validate_object_name(name: &str) -> Result<String, EditableAdtSourceTargetError> {
    let trimmed = name.trim();
    let characters_are_valid = trimmed
        .chars()
        .all(|character| character.is_ascii_alphanumeric() || character == '_' || character == '/');
    let namespace_shape_is_valid = trimmed.strip_prefix('/').map_or_else(
        || !trimmed.contains('/'),
        |namespaced| {
            let mut parts = namespaced.split('/');
            matches!((parts.next(), parts.next(), parts.next()), (Some(namespace), Some(object), None) if !namespace.is_empty() && !object.is_empty())
        },
    );

    if !trimmed.is_empty() && characters_are_valid && namespace_shape_is_valid {
        Ok(trimmed.to_ascii_uppercase())
    } else {
        Err(EditableAdtSourceTargetError::InvalidObjectName(
            name.to_owned(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each type's subtype code must belong to that type's own kind.
    ///
    /// A missing code fails to compile; a code pointing at the *wrong* type
    /// does not, and would create objects registered as something else.
    #[test]
    fn every_editable_type_agrees_with_the_shared_code_table() {
        for object_type in [
            EditableAdtObjectType::Class,
            EditableAdtObjectType::Interface,
            EditableAdtObjectType::Program,
            EditableAdtObjectType::DdlSource,
            EditableAdtObjectType::Table,
            EditableAdtObjectType::Structure,
            EditableAdtObjectType::BehaviorDefinition,
            EditableAdtObjectType::ServiceDefinition,
            EditableAdtObjectType::MetadataExtension,
            EditableAdtObjectType::AccessControl,
        ] {
            assert_eq!(
                object_type.adt_object_type().kind(),
                object_type.repository_kind(),
                "{} maps to a subtype code of a different kind",
                object_type.as_str()
            );
        }
    }

    #[test]
    fn maps_every_initial_object_type_to_a_fixed_adt_root() {
        let cases = [
            (EditableAdtObjectType::Class, "/sap/bc/adt/oo/classes"),
            (
                EditableAdtObjectType::Interface,
                "/sap/bc/adt/oo/interfaces",
            ),
            (
                EditableAdtObjectType::Program,
                "/sap/bc/adt/programs/programs",
            ),
            (
                EditableAdtObjectType::DdlSource,
                "/sap/bc/adt/ddic/ddl/sources",
            ),
            (EditableAdtObjectType::Table, "/sap/bc/adt/ddic/tables"),
        ];

        for (object_type, expected) in cases {
            assert_eq!(object_type.base_path(), expected);
        }
    }

    #[test]
    fn parses_supported_types_case_insensitively() {
        assert_eq!(
            EditableAdtObjectType::parse(" clas ").unwrap(),
            EditableAdtObjectType::Class
        );
        assert_eq!(
            EditableAdtObjectType::parse("ddls").unwrap(),
            EditableAdtObjectType::DdlSource
        );
        // A structure is `STRU` to the caller even though SAP files it under
        // TABL, so this is the name the CLI has to accept.
        assert_eq!(
            EditableAdtObjectType::parse("stru").unwrap(),
            EditableAdtObjectType::Structure
        );
    }

    #[test]
    fn a_structure_is_edited_through_its_own_collection() {
        let identity = editable_source_identity(EditableAdtObjectType::Structure, "zsample_s")
            .expect("a valid structure name");

        assert_eq!(identity.object_uri, "/sap/bc/adt/ddic/structures/zsample_s");
        // The whole edit surface hangs off this: read, set, patch, activate and
        // delete all derive from the object and source URIs.
        assert_eq!(
            identity.source_uri,
            "/sap/bc/adt/ddic/structures/zsample_s/source/main"
        );
    }

    #[test]
    fn converts_only_the_supported_repository_kind_subset() {
        assert_eq!(
            EditableAdtObjectType::try_from(RepositoryKind::Prog).unwrap(),
            EditableAdtObjectType::Program
        );

        let error = EditableAdtObjectType::try_from(RepositoryKind::Doma).unwrap_err();
        assert!(matches!(
            error,
            EditableAdtSourceTargetError::UnsupportedObjectType(kind) if kind == "DOMA"
        ));
    }

    #[test]
    fn rejects_unsupported_types() {
        let error = EditableAdtObjectType::parse("DOMA").unwrap_err();

        assert_eq!(error.code(), "unsupported_edit_object_type");
        assert!(error.hint().unwrap().contains("CLAS"));

        assert!(matches!(
            EditableAdtObjectType::parse("NOT_A_KIND"),
            Err(EditableAdtSourceTargetError::UnsupportedObjectType(kind)) if kind == "NOT_A_KIND"
        ));
    }

    #[test]
    fn validates_and_canonicalizes_plain_and_namespaced_names() {
        assert_eq!(
            validate_object_name(" zcl_example ").unwrap(),
            "ZCL_EXAMPLE"
        );
        assert_eq!(
            validate_object_name("/acme/example").unwrap(),
            "/ACME/EXAMPLE"
        );
    }

    #[test]
    fn rejects_invalid_names_and_malformed_namespaces() {
        for name in ["", "ZCL-EXAMPLE", "ACME/EXAMPLE", "/ACME/", "/A/B/C"] {
            assert!(matches!(
                validate_object_name(name),
                Err(EditableAdtSourceTargetError::InvalidObjectName(_))
            ));
        }
    }

    #[test]
    fn validates_and_canonicalizes_a_complete_edit_target() {
        let target = validate_adt_edit_target(
            EditableAdtObjectType::Class,
            " zcl_example ",
            &EditPolicy::namespaces_only(&["Z*"]),
            Some(" ab1k900575 "),
        )
        .unwrap();

        assert_eq!(target.identity.name, "ZCL_EXAMPLE");
        assert_eq!(target.transport.as_deref(), Some("AB1K900575"));
    }

    #[test]
    fn target_validation_errors_are_narrow_and_structured() {
        let namespace = validate_adt_edit_target(
            EditableAdtObjectType::Class,
            "SAP_STANDARD",
            &EditPolicy::namespaces_only(&["Z*"]),
            None,
        )
        .unwrap_err();
        assert_eq!(namespace.code(), "object_outside_customer_namespaces");

        let transport = validate_adt_edit_target(
            EditableAdtObjectType::Class,
            "ZCL_EXAMPLE",
            &EditPolicy::namespaces_only(&["Z*"]),
            Some("invalid request"),
        )
        .unwrap_err();
        assert_eq!(transport.code(), "invalid_transport_request");
    }

    #[test]
    fn accepts_plain_and_registered_customer_namespaces() {
        let namespaces = vec!["Z*".to_owned(), "/ACME/*".to_owned()];

        assert!(validate_customer_namespace("zsample", &namespaces).is_ok());
        assert!(validate_customer_namespace("/acme/example", &namespaces).is_ok());
    }

    #[test]
    fn rejects_objects_outside_customer_namespaces() {
        let namespaces = vec!["Z*".to_owned(), "Y*".to_owned()];
        let error = validate_customer_namespace("SAP_STANDARD", &namespaces).unwrap_err();

        assert_eq!(error.name, "SAP_STANDARD");
        assert_eq!(error.code(), "object_outside_customer_namespaces");
        assert!(error.hint().unwrap().contains("Z*"));
    }

    #[test]
    fn empty_namespace_configuration_fails_closed() {
        let error = validate_customer_namespace("Z_SAMPLE", &[]).unwrap_err();

        assert!(error.hint().unwrap().contains("Configure at least one"));
    }
}
