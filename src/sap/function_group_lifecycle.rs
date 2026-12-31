//! Creating and deleting function groups, function modules and includes.
//!
//! A new group is active at once, with its main program and its generated TOP
//! and UXX includes. A module is created in its group, in its group's package,
//! and needs no lock. A group's include is listed by an `INCLUDE` line in the
//! group's main program, which SAP stages whenever the include is created or
//! deleted. Activating the group activates that main program and nothing else
//! of the group, so it is done straight away. SAP deletes a group with
//! everything in it, other users' unactivated work included, so a group is
//! deleted only once nothing is left in it that it did not generate.

use reqwest::header::{HeaderMap, HeaderValue};
use thiserror::Error;

use super::{
    activation_request::{parse_activation_response, post_activation},
    adt_message_severity::AdtMessageSeverity,
    adt_object_uri::SOURCE_SUFFIX,
    adt_version::AdtVersion,
    client::{SapClient, SapClientError},
    edit_session::{
        AdtEditSessionError, LockedError, lock_left, stateful_session_headers, with_object_lock,
    },
    editable_source::{
        AdtEditTargetValidationError, EditableAdtObjectType, EditableAdtSourceIdentity,
        canonicalize_transport_request, locate_adt_edit_target, validate_customer_namespace,
        validate_object_name,
    },
    function_group::{FunctionGroupError, group_include_uri, group_of_part, group_parts},
    object_creation::{
        AdtObjectCreatePayload, AdtObjectCreationError, AdtObjectCreationResult,
        create_validated_adt_object, reports_an_existing_object, validate_package_name,
        xml_escape_attribute,
    },
    object_deletion::{
        AdtObjectDeletionError, AdtObjectDeletionRequest, AdtObjectDeletionResult,
        delete_validated_adt_object,
    },
    package_authorization::{
        PackageAuthorizationError, authorize_known_package, authorize_object_package,
        package_of_object_xml,
    },
    repository_kind::uri_under,
    staged_work::{StagedWorkError, staged_by_another},
};
use crate::config::EditPolicy;
use crate::journal::recorder::Journal;
use crate::reportable_error::{Report, ReportableError};
use crate::suggested_command;

const GROUPS: &str = "/sap/bc/adt/functions/groups";
const PROGRAM_INCLUDES: &str = "/sap/bc/adt/programs/includes";

