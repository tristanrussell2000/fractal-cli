use super::package_authorization::{PackageAuthorizationError, authorize_object_package};
use crate::config::EditPolicy;
use thiserror::Error;

use super::editable_source::{
    AdtEditTargetValidationError, AdtSourceReadError, EditableAdtObjectType,
    EditableAdtSourceIdentity, read_adt_source_by_identity,
};
use super::{
    adt_version::AdtVersion,
    class_include::ClassInclude,
    client::SapClient,
    edit_session::{AdtEditSessionError, lock_left},
    editable_source::{AdtSourceSnapshot, validate_adt_include_edit_target},
    inactive_source_save::{
        InactiveSourceSaveError, PlannedInactiveSourceChange, TargetSource,
        save_inactive_source_atomically,
    },
};
use crate::reportable_error::{Report, ReportableError, Reports};
use crate::source_change::{LineEnding, SourceChangePlanError, plan_patch};

use super::staged_work::{
    StagedEditPolicy, StagedWorkError, StagedWorkTarget, refuse_when_staged_by_another,
};

/// One exact source replacement to preview or perform against an ADT object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdtSourcePatchRequest {
    pub object_type: EditableAdtObjectType,
    pub name: String,
    pub find: String,
    pub replace: String,
    pub expected_sha256: Option<String>,
    pub transport: Option<String>,
    /// What to do about an edit somebody else has staged here: patching it
    /// would make their unactivated change the caller's.
    pub staged_edits: StagedEditPolicy,
    /// Which class stream to patch. `None` means the object's only stream, or
    /// a class's `main`.
    pub include: Option<ClassInclude>,
}

/// A non-mutating patch plan based on the source currently returned by SAP.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdtSourcePatchPreview {
    pub identity: EditableAdtSourceIdentity,
    pub transport: Option<String>,
    pub original: AdtSourceSnapshot,
    pub proposed: AdtSourceSnapshot,
    pub replacements: usize,
    /// Set when the find text matched only after being rewritten to the
    /// source's line endings.
    pub adapted_line_endings: Option<LineEnding>,
}

/// The source versions observed before and after an atomic ADT patch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdtSourcePatchWriteResult {
    pub identity: EditableAdtSourceIdentity,
    pub transport: Option<String>,
    pub original: AdtSourceSnapshot,
    pub proposed: AdtSourceSnapshot,
    pub stored: AdtSourceSnapshot,
    pub replacements: usize,
    /// Set when the find text matched only after being rewritten to the
    /// source's line endings.
    pub adapted_line_endings: Option<LineEnding>,
    /// The write landed, but its lock could not be released.
    ///
    /// Reported as success with a caveat rather than as a failure: the source
    /// is written, and saying otherwise would invite a retry that then fails on
    /// the stuck lock. The caller still has to clear it, because it blocks the
    /// next edit of this object.
    pub still_locked: bool,
}

