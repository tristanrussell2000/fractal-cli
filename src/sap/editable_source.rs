use crate::config::EditPolicy;
use std::string::FromUtf8Error;

use reqwest::header::HeaderMap;
use thiserror::Error;

use super::{
    adt_version::AdtVersion,
    class_include::ClassInclude,
    client::{SapClient, SapClientError},
    function_group::group_of_part,
    object_address::{ObjectAddressError, object_uri},
    repository_kind::{AdtObjectType, RepositoryKind, uri_under},
};
use crate::reportable_error::{Report, ReportableError};
use crate::{
    pattern::glob_matches,
    source_change::{LineEnding, source_sha256, to_lf},
    suggested_command,
};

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
    /// Addressed under its group, which a lookup finds.
    FunctionModule,
    /// A program's or a function group's, which a lookup finds.
    Include,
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
            Self::FunctionModule => RepositoryKind::Func,
            Self::Include => RepositoryKind::Incl,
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
            Self::FunctionModule => AdtObjectType::FugrFf,
            Self::Include => AdtObjectType::ProgI,
        }
    }

    /// The ADT collection this object family lives under. Reading appends the
    /// object name; creation POSTs to the collection itself. `None` for a
    /// function module and an include, which a lookup places.
    #[must_use]
    pub const fn collection_path(self) -> Option<&'static str> {
        self.repository_kind().collection_path()
    }

    /// The URI of the object named `name`, where the name alone gives it.
    #[must_use]
    pub fn object_uri(self, name: &str) -> Option<String> {
        Some(uri_under(self.collection_path()?, name))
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
            RepositoryKind::Func => Ok(Self::FunctionModule),
            RepositoryKind::Incl => Ok(Self::Include),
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
    /// How SAP stores it; `snapshot` is LF text.
    pub line_ending: LineEnding,
    pub snapshot: AdtSourceSnapshot,
}

/// Source, as LF text, and revision metadata observed at one workflow stage.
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

    /// The name namespace rules apply to. A function group's include is named
    /// after its group (`LZSAMPLETOP`), so it is the group's name.
    #[must_use]
    pub fn namespace_name(&self) -> String {
        match (self.object_type, group_of_part(&self.object_uri)) {
            (EditableAdtObjectType::Include, Some(group)) => group,
            _ => self.name.clone(),
        }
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
    #[error("no {object_type} is named {name}")]
    NotFound {
        object_type: &'static str,
        name: String,
    },
    #[error("could not look up {object_type} {name}: {message}")]
    Lookup {
        object_type: &'static str,
        name: String,
        message: String,
    },
}