#[derive(Debug, Error)]
pub enum FunctionGroupLifecycleError {
    #[error(transparent)]
    Validation(#[from] AdtEditTargetValidationError),
    #[error(transparent)]
    Creation(#[from] AdtObjectCreationError),
    #[error(transparent)]
    Deletion(#[from] AdtObjectDeletionError),
    #[error(transparent)]
    Package(#[from] PackageAuthorizationError),
    #[error(transparent)]
    Staged(#[from] StagedWorkError),
    #[error(transparent)]
    Parts(#[from] FunctionGroupError),
    #[error(transparent)]
    Lock(#[from] AdtEditSessionError),
    #[error("function group {0} does not exist")]
    GroupNotFound(String),
    #[error("function group {group} could not be read: {source}")]
    GroupUnreadable {
        group: String,
        #[source]
        source: SapClientError,
    },
    #[error("function group {0}'s document names no package")]
    GroupPackageUnknown(String),
    #[error("{name} is not an include name for function group {group}")]
    IncludeName { name: String, group: String },
    #[error("a function module is created in a function group")]
    GroupNeeded,
    #[error("a function module or a group's include is created in its group's package")]
    PackageWithGroup,
    #[error("a program's include needs --package")]
    PackageNeeded,
    #[error(
        "{author} has staged a change to function group {group}'s main program, which activating it would publish"
    )]
    MainProgramStaged { group: String, author: String },
    #[error("{done}, but function group {group}'s main program did not activate: {reason}")]
    MainProgramNotActivated {
        group: String,
        done: String,
        reason: String,
    },
    #[error("function group {0} already exists")]
    GroupExists(String),
    #[error("SAP refused to create function group {name}: {source}")]
    GroupCreate {
        name: String,
        #[source]
        source: SapClientError,
    },
    #[error("function group {group} still holds {}", parts.join(", "))]
    GroupNotEmpty { group: String, parts: Vec<String> },
    #[error("function group {0}'s TOP include holds more than its FUNCTION-POOL statement")]
    TopHasCode(String),
    #[error("SAP refused to delete function group {name}: {source}")]
    GroupDelete {
        name: String,
        #[source]
        source: SapClientError,
    },
    #[error("function group {0} can still be read after it was deleted")]
    GroupNotDeleted(String),
    #[error("{0}")]
    AbandonedLock(Box<Self>),
}

impl LockedError for FunctionGroupLifecycleError {
    fn abandoned_lock(cause: Box<Self>) -> Self {
        Self::AbandonedLock(cause)
    }
}

impl ReportableError for FunctionGroupLifecycleError {
    fn report(&self) -> Report {
        match self {
            Self::Validation(error) => error.report(),
            Self::Creation(error) => error.report(),
            Self::Deletion(error) => error.report(),
            Self::Package(error) => error.report(),
            Self::Staged(error) => error.report(),
            Self::Parts(error) => error.report(),
            Self::Lock(error) => error.report(),
            Self::GroupNotFound(group) => Report::new("function_group_not_found")
                .with_hint("Check the group's name, or search for it.")
                .with_command(suggested_command::object_search("FUGR", group)),
            Self::GroupUnreadable { source, .. } => {
                source.report().with_code("function_group_unreadable")
            }
            Self::GroupPackageUnknown(_) => Report::new("function_group_package_unknown")
                .with_hint("SAP's document for the group names no package, so the package rules cannot be checked."),
            Self::IncludeName { group, .. } => Report::new("function_group_include_name")
                .with_hint(format!("A function group's include is named L{group} and three more characters, such as L{group}F01.")),
            Self::GroupNeeded => Report::new("function_module_group_needed")
                .with_hint("Pass the function group with --group; create one first with `edit create --type FUGR` if needed."),
            Self::PackageWithGroup => Report::new("function_group_part_package")
                .with_hint("Drop --package: it is the group's package."),
            Self::PackageNeeded => Report::new("program_include_package_needed")
                .with_hint("Pass --package for a program's include, or --group for a function group's include."),
            Self::MainProgramStaged { .. } => Report::new("function_group_main_program_staged")
                .with_hint("Another user has created or deleted an include of this group and not activated the group since. Ask them to activate it, then retry."),
            Self::MainProgramNotActivated { reason, .. } => Report::new("function_group_main_program_not_activated")
                .with_hint(format!("The group's main program, which lists its includes, is staged and still lists the old set. {reason}")),
            Self::GroupExists(_) => Report::new("object_already_exists")
                .with_hint("Choose another name, or use the existing group."),
            Self::GroupCreate { source, .. } => source.report().with_code("function_group_create_failed"),
            Self::GroupNotEmpty { .. } => Report::new("function_group_not_empty")
                .with_hint("SAP deletes a group with everything in it, unactivated work included, so delete its function modules and includes first, each with `fractal delete --type FUNC` or `--type INCL`."),
            Self::TopHasCode(_) => Report::new("function_group_top_has_code")
                .with_hint("Its TOP include declares global data or types, which deleting the group would lose. Remove them with `edit set --type INCL`, activate, and retry."),
            Self::GroupDelete { source, .. } => source.report().with_code("function_group_delete_failed"),
            Self::GroupNotDeleted(_) => Report::new("function_group_not_deleted")
                .with_hint("SAP accepted the delete but the group is still there; read it again before retrying."),
            Self::AbandonedLock(cause) => lock_left(cause.report()),
        }
    }
}

pub struct GroupCreation {
    pub name: String,
    pub package: String,
    pub description: String,
    pub transport: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupCreated {
    pub name: String,
    pub object_uri: String,
    pub package: String,
    pub description: String,
    pub transport: Option<String>,
}

/// Creates a function group, which SAP creates active.
///
/// # Errors
///
/// Returns [`FunctionGroupLifecycleError`] for an invalid name, package,
/// description or transport, a package the profile does not allow, a name that
/// is taken, a refused request, or a group that cannot be read back.
pub async fn create_function_group(
    sap: &mut SapClient,
    policy: &EditPolicy,
    request: &GroupCreation,
) -> Result<GroupCreated, FunctionGroupLifecycleError> {
    let name =
        validate_object_name(&request.name).map_err(AdtEditTargetValidationError::InvalidObject)?;
    validate_customer_namespace(&name, &policy.customer_namespaces)
        .map_err(AdtEditTargetValidationError::from)?;
    let transport = canonicalize_transport_request(request.transport.as_deref())
        .map_err(AdtEditTargetValidationError::from)?;
    let package = validate_package_name(&request.package)?;
    let description = request.description.trim();
    if description.is_empty() {
        return Err(AdtObjectCreationError::BlankDescription.into());
    }
    authorize_known_package(policy, &name, &package)?;

    let body = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><group:abapFunctionGroup xmlns:group=\"http://www.sap.com/adt/functions/groups\" xmlns:adtcore=\"http://www.sap.com/adt/core\" adtcore:description=\"{}\" adtcore:name=\"{name}\" adtcore:type=\"FUGR/F\"><adtcore:packageRef adtcore:name=\"{}\"/></group:abapFunctionGroup>",
        xml_escape_attribute(description),
        xml_escape_attribute(&package),
    );
    let mut headers = HeaderMap::new();
    headers.insert(
        "Content-Type",
        HeaderValue::from_static("application/vnd.sap.adt.functions.groups.v3+xml"),
    );
    let mut query = Vec::new();
    if let Some(transport) = &transport {
        query.push(("corrNr", transport.as_str()));
    }
    sap.post_text(GROUPS, &query, Some(&body), headers)
        .await
        .map_err(|source| {
            if reports_an_existing_object(&source) {
                FunctionGroupLifecycleError::GroupExists(name.clone())
            } else {
                FunctionGroupLifecycleError::GroupCreate {
                    name: name.clone(),
                    source,
                }
            }
        })?;
    let object_uri = uri_under(GROUPS, &name);
    read_group(sap, &name, &object_uri).await?;
    Ok(GroupCreated {
        name,
        object_uri,
        package,
        description: description.to_owned(),
        transport,
    })
}

pub struct PartCreation {
    pub object_type: EditableAdtObjectType,
    pub name: String,
    pub group: Option<String>,
    pub package: Option<String>,
    pub description: String,
    pub transport: Option<String>,
}

/// A function module or include that was created, inactive.
pub struct PartCreated {
    pub result: AdtObjectCreationResult,
    /// The group whose main program was activated to list a new include.
    pub main_program_activated: Option<String>,
}

/// Creates a function module in its group, or an include in a function group
/// or for programs. A group's new include is listed in the group's main
/// program, which is activated with it.
///
/// # Errors
///
/// Returns [`FunctionGroupLifecycleError`] for arguments that do not fit the
/// type, a group that is missing or unreadable, the namespace and package
/// rules, a main program another user has staged, a refused request, or a main
/// program that does not activate.
pub async fn create_function_part(
    sap: &mut SapClient,
    policy: &EditPolicy,
    request: &PartCreation,
) -> Result<PartCreated, FunctionGroupLifecycleError> {
    let name =
        validate_object_name(&request.name).map_err(AdtEditTargetValidationError::InvalidObject)?;
    let transport = canonicalize_transport_request(request.transport.as_deref())
        .map_err(AdtEditTargetValidationError::from)?;
    let description = request.description.trim();
    if description.is_empty() {
        return Err(AdtObjectCreationError::BlankDescription.into());
    }
    let settled = Settled {
        name,
        description,
        transport,
    };
    let module = request.object_type == EditableAdtObjectType::FunctionModule;
    match (&request.group, &request.package) {
        (Some(_), Some(_)) => Err(FunctionGroupLifecycleError::PackageWithGroup),
        (None, _) if module => Err(FunctionGroupLifecycleError::GroupNeeded),
        (None, None) => Err(FunctionGroupLifecycleError::PackageNeeded),
        (None, Some(package)) => {
            let result = create_program_include(sap, policy, settled, package).await?;
            Ok(PartCreated {
                result,
                main_program_activated: None,
            })
        }
        (Some(group), None) => {
            create_in_group(sap, policy, request.object_type, group, settled).await
        }
    }
}

/// What every part's creation has validated before it differs.
struct Settled<'a> {
    name: String,
    description: &'a str,
    transport: Option<String>,
}

async fn create_program_include(
    sap: &mut SapClient,
    policy: &EditPolicy,
    settled: Settled<'_>,
    package: &str,
) -> Result<AdtObjectCreationResult, FunctionGroupLifecycleError> {
    let Settled {
        name,
        description,
        transport,
    } = settled;
    let package = validate_package_name(package)?;
    validate_customer_namespace(&name, &policy.customer_namespaces)
        .map_err(AdtEditTargetValidationError::from)?;
    let body = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><include:abapInclude xmlns:include=\"http://www.sap.com/adt/programs/includes\" xmlns:adtcore=\"http://www.sap.com/adt/core\" adtcore:description=\"{}\" adtcore:name=\"{name}\" adtcore:type=\"PROG/I\"><adtcore:packageRef adtcore:name=\"{}\"/></include:abapInclude>",
        xml_escape_attribute(description),
        xml_escape_attribute(&package)
    );
    let identity = identity(
        EditableAdtObjectType::Include,
        &name,
        uri_under(PROGRAM_INCLUDES, &name),
    );
    Ok(create_validated_adt_object(
        sap,
        policy,
        identity.into(),
        AdtObjectCreatePayload {
            collection_path: PROGRAM_INCLUDES,
            media_type: "application/vnd.sap.adt.programs.includes.v2+xml",
            body: &body,
        },
        &package,
        description,
        transport,
    )
    .await?)
}

async fn create_in_group(
    sap: &mut SapClient,
    policy: &EditPolicy,
    object_type: EditableAdtObjectType,
    group: &str,
    settled: Settled<'_>,
) -> Result<PartCreated, FunctionGroupLifecycleError> {
    let Settled {
        name,
        description,
        transport,
    } = settled;
    let module = object_type == EditableAdtObjectType::FunctionModule;
    let group = validate_object_name(group).map_err(AdtEditTargetValidationError::InvalidObject)?;
    let group_uri = uri_under(GROUPS, &group);
    let package = package_of_object_xml(&read_group(sap, &group, &group_uri).await?)
        .ok()
        .flatten()
        .ok_or_else(|| FunctionGroupLifecycleError::GroupPackageUnknown(group.clone()))?;
    let (collection, element, namespace, media_type, adt_type) = if module {
        (
            format!("{group_uri}/fmodules"),
            "fmodule:abapFunctionModule",
            "http://www.sap.com/adt/functions/fmodules",
            "application/vnd.sap.adt.functions.fmodules.v3+xml",
            "FUGR/FF",
        )
    } else {
        (
            format!("{group_uri}/includes"),
            "finclude:abapFunctionGroupInclude",
            "http://www.sap.com/adt/functions/fincludes",
            "application/vnd.sap.adt.functions.fincludes.v2+xml",
            "FUGR/I",
        )
    };
    let object_uri = uri_under(&collection, &name);
    if !module && group_include_uri(&name).as_deref() != Some(object_uri.as_str()) {
        return Err(FunctionGroupLifecycleError::IncludeName { name, group });
    }
    // A group's include answers to its group's namespace.
    let namespace_name = if module { &name } else { &group };
    validate_customer_namespace(namespace_name, &policy.customer_namespaces)
        .map_err(AdtEditTargetValidationError::from)?;
    if !module {
        refuse_staged_main_program(sap, &group, &group_uri).await?;
    }
    let prefix = element.split(':').next().unwrap_or_default();
    let body = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><{element} xmlns:{prefix}=\"{namespace}\" xmlns:adtcore=\"http://www.sap.com/adt/core\" adtcore:description=\"{}\" adtcore:name=\"{name}\" adtcore:type=\"{adt_type}\"><adtcore:containerRef adtcore:name=\"{group}\" adtcore:type=\"FUGR/F\" adtcore:uri=\"{group_uri}\"/></{element}>",
        xml_escape_attribute(description)
    );
    let result = create_validated_adt_object(
        sap,
        policy,
        identity(object_type, &name, object_uri).into(),
        AdtObjectCreatePayload {
            collection_path: &collection,
            media_type,
            body: &body,
        },
        &package,
        description,
        transport,
    )
    .await?;
    if module {
        return Ok(PartCreated {
            result,
            main_program_activated: None,
        });
    }
    let done = format!("INCL {name} was created");
    activate_main_program(sap, &group, &group_uri, &done).await?;
    Ok(PartCreated {
        result,
        main_program_activated: Some(group),
    })
}

/// A function module or include that was deleted.
pub struct PartDeleted {
    pub result: AdtObjectDeletionResult,
    /// The group whose main program was activated to drop a deleted include.
    pub main_program_activated: Option<String>,
}

/// Deletes a function module or an include, as any source object is deleted,
/// and for a group's include activates the group's main program, which no
/// longer lists it.
///
/// # Errors
///
/// Returns [`FunctionGroupLifecycleError`] for what deleting refuses, a main
/// program another user has staged, or a main program that does not activate.
pub async fn delete_function_part(
    sap: &mut SapClient,
    policy: &EditPolicy,
    request: &AdtObjectDeletionRequest,
    journal: Option<&Journal>,
) -> Result<PartDeleted, FunctionGroupLifecycleError> {
    let target = locate_adt_edit_target(
        sap,
        request.object_type,
        &request.name,
        None,
        policy,
        request.transport.as_deref(),
    )
    .await?;
    let group = (request.object_type == EditableAdtObjectType::Include)
        .then(|| group_of_part(&target.identity.object_uri))
        .flatten();
    if let Some(group) = &group {
        refuse_staged_main_program(sap, group, &uri_under(GROUPS, group)).await?;
    }
    let name = target.identity.name.clone();
    let result = delete_validated_adt_object(
        sap,
        policy,
        target.identity.into(),
        target.transport,
        &request.guards(),
        journal,
    )
    .await?;
    if let Some(group) = &group {
        let done = format!("INCL {name} was deleted");
        activate_main_program(sap, group, &uri_under(GROUPS, group), &done).await?;
    }
    Ok(PartDeleted {
        result,
        main_program_activated: group,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupDeleted {
    pub name: String,
    pub object_uri: String,
    pub transport: Option<String>,
    /// False for a dry run.
    pub deleted: bool,
    pub name_still_locked: bool,
}

/// Deletes a function group that holds nothing but its generated TOP and UXX
/// includes, with no more than its `FUNCTION-POOL` statement in TOP.
///
/// # Errors
///
/// Returns [`FunctionGroupLifecycleError`] for an invalid name or transport,
/// the namespace and package rules, a missing group, one that still holds
/// modules, includes or global declarations, a refused delete, or a group still
/// there afterwards.
pub async fn delete_function_group(
    sap: &mut SapClient,
    policy: &EditPolicy,
    name: &str,
    transport: Option<&str>,
    dry_run: bool,
) -> Result<GroupDeleted, FunctionGroupLifecycleError> {
    let name = validate_object_name(name).map_err(AdtEditTargetValidationError::InvalidObject)?;
    validate_customer_namespace(&name, &policy.customer_namespaces)
        .map_err(AdtEditTargetValidationError::from)?;
    let transport =
        canonicalize_transport_request(transport).map_err(AdtEditTargetValidationError::from)?;
    let uri = uri_under(GROUPS, &name);
    read_group(sap, &name, &uri).await?;
    authorize_object_package(sap, policy, &name, &uri).await?;

    let generated = generated_includes(&name);
    let parts = group_parts(sap, &uri, AdtVersion::Inactive.as_str()).await?;
    let left: Vec<String> = parts
        .iter()
        .filter(|part| part.kind == "FUNC" || !generated.contains(&part.name))
        .map(|part| format!("{}:{}", part.kind, part.name))
        .collect();
    if !left.is_empty() {
        return Err(FunctionGroupLifecycleError::GroupNotEmpty {
            group: name,
            parts: left,
        });
    }
    let top = uri_under(&format!("{uri}/includes"), &generated[0]);
    let top_source = sap
        .get_text_with_query(
            &format!("{top}{SOURCE_SUFFIX}"),
            &[("version", AdtVersion::Inactive.as_str())],
        )
        .await
        .map_err(|source| FunctionGroupLifecycleError::GroupUnreadable {
            group: name.clone(),
            source,
        })?;
    if !holds_only_its_pool_statement(&top_source) {
        return Err(FunctionGroupLifecycleError::TopHasCode(name));
    }
    if dry_run {
        return Ok(GroupDeleted {
            name,
            object_uri: uri,
            transport,
            deleted: false,
            name_still_locked: false,
        });
    }

    let released = with_object_lock(sap, &uri, transport.as_deref(), async |sap, lock| {
        let mut query = vec![("lockHandle", lock.handle())];
        if let Some(transport) = lock.transport() {
            query.push(("corrNr", transport));
        }
        sap.delete(&uri, &query, stateful_session_headers())
            .await
            .map_err(|source| FunctionGroupLifecycleError::GroupDelete {
                name: name.clone(),
                source,
            })
    })
    .await?;
    let name_still_locked = released.still_locked;
    match sap.get_text(&uri).await {
        Err(source) if source.is_not_found() => {}
        Ok(_) => {
            return Err(
                FunctionGroupLifecycleError::GroupNotDeleted(name).abandoned_if(name_still_locked)
            );
        }
        Err(source) => {
            return Err(FunctionGroupLifecycleError::GroupUnreadable {
                group: name,
                source,
            }
            .abandoned_if(name_still_locked));
        }
    }
    Ok(GroupDeleted {
        name,
        object_uri: uri,
        transport,
        deleted: true,
        name_still_locked,
    })
}

fn identity(
    object_type: EditableAdtObjectType,
    name: &str,
    object_uri: String,
) -> EditableAdtSourceIdentity {
    EditableAdtSourceIdentity {
        object_type,
        name: name.to_owned(),
        source_uri: format!("{object_uri}{SOURCE_SUFFIX}"),
        object_uri,
        include: None,
    }
}

/// The group's document, which also proves it exists.
async fn read_group(
    sap: &SapClient,
    group: &str,
    group_uri: &str,
) -> Result<String, FunctionGroupLifecycleError> {
    sap.get_text(group_uri).await.map_err(|source| {
        if source.is_not_found() {
            FunctionGroupLifecycleError::GroupNotFound(group.to_owned())
        } else {
            FunctionGroupLifecycleError::GroupUnreadable {
                group: group.to_owned(),
                source,
            }
        }
    })
}

/// The group's document reads inactive exactly when its main program is
/// staged, and then names who staged it.
async fn refuse_staged_main_program(
    sap: &SapClient,
    group: &str,
    group_uri: &str,
) -> Result<(), FunctionGroupLifecycleError> {
    match staged_by_another(sap, group_uri, sap.username()).await? {
        Some(work) => Err(FunctionGroupLifecycleError::MainProgramStaged {
            group: group.to_owned(),
            author: work.author,
        }),
        None => Ok(()),
    }
}

/// Activates the group, which activates its main program and nothing else.
async fn activate_main_program(
    sap: &mut SapClient,
    group: &str,
    group_uri: &str,
    done: &str,
) -> Result<(), FunctionGroupLifecycleError> {
    let failed = |reason: String| FunctionGroupLifecycleError::MainProgramNotActivated {
        group: group.to_owned(),
        done: done.to_owned(),
        reason,
    };
    let response = post_activation(sap, group_uri, group)
        .await
        .map_err(|error| failed(error.to_string()))?;
    let parsed = parse_activation_response(&response).map_err(|error| failed(error.to_string()))?;
    let errors: Vec<&str> = parsed
        .messages
        .iter()
        .filter(|message| message.severity == AdtMessageSeverity::Error)
        .map(|message| message.text.as_str())
        .collect();
    if errors.is_empty() && parsed.activation_executed != Some(false) {
        Ok(())
    } else if errors.is_empty() {
        Err(failed("SAP did not activate it.".to_owned()))
    } else {
        Err(failed(errors.join(" ")))
    }
}

/// The includes SAP generates for a group: `L<group>TOP` and `L<group>UXX`,
/// with a namespace in front of the `L`.
fn generated_includes(group: &str) -> [String; 2] {
    let (namespace, local) = match group
        .strip_prefix('/')
        .and_then(|rest| rest.split_once('/'))
    {
        Some((namespace, local)) => (format!("/{namespace}/"), local),
        None => (String::new(), group),
    };
    ["TOP", "UXX"].map(|suffix| format!("{namespace}L{local}{suffix}"))
}

/// Whether a TOP include declares nothing: comments, blank lines and the
/// `FUNCTION-POOL` statement only.
fn holds_only_its_pool_statement(source: &str) -> bool {
    let code: String = source
        .lines()
        .filter(|line| !line.starts_with('*'))
        .map(|line| line.split('"').next().unwrap_or_default())
        .collect::<Vec<_>>()
        .join(" ");
    let statements: Vec<&str> = code
        .split('.')
        .map(str::trim)
        .filter(|statement| !statement.is_empty())
        .collect();
    matches!(statements.as_slice(), [only] if only.to_ascii_uppercase().starts_with("FUNCTION-POOL"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_group_generates_top_and_uxx() {
        assert_eq!(
            generated_includes("ZSAMPLE"),
            ["LZSAMPLETOP", "LZSAMPLEUXX"]
        );
        assert_eq!(
            generated_includes("/ACME/SAMPLE"),
            ["/ACME/LSAMPLETOP", "/ACME/LSAMPLEUXX"]
        );
    }

    #[test]
    fn a_top_include_with_declarations_holds_code() {
        let generated = "FUNCTION-POOL zsample.                 \"MESSAGE-ID ..\n\n* INCLUDE LZSAMPLED...                  \" Local class definition\n";
        assert!(holds_only_its_pool_statement(generated));
        assert!(holds_only_its_pool_statement(
            "FUNCTION-POOL zsample MESSAGE-ID zmsg."
        ));
        assert!(!holds_only_its_pool_statement(
            "FUNCTION-POOL zsample.\nDATA gv_count TYPE i."
        ));
        assert!(!holds_only_its_pool_statement(""));
    }
}