/// A failure during the guarded ADT lock/read/patch/write/unlock workflow.
#[derive(Debug, Error)]
pub enum AdtSourcePatchError {
    #[error(transparent)]
    Validation(#[from] AdtEditTargetValidationError),
    #[error(transparent)]
    PackageNotAllowed(#[from] PackageAuthorizationError),
    #[error(transparent)]
    Session(#[from] AdtEditSessionError),
    #[error(transparent)]
    StagedByAnother(#[from] StagedWorkError),
    #[error("could not read the current editable source while its ADT lock was held: {0}")]
    LockedSourceRead(#[source] AdtSourceReadError),
    #[error("could not read the current editable source for a patch preview: {0}")]
    PreviewSourceRead(#[source] AdtSourceReadError),
    #[error("{source}")]
    Patch {
        identity: Box<EditableAdtSourceIdentity>,
        source: SourceChangePlanError,
    },
    #[error(
        "the patched source was written, but SAP's stored source could not be re-read: {source}"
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

impl Reports for AdtSourcePatchError {
    fn to_report(&self) -> Report {
        match self {
            Self::AbandonedLock(cause) => lock_left(cause.report()),
            Self::Validation(error) => error.report(),
            Self::PackageNotAllowed(error) => error.report(),
            Self::Session(error) => error.report(),
            Self::StagedByAnother(error) => error.report(),
            // A missing include keeps its own code: it is the one read failure
            // with an ordinary cause, and a caller has to be able to tell.
            Self::LockedSourceRead(error @ AdtSourceReadError::IncludeNotFound { .. })
            | Self::PreviewSourceRead(error @ AdtSourceReadError::IncludeNotFound { .. }) => {
                error.report()
            }
            Self::LockedSourceRead(error) => {
                error.report().with_code("edit_locked_source_read_failed")
            }
            Self::PreviewSourceRead(error) => {
                error.report().with_code("edit_preview_source_read_failed")
            }
            // The pure planner cannot name the object, so the operation error —
            // the layer that validated the identity — adds the exact command
            // that produces a usable anchor or a current revision hash.
            Self::Patch {
                identity,
                source:
                    source @ (SourceChangePlanError::AnchorNotFound
                    | SourceChangePlanError::AnchorAmbiguous { .. }
                    | SourceChangePlanError::SourceHashMismatch { .. }),
            } => identity.read_current_source(source.report()),
            Self::Patch { source, .. } => source.report(),
            Self::StoredSourceRead { identity, source } => identity
                .reread_after_write(source.report())
                .with_code("edit_source_verification_failed"),
        }
    }
}

/// Applies one exact literal patch while holding a native ADT object lock.
///
/// The current editable source is read only after the lock is acquired. An
/// expected SHA-256 is therefore optional: when supplied it provides an
/// explicit stale-read check, while ordinary callers can safely patch the
/// locked source without carrying revision state between commands.
///
/// Unlock is attempted after every operation that follows successful lock
/// acquisition. If both the operation and unlock fail, the operation error is
/// returned because it is the primary cause. After a successful write and
/// unlock, the source is fetched again so the returned hash describes what SAP
/// actually stored, including any normalization performed by the backend.
///
/// # Errors
///
/// Returns [`AdtSourcePatchError`] for identity or namespace validation,
/// lock/session failures, stale revisions, unsafe patch anchors, source writes,
/// unlock failures, or failed post-write verification.
pub async fn patch_adt_source_atomically(
    sap: &mut SapClient,
    policy: &EditPolicy,
    request: &AdtSourcePatchRequest,
) -> Result<AdtSourcePatchWriteResult, AdtSourcePatchError> {
    let target = validate_adt_include_edit_target(
        request.object_type,
        &request.name,
        request.include,
        policy,
        request.transport.as_deref(),
    )?;
    authorize_object_package(
        sap,
        policy,
        &target.identity.name,
        &target.identity.object_uri,
    )
    .await?;
    // Before the lock, so a refusal leaves none behind.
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
    let saved = save_inactive_source_atomically(sap, &target, TargetSource::Exists, |original| {
        let expected_sha256 = request
            .expected_sha256
            .as_deref()
            .unwrap_or(&original.sha256);
        let plan = plan_patch(
            &original.source,
            &request.find,
            &request.replace,
            expected_sha256,
        )?;
        Ok(PlannedInactiveSourceChange {
            proposed: AdtSourceSnapshot::from_parts(
                plan.updated_source,
                plan.updated_sha256,
                plan.updated_bytes,
            ),
            metadata: (plan.replacements, plan.adapted_line_endings),
        })
    })
    .await
    .map_err(|error| map_patch_save_error(error, &target.identity))?;
    let identity = target.identity;
    let transport = target.transport;

    Ok(AdtSourcePatchWriteResult {
        identity,
        transport,
        original: saved.original,
        proposed: saved.proposed,
        stored: saved.stored,
        replacements: saved.metadata.0,
        adapted_line_endings: saved.metadata.1,
        still_locked: saved.still_locked,
    })
}

/// Plans one exact source patch without locking, writing, or activating.
///
/// The preview is based on the inactive source requested at the time of this
/// call. A later write still acquires a lock and repeats the read and planning
/// steps, so preview success is not a promise that a subsequent patch can be
/// applied unchanged.
///
/// # Errors
///
/// Returns [`AdtSourcePatchError`] for identity or namespace validation,
/// source reads, stale revisions, or unsafe patch anchors.
pub async fn preview_adt_source_patch(
    sap: &SapClient,
    policy: &EditPolicy,
    request: &AdtSourcePatchRequest,
) -> Result<AdtSourcePatchPreview, AdtSourcePatchError> {
    let target = validate_adt_include_edit_target(
        request.object_type,
        &request.name,
        request.include,
        policy,
        request.transport.as_deref(),
    )?;
    authorize_object_package(
        sap,
        policy,
        &target.identity.name,
        &target.identity.object_uri,
    )
    .await?;
    let identity = target.identity;
    let transport = target.transport;
    let original = read_adt_source_by_identity(sap, &identity, AdtVersion::Inactive)
        .await
        .map_err(AdtSourcePatchError::PreviewSourceRead)?;
    let expected_sha256 = request
        .expected_sha256
        .as_deref()
        .unwrap_or(&original.snapshot.sha256);
    let plan = plan_patch(
        &original.snapshot.source,
        &request.find,
        &request.replace,
        expected_sha256,
    )
    .map_err(|source| AdtSourcePatchError::Patch {
        identity: Box::new(identity.clone()),
        source,
    })?;

    Ok(AdtSourcePatchPreview {
        identity,
        transport,
        original: original.snapshot,
        proposed: AdtSourceSnapshot::from_parts(
            plan.updated_source,
            plan.updated_sha256,
            plan.updated_bytes,
        ),
        replacements: plan.replacements,
        adapted_line_endings: plan.adapted_line_endings,
    })
}

fn map_patch_save_error(
    error: InactiveSourceSaveError<SourceChangePlanError>,
    identity: &EditableAdtSourceIdentity,
) -> AdtSourcePatchError {
    match error {
        InactiveSourceSaveError::AbandonedLock(primary) => {
            AdtSourcePatchError::AbandonedLock(Box::new(map_patch_save_error(*primary, identity)))
        }
        InactiveSourceSaveError::Session(error) => AdtSourcePatchError::Session(error),
        InactiveSourceSaveError::LockedSourceRead(error) => {
            AdtSourcePatchError::LockedSourceRead(error)
        }
        InactiveSourceSaveError::Plan(source) => AdtSourcePatchError::Patch {
            identity: Box::new(identity.clone()),
            source,
        },
        InactiveSourceSaveError::StoredSourceRead(source) => {
            AdtSourcePatchError::StoredSourceRead {
                identity: Box::new(identity.clone()),
                source,
            }
        }
    }
}
