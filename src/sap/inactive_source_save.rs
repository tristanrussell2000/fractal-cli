use crate::source_change::source_sha256;

use super::{
    adt_version::AdtVersion,
    class_include::ClassInclude,
    client::SapClient,
    edit_session::{
        AdtEditSessionError, AdtObjectLock, LockedWorkError, create_class_include,
        read_adt_source_in_stateful_session, with_object_lock, write_adt_source,
    },
    editable_source::{
        AdtSourceReadError, AdtSourceSnapshot, EditableAdtSourceIdentity, ValidatedAdtEditTarget,
        read_adt_source_by_identity,
    },
};

/// A proposed inactive source plus metadata meaningful to its planner.
pub(super) struct PlannedInactiveSourceChange<M> {
    pub(super) proposed: AdtSourceSnapshot,
    pub(super) metadata: M,
}

/// Source snapshots captured around one successful guarded inactive-source save.
pub(super) struct SavedInactiveSourceChange<M> {
    pub(super) original: AdtSourceSnapshot,
    pub(super) proposed: AdtSourceSnapshot,
    pub(super) stored: AdtSourceSnapshot,
    pub(super) metadata: M,
    /// The save landed, but its lock could not be released.
    ///
    /// Not a failure of this operation: the source is written and reporting
    /// otherwise would invite a retry, which would then fail on the very lock
    /// that is stuck. It is carried so the caller can say so, because the lock
    /// blocks the *next* edit and somebody has to clear it.
    pub(super) still_locked: bool,
}

/// Internal save stages mapped into each public workflow's contextual error.
pub(super) enum InactiveSourceSaveError<E> {
    Session(AdtEditSessionError),
    LockedSourceRead(AdtSourceReadError),
    Plan(E),
    StoredSourceRead(AdtSourceReadError),
    /// The operation failed and its lock could not be released. Wraps the
    /// failure that actually caused the operation to stop, so the reported
    /// cause is unchanged; only the advice gains the stuck lock.
    AbandonedLock(Box<Self>),
}

impl<E> InactiveSourceSaveError<E> {
    fn abandoned_if(self, still_locked: bool) -> Self {
        if still_locked {
            Self::AbandonedLock(Box::new(self))
        } else {
            self
        }
    }
}

/// Whether the target's source exists yet. Only a class's test-classes include
/// can be missing; it is created under the same lock as the write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TargetSource {
    Exists,
    CreateFirst,
}

/// Saves one planned inactive source through a lock/read/write/unlock/verify cycle.
///
/// The planner is synchronous because it operates only on the exact source snapshot
/// read under the lock. If both planning or writing and unlock fail, the original
/// operation error wins, carried in [`InactiveSourceSaveError::AbandonedLock`].
pub(super) async fn save_inactive_source_atomically<M, E, F>(
    sap: &mut SapClient,
    target: &ValidatedAdtEditTarget,
    source: TargetSource,
    planner: F,
) -> Result<SavedInactiveSourceChange<M>, InactiveSourceSaveError<E>>
where
    F: FnOnce(&AdtSourceSnapshot) -> Result<PlannedInactiveSourceChange<M>, E>,
{
    let identity = &target.identity;
    let locked = with_object_lock(
        sap,
        &identity.object_uri,
        target.transport.as_deref(),
        async |sap, lock| plan_and_write_while_locked(sap, identity, lock, source, planner).await,
    )
    .await;
    let ((original, change), still_locked) = match locked {
        Ok(released) => (released.value, released.still_locked),
        Err(LockedWorkError::Lock(error)) => return Err(InactiveSourceSaveError::Session(error)),
        Err(LockedWorkError::Work {
            error,
            still_locked,
        }) => return Err(error.abandoned_if(still_locked)),
    };

    let stored = read_adt_source_by_identity(sap, identity, AdtVersion::Inactive)
        .await
        .map(|read| read.snapshot)
        .map_err(|error| {
            InactiveSourceSaveError::StoredSourceRead(error).abandoned_if(still_locked)
        })?;

    Ok(SavedInactiveSourceChange {
        original,
        proposed: change.proposed,
        stored,
        metadata: change.metadata,
        still_locked,
    })
}

async fn plan_and_write_while_locked<M, E, F>(
    sap: &mut SapClient,
    identity: &EditableAdtSourceIdentity,
    lock: &AdtObjectLock,
    source: TargetSource,
    planner: F,
) -> Result<(AdtSourceSnapshot, PlannedInactiveSourceChange<M>), InactiveSourceSaveError<E>>
where
    F: FnOnce(&AdtSourceSnapshot) -> Result<PlannedInactiveSourceChange<M>, E>,
{
    let original = match source {
        TargetSource::Exists => {
            read_adt_source_in_stateful_session(sap, identity, AdtVersion::Inactive)
                .await
                .map(|read| read.snapshot)
                .map_err(InactiveSourceSaveError::LockedSourceRead)?
        }
        // A new include is empty: nothing to read, and nothing for a caller's
        // expected hash to have seen except the empty source.
        TargetSource::CreateFirst => {
            let include = identity.include.unwrap_or(ClassInclude::Testclasses);
            create_class_include(sap, &identity.object_uri, lock, include)
                .await
                .map_err(InactiveSourceSaveError::Session)?;
            AdtSourceSnapshot::from_parts(String::new(), source_sha256(""), 0)
        }
    };
    let change = planner(&original).map_err(InactiveSourceSaveError::Plan)?;
    write_adt_source(sap, identity, lock, &change.proposed.source)
        .await
        .map_err(InactiveSourceSaveError::Session)?;
    Ok((original, change))
}
