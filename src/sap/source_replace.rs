use super::package_authorization::{PackageAuthorizationError, authorize_object_package};
use super::staged_work::{
    StagedEditPolicy, StagedWorkError, StagedWorkTarget, class_has_include,
    refuse_when_staged_by_another,
};
use crate::config::EditPolicy;
use thiserror::Error;

use super::{
    adt_version::AdtVersion,
    class_include::ClassInclude,
    client::SapClient,
    edit_session::{AdtEditSessionError, lock_left},
    editable_source::{
        AdtEditTargetValidationError, AdtSourceReadError, AdtSourceSnapshot, EditableAdtObjectType,
        EditableAdtSourceIdentity, ValidatedAdtEditTarget, locate_adt_edit_target,
        read_adt_source_by_identity,
    },
    inactive_source_save::{
        InactiveSourceSaveError, PlannedInactiveSourceChange, TargetSource,
        save_inactive_source_atomically,
    },
};
use crate::reportable_error::{Report, ReportableError};
use crate::source_change::{
    SourceChangePlanError, SourceReplacementPlan, plan_source_replacement,
    plan_source_replacement_allowing_blank, same_source, source_sha256,
};

/// One complete source replacement to preview or save as inactive source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdtSourceReplacementRequest {
    pub object_type: EditableAdtObjectType,
    pub name: String,
    pub replacement_source: String,
    pub expected_sha256: Option<String>,
    pub transport: Option<String>,
    /// What to do about an edit somebody else has staged here.
    pub staged_edits: StagedEditPolicy,
    /// Which class stream to replace. `None` means the object's only stream,
    /// or a class's `main`.
    pub include: Option<ClassInclude>,
    /// Accept a blank replacement. Only for a class's local include, where
    /// empty is the state SAP creates it in and an include cannot be deleted.
    pub blank_allowed: bool,
}

/// A non-mutating complete-source replacement plan based on source read from SAP.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdtSourceReplacementPreview {
    pub identity: EditableAdtSourceIdentity,
    pub transport: Option<String>,
    pub original: AdtSourceSnapshot,
    pub replacement: AdtSourceSnapshot,
    /// The include does not exist yet; the write would create it.
    pub creates_include: bool,
}

/// Source versions observed before and after a complete inactive-source replacement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdtSourceReplacementWriteResult {
    pub identity: EditableAdtSourceIdentity,
    pub transport: Option<String>,
    pub original: AdtSourceSnapshot,
    pub replacement: AdtSourceSnapshot,
    pub stored: AdtSourceSnapshot,
    pub sap_normalized_source: bool,
    /// The include did not exist and was created for this write.
    pub created_include: bool,
    /// The write landed, but its lock could not be released.
    ///
    /// Reported as success with a caveat rather than as a failure: the source
    /// is written, and saying otherwise would invite a retry that then fails on
    /// the stuck lock. The caller still has to clear it, because it blocks the
    /// next edit of this object.
    pub still_locked: bool,
}