impl ReportableError for EditableAdtSourceTargetError {
    fn report(&self) -> Report {
        match self {
            Self::UnsupportedObjectType(_) => Report::new("unsupported_edit_object_type")
                .with_hint("Use one of the supported source types: CLAS, INTF, PROG, DDLS, TABL, STRU, BDEF, SRVD, DDLX or DCLS; FUNC and INCL can be changed but not yet created or deleted."),
            Self::NotFound { object_type, name } => Report::new("object_not_found")
                .with_hint("Check the name, or search for it.")
                .with_command(suggested_command::object_search(object_type, name)),
            Self::Lookup { .. } => Report::new("object_lookup_failed")
                .with_hint("SAP's repository search failed; retry, or check the profile with `fractal system`."),
            Self::InvalidObjectName(_) => Report::new("invalid_edit_object_name")
                .with_hint("Use an ABAP object name containing letters, digits, or underscores, optionally in the form /NAMESPACE/NAME."),
            Self::IncludeOnNonClass { .. } => Report::new("edit_include_not_a_class")
                .with_hint("Drop --include: an object other than a class has a single source."),
        }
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
    fn report(&self) -> Report {
        let report = Report::new("object_outside_customer_namespaces");
        if self.namespaces.is_empty() {
            return report.with_hint(
                "Configure at least one customer namespace on the selected profile before editing.",
            );
        }
        report.with_hint(format!(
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
    fn report(&self) -> Report {
        Report::new("invalid_transport_request").with_hint("Use a transport request identifier containing 1-20 ASCII letters or digits, for example AB1K900575.")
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
    fn report(&self) -> Report {
        match self {
            Self::InvalidObject(error) => error.report(),
            Self::Namespace(error) => error.report(),
            Self::InvalidTransport(error) => error.report(),
        }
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
    /// Whether SAP answered that this version of the source does not exist.
    pub(super) const fn is_not_found(&self) -> bool {
        match self {
            Self::Sap { source, .. } | Self::IncludeNotFound { source, .. } => {
                source.is_not_found()
            }
            Self::InvalidTarget(_) | Self::InvalidSourceEncoding { .. } => false,
        }
    }
}

impl ReportableError for AdtSourceReadError {
    fn report(&self) -> Report {
        match self {
            Self::InvalidTarget(error) => error.report(),
            Self::Sap {
                object_type,
                name,
                source,
            } if source.is_not_found() && *object_type == "PROG" => source
                .report()
                .with_hint("No program has that name. An include is not a program: if it is one, pass --type INCL.")
                .with_command(suggested_command::object_search_any(name)),
            Self::Sap {
                object_type,
                name,
                source,
            } if source.is_not_found() => source
                .report()
                .with_command(suggested_command::object_search(object_type, name)),
            Self::Sap { source, .. } => source.report(),
            // A class has no test-classes include until one is created, so
            // this is an ordinary answer and not necessarily a missing class.
            Self::IncludeNotFound {
                object_uri, source, ..
            } => source
                .report()
                .with_code("edit_include_not_found")
                .with_hint("Either the class does not exist, or it has no such include. The class document lists the includes it has; `fractal edit set --include testclasses` creates the test-classes include.")
                .with_command(suggested_command::object_xml(object_uri)),
            Self::InvalidSourceEncoding { .. } => Report::new("edit_source_encoding_error")
                .with_hint("The native ADT source response must be valid UTF-8 before it can be patched safely."),
        }
    }
}

/// Fetches the complete active or inactive source for a constrained ADT object.
///
/// The source is returned as LF text, and its size and SHA-256 are that text's.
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
    let identity = locate_source_identity(sap, object_type, name).await?;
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
    read_adt_source(sap, identity, version, HeaderMap::new(), true).await
}

pub(super) async fn read_adt_source(
    sap: &SapClient,
    identity: &EditableAdtSourceIdentity,
    version: AdtVersion,
    headers: HeaderMap,
    version_named: bool,
) -> Result<AdtSourceReadResult, AdtSourceReadError> {
    let version_query = [("version", version.as_str())];
    let query: &[(&str, &str)] = if version_named { &version_query } else { &[] };
    let response_bytes = sap
        .get_bytes_with_query_and_headers(&identity.source_uri, query, headers)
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
    let stored = String::from_utf8(response_bytes).map_err(|source| {
        AdtSourceReadError::InvalidSourceEncoding {
            object_type: identity.object_type.as_str(),
            name: identity.name.clone(),
            source,
        }
    })?;

    let source = to_lf(&stored);
    Ok(AdtSourceReadResult {
        identity: identity.clone(),
        requested_version: version,
        line_ending: LineEnding::of(&stored),
        snapshot: AdtSourceSnapshot {
            sha256: source_sha256(&source),
            bytes: source.len(),
            source,
        },
    })
}

pub(super) fn validate_adt_edit_target(
    object_type: EditableAdtObjectType,
    name: &str,
    policy: &EditPolicy,
    transport: Option<&str>,
) -> Result<ValidatedAdtEditTarget, AdtEditTargetValidationError> {
    let identity = editable_source_identity(object_type, name)
        .map_err(AdtEditTargetValidationError::InvalidObject)?;
    validate_identity(identity, policy, transport)
}

/// [`validate_adt_edit_target`] for any editable type, looking up the URI of
/// one the name alone does not place, and for one stream of a class.
pub(super) async fn locate_adt_edit_target(
    sap: &SapClient,
    object_type: EditableAdtObjectType,
    name: &str,
    include: Option<ClassInclude>,
    policy: &EditPolicy,
    transport: Option<&str>,
) -> Result<ValidatedAdtEditTarget, AdtEditTargetValidationError> {
    let identity = match include {
        Some(include) => editable_include_identity(object_type, name, include),
        None => locate_source_identity(sap, object_type, name).await,
    }
    .map_err(AdtEditTargetValidationError::InvalidObject)?;
    validate_identity(identity, policy, transport)
}

fn validate_identity(
    identity: EditableAdtSourceIdentity,
    policy: &EditPolicy,
    transport: Option<&str>,
) -> Result<ValidatedAdtEditTarget, AdtEditTargetValidationError> {
    validate_customer_namespace(&identity.namespace_name(), &policy.customer_namespaces)?;
    let transport = canonicalize_transport_request(transport)?;
    Ok(ValidatedAdtEditTarget {
        identity,
        transport,
        policy: policy.clone(),
    })
}

/// The identity of an object whose name alone gives its URI. A function
/// module or an include is refused: [`locate_source_identity`] finds those.
pub(super) fn editable_source_identity(
    object_type: EditableAdtObjectType,
    name: &str,
) -> Result<EditableAdtSourceIdentity, EditableAdtSourceTargetError> {
    let name = validate_object_name(name)?;
    let object_uri = object_type.object_uri(&name).ok_or_else(|| {
        EditableAdtSourceTargetError::UnsupportedObjectType(object_type.as_str().to_owned())
    })?;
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

/// The identity of any editable object, looking up the URI of a function
/// module (in its group) or an include (a program's or a group's).
///
/// # Errors
///
/// Returns [`EditableAdtSourceTargetError`] for an invalid name, a name no
/// object has, or a failed lookup.
pub async fn locate_source_identity(
    sap: &SapClient,
    object_type: EditableAdtObjectType,
    name: &str,
) -> Result<EditableAdtSourceIdentity, EditableAdtSourceTargetError> {
    if object_type.collection_path().is_some() {
        return editable_source_identity(object_type, name);
    }
    let name = validate_object_name(name)?;
    let object_uri = object_uri(sap, &format!("{}:{name}", object_type.as_str()))
        .await
        .map_err(|error| match error {
            ObjectAddressError::NotFound { .. } => EditableAdtSourceTargetError::NotFound {
                object_type: object_type.as_str(),
                name: name.clone(),
            },
            other => EditableAdtSourceTargetError::Lookup {
                object_type: object_type.as_str(),
                name: name.clone(),
                message: other.to_string(),
            },
        })?;
    Ok(EditableAdtSourceIdentity {
        object_type,
        source_uri: format!("{object_uri}{SOURCE_SUFFIX}"),
        object_uri,
        name,
        include: None,
    })
}

/// The identity of an object the journal recorded, at the URI it recorded
/// for one the name alone does not place.
pub(super) fn recorded_source_identity(
    object_type: EditableAdtObjectType,
    name: &str,
    uri: &str,
) -> Result<EditableAdtSourceIdentity, EditableAdtSourceTargetError> {
    if object_type.collection_path().is_some() {
        return editable_source_identity(object_type, name);
    }
    Ok(EditableAdtSourceIdentity {
        object_type,
        name: validate_object_name(name)?,
        object_uri: uri.to_owned(),
        source_uri: format!("{uri}{SOURCE_SUFFIX}"),
        include: None,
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

    #[test]
    fn a_group_include_answers_to_its_groups_namespace() {
        let identity = |object_type, name: &str, uri: &str| EditableAdtSourceIdentity {
            object_type,
            name: name.to_owned(),
            object_uri: uri.to_owned(),
            source_uri: format!("{uri}{SOURCE_SUFFIX}"),
            include: None,
        };
        let namespaces = ["Z*".to_owned()];
        let include = identity(
            EditableAdtObjectType::Include,
            "LZSAMPLETOP",
            "/sap/bc/adt/functions/groups/zsample/includes/lzsampletop",
        );
        assert_eq!(include.namespace_name(), "ZSAMPLE");
        assert!(validate_customer_namespace(&include.namespace_name(), &namespaces).is_ok());
        let standard = identity(
            EditableAdtObjectType::Include,
            "LSECHTOP",
            "/sap/bc/adt/functions/groups/sech/includes/lsechtop",
        );
        assert!(validate_customer_namespace(&standard.namespace_name(), &namespaces).is_err());
        let program_include = identity(
            EditableAdtObjectType::Include,
            "ZSAMPLE_TOP",
            "/sap/bc/adt/programs/includes/zsample_top",
        );
        assert_eq!(program_include.namespace_name(), "ZSAMPLE_TOP");
    }

    #[test]
    fn a_function_module_and_an_include_need_a_lookup() {
        for object_type in [
            EditableAdtObjectType::FunctionModule,
            EditableAdtObjectType::Include,
        ] {
            assert_eq!(object_type.collection_path(), None);
            assert!(matches!(
                editable_source_identity(object_type, "ZSAMPLE"),
                Err(EditableAdtSourceTargetError::UnsupportedObjectType(_))
            ));
        }
    }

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
            assert_eq!(object_type.collection_path(), Some(expected));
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