/// A failure during complete inactive-source replacement or preview.
#[derive(Debug, Error)]
pub enum AdtSourceReplacementError {
    #[error(transparent)]
    Validation(#[from] AdtEditTargetValidationError),
    #[error(transparent)]
    PackageNotAllowed(#[from] PackageAuthorizationError),
    #[error(transparent)]
    StagedByAnother(#[from] StagedWorkError),
    #[error("ADT edit session failed during complete-source replacement: {0}")]
    Session(#[source] AdtEditSessionError),
    #[error("could not read current source while the replacement lock was held: {0}")]
    LockedSourceRead(#[source] AdtSourceReadError),
    #[error("could not read current source for replacement preview: {0}")]
    PreviewSourceRead(#[source] AdtSourceReadError),
    #[error("{source}")]
    Replacement {
        identity: Box<EditableAdtSourceIdentity>,
        source: SourceChangePlanError,
    },
    #[error(
        "complete source was written and unlocked, but SAP's stored source could not be read: {source}"
    )]
    StoredSourceRead {
        identity: Box<EditableAdtSourceIdentity>,
        #[source]
        source: AdtSourceReadError,
    },
    /// The operation failed and its lock could not be released. Wraps the
    /// cause, so the reported code, status, and message are unchanged; only the
    /// hint gains the stuck lock, because that changes the caller's next move.
    #[error(transparent)]
    AbandonedLock(Box<Self>),
}

impl ReportableError for AdtSourceReplacementError {
    fn report(&self) -> Report {
        match self {
            Self::AbandonedLock(cause) => lock_left(cause.report()),
            Self::Validation(error) => error.report(),
            Self::PackageNotAllowed(error) => error.report(),
            Self::StagedByAnother(error) => error.report(),
            Self::Session(error) => error.report_as(
                "edit_source_replacement_lock_failed",
                "edit_source_replacement_write_failed",
            ),
            // A missing include keeps its own code: it is the one read failure
            // with an ordinary cause, and a caller has to be able to tell.
            Self::LockedSourceRead(error @ AdtSourceReadError::IncludeNotFound { .. })
            | Self::PreviewSourceRead(error @ AdtSourceReadError::IncludeNotFound { .. }) => {
                error.report()
            }
            Self::LockedSourceRead(error) => error
                .report()
                .with_code("edit_source_replacement_locked_read_failed"),
            Self::PreviewSourceRead(error) => error
                .report()
                .with_code("edit_source_replacement_preview_read_failed"),
            // The pure planner cannot name the object; this layer validated it.
            Self::Replacement {
                identity,
                source:
                    source @ (SourceChangePlanError::SourceHashMismatch { .. }
                    | SourceChangePlanError::SourceReplacementNoChanges),
            } => identity.read_current_source(source.report()),
            Self::Replacement { source, .. } => source.report(),
            Self::StoredSourceRead { identity, source } => identity
                .reread_after_write(source.report())
                .with_code("edit_source_replacement_verification_failed"),
        }
    }
}

/// Plans a complete inactive-source replacement without locking or writing.
///
/// The preview is based on the inactive source returned at the time of this
/// call. A later write acquires a lock and repeats the source read and plan.
///
/// # Errors
///
/// Returns [`AdtSourceReplacementError`] for validation, source-read, stale
/// revision, blank source, or no-change failures.
pub async fn preview_adt_source_replacement(
    sap: &SapClient,
    policy: &EditPolicy,
    request: &AdtSourceReplacementRequest,
) -> Result<AdtSourceReplacementPreview, AdtSourceReplacementError> {
    let target = validate_replacement_request(sap, policy, request).await?;
    authorize_object_package(
        sap,
        policy,
        &target.identity.name,
        &target.identity.object_uri,
    )
    .await?;
    let identity = target.identity;
    let transport = target.transport;
    let creates_include = target_source(sap, &identity).await? == TargetSource::CreateFirst;
    let original = if creates_include {
        AdtSourceSnapshot::from_parts(String::new(), source_sha256(""), 0)
    } else {
        read_adt_source_by_identity(sap, &identity, AdtVersion::Inactive)
            .await
            .map_err(AdtSourceReplacementError::PreviewSourceRead)?
            .snapshot
    };
    let plan = plan_replacement(&original.source, request, &identity)?;

    Ok(AdtSourceReplacementPreview {
        identity,
        transport,
        creates_include,
        original,
        replacement: AdtSourceSnapshot::from_parts(
            plan.replacement_source,
            plan.replacement_sha256,
            plan.replacement_bytes,
        ),
    })
}

/// Replaces complete inactive source through a guarded ADT lock/read/write cycle.
///
/// This operation only saves inactive source; it never activates the object.
/// The current source is read after locking, the optional expected hash is
/// checked against that locked source, and unlock is attempted after every
/// post-lock outcome. SAP's stored source is re-read after unlock so callers can
/// detect backend normalization.
///
/// # Errors
///
/// Returns [`AdtSourceReplacementError`] for validation, lock/session, stale
/// revision, blank or unchanged source, write, unlock, or verification failures.
pub async fn replace_adt_source_atomically(
    sap: &mut SapClient,
    policy: &EditPolicy,
    request: &AdtSourceReplacementRequest,
) -> Result<AdtSourceReplacementWriteResult, AdtSourceReplacementError> {
    let target = validate_replacement_request(sap, policy, request).await?;
    authorize_object_package(
        sap,
        policy,
        &target.identity.name,
        &target.identity.object_uri,
    )
    .await?;
    // Before the lock, a refusal must not leave a lock behind
    refuse_when_staged_by_another(
        sap,
        StagedWorkTarget {
            object_uri: &target.identity.object_uri,
            object_type: request.object_type.as_str(),
            name: &target.identity.name,
            include: target.identity.include,
        },
        &request.staged_edits,
        request.expected_sha256.is_some(),
    )
    .await?;
    let source = target_source(sap, &target.identity).await?;
    let saved = save_inactive_source_atomically(sap, &target, source, |original| {
        let plan = if request.blank_allowed {
            plan_source_replacement_allowing_blank
        } else {
            plan_source_replacement
        }(
            &original.source,
            &request.replacement_source,
            request.expected_sha256.as_deref(),
        )?;
        Ok(PlannedInactiveSourceChange {
            proposed: AdtSourceSnapshot::from_parts(
                plan.replacement_source,
                plan.replacement_sha256,
                plan.replacement_bytes,
            ),
            metadata: (),
        })
    })
    .await
    .map_err(|error| map_replacement_save_error(error, &target.identity))?;
    let identity = target.identity;
    let transport = target.transport;
    let sap_normalized_source = !same_source(&saved.stored.source, &saved.proposed.source);

    Ok(AdtSourceReplacementWriteResult {
        identity,
        transport,
        original: saved.original,
        replacement: saved.proposed,
        stored: saved.stored,
        sap_normalized_source,
        created_include: source == TargetSource::CreateFirst,
        still_locked: saved.still_locked,
    })
}

/// Whether the include being written has to be created first. Only a class's
/// test-classes include can be missing, so only that one costs a read.
async fn target_source(
    sap: &SapClient,
    identity: &EditableAdtSourceIdentity,
) -> Result<TargetSource, AdtSourceReplacementError> {
    if identity.include != Some(ClassInclude::Testclasses) {
        return Ok(TargetSource::Exists);
    }
    let exists = class_has_include(sap, &identity.object_uri, ClassInclude::Testclasses).await?;
    Ok(if exists {
        TargetSource::Exists
    } else {
        TargetSource::CreateFirst
    })
}

async fn validate_replacement_request(
    sap: &SapClient,
    policy: &EditPolicy,
    request: &AdtSourceReplacementRequest,
) -> Result<ValidatedAdtEditTarget, AdtSourceReplacementError> {
    let target = locate_adt_edit_target(
        sap,
        request.object_type,
        &request.name,
        request.include,
        policy,
        request.transport.as_deref(),
    )
    .await?;
    if !request.blank_allowed && request.replacement_source.trim().is_empty() {
        return Err(AdtSourceReplacementError::Replacement {
            identity: Box::new(target.identity),
            source: SourceChangePlanError::BlankReplacementSource,
        });
    }
    Ok(target)
}

fn plan_replacement(
    original_source: &str,
    request: &AdtSourceReplacementRequest,
    identity: &EditableAdtSourceIdentity,
) -> Result<SourceReplacementPlan, AdtSourceReplacementError> {
    plan_source_replacement(
        original_source,
        &request.replacement_source,
        request.expected_sha256.as_deref(),
    )
    .map_err(|source| AdtSourceReplacementError::Replacement {
        identity: Box::new(identity.clone()),
        source,
    })
}

fn map_replacement_save_error(
    error: InactiveSourceSaveError<SourceChangePlanError>,
    identity: &EditableAdtSourceIdentity,
) -> AdtSourceReplacementError {
    match error {
        InactiveSourceSaveError::AbandonedLock(primary) => {
            AdtSourceReplacementError::AbandonedLock(Box::new(map_replacement_save_error(
                *primary, identity,
            )))
        }
        InactiveSourceSaveError::Session(error) => AdtSourceReplacementError::Session(error),
        InactiveSourceSaveError::LockedSourceRead(error) => {
            AdtSourceReplacementError::LockedSourceRead(error)
        }
        InactiveSourceSaveError::Plan(source) => AdtSourceReplacementError::Replacement {
            identity: Box::new(identity.clone()),
            source,
        },
        InactiveSourceSaveError::StoredSourceRead(source) => {
            AdtSourceReplacementError::StoredSourceRead {
                identity: Box::new(identity.clone()),
                source,
            }
        }
    }
}
