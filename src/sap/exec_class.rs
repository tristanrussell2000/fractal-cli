use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};
use thiserror::Error;

use super::{
    adt_version::AdtVersion,
    class_run::{ClassRunError, run_class},
    client::{SapClient, SapClientError},
    editable_source::EditableAdtObjectType,
    object_creation::{AdtObjectCreationError, AdtObjectCreationRequest, create_adt_object},
    object_source::{ByteRangeOptions, ObjectSourceError, get_source, resolve_source_target},
    repository_kind::{CLASSES, uri_under},
    source_activation::{
        AdtSourceActivationError, AdtSourceActivationRequest, activate_adt_source,
    },
    source_replace::{
        AdtSourceReplacementError, AdtSourceReplacementRequest, replace_adt_source_atomically,
    },
    staged_work::StagedEditPolicy,
};
use crate::config::{EditPolicy, TEMPORARY_PACKAGE};
use crate::reportable_error::{Report, ReportableError};
use crate::source_change::same_source;

const NAME_PREFIX: &str = "ZCL_FRACTAL_EXEC_";
const MAX_CLASS_NAME: usize = 30;
const DESCRIPTION: &str = "Fractal generated executor - rewritten per run";
/// The reported code for an activation with no pending change to activate.
const NOTHING_TO_ACTIVATE: &str = "edit_activation_no_inactive_source";
/// The reported code for a create whose object is already there.
const ALREADY_EXISTS: &str = "edit_create_object_exists";

#[derive(Debug, Error)]
pub enum ExecClassError {
    #[error("could not create the executor class: {0}")]
    Create(#[from] AdtObjectCreationError),
    #[error("could not write the executor class: {0}")]
    Write(#[from] AdtSourceReplacementError),
    #[error("the generated ABAP did not activate: {0}")]
    Activate(#[from] AdtSourceActivationError),
    #[error("{0}")]
    Run(#[from] ClassRunError),
    #[error("could not open a new ADT session: {0}")]
    Session(#[source] SapClientError),
    #[error("could not read back the executor's active source: {0}")]
    ReadBack(Box<ObjectSourceError>),
}

impl ReportableError for ExecClassError {
    fn report(&self) -> Report {
        match self {
            // These suggest reading or checking the generated class, which the
            // caller never named.
            Self::Create(error) => error.report().without_command(),
            Self::Write(error) => error.report().without_command(),
            Self::Activate(error) => error.report().without_command(),
            Self::ReadBack(error) => error.report().without_command(),
            Self::Run(error) => error.report(),
            Self::Session(error) => error.report().with_code("exec_class_session_failed"),
        }
    }
}

/// The executor class this user owns.
///
/// Repository names are global — the package does not scope them — so a shared
/// name would be one mutable object for every developer on the system, and the
/// failure is that one user runs another's generated code.
#[must_use]
pub fn executor_class_name(username: &str) -> String {
    let mut name = String::from(NAME_PREFIX);
    for character in username.chars() {
        if name.len() == MAX_CLASS_NAME {
            break;
        }
        if character.is_ascii_alphanumeric() {
            name.push(character.to_ascii_uppercase());
        } else {
            name.push('_');
        }
    }
    name
}

/// Writes the source into this user's executor class, activates it, and runs it.
///
/// The class is left in place afterwards. Creating and deleting it each time
/// costs three times as much, and what is left behind is spent: every generated
/// statement is a compare-and-swap, so running it again does nothing.
///
/// # Errors
///
/// Returns [`ExecClassError`] when the class cannot be written, does not
/// activate — a syntax error in the generated ABAP shows up here, before
/// anything runs — or fails to run.
pub async fn run_generated_source(
    sap: &mut SapClient,
    username: &str,
    source: String,
) -> Result<String, ExecClassError> {
    let name = executor_class_name(username);
    // The executor lives in $TMP: local, non-transportable, and outside any
    // package allowlist the profile sets for real edits.
    let policy = EditPolicy {
        customer_namespaces: vec!["Z*".to_owned()],
        edit_packages: None,
        allow_temporary_package: true,
    };

    let uri = uri_under(CLASSES, &name);
    let write = AdtSourceReplacementRequest {
        object_type: EditableAdtObjectType::Class,
        name: name.clone(),
        replacement_source: source.clone(),
        expected_sha256: None,
        transport: None,
        // Fractal owns this class and rewrites it every run; there is no
        // colleague's work to protect here.
        staged_edits: StagedEditPolicy::Overwrite,
        include: None,
        blank_allowed: false,
    };

    // Create first, and treat "already exists" as the steady state. The
    // opposite order looks cheaper but is not usable: writing to a class that
    // does not exist answers 404, and inside the same ADT session that 404
    // makes SAP reject the read-back of the class the create then makes.
    if let Err(error) = create_adt_object(
        sap,
        &policy,
        &AdtObjectCreationRequest {
            object_type: EditableAdtObjectType::Class,
            name: name.clone(),
            package: TEMPORARY_PACKAGE.to_owned(),
            description: DESCRIPTION.to_owned(),
            transport: None,
        },
    )
    .await
        && error.code() != ALREADY_EXISTS
    {
        return Err(error.into());
    }

    replace_adt_source_atomically(sap, &policy, &write).await?;

    if let Err(error) = activate_adt_source(
        sap,
        &policy,
        &AdtSourceActivationRequest {
            object_type: EditableAdtObjectType::Class,
            name: name.clone(),
            transport: None,
        },
        None,
    )
    .await
    {
        // Writing source identical to what is already active creates no
        // inactive version, so there is nothing to activate. That is the normal
        // case for a repeated command, not a failure — the executor already
        // holds the statement we want to run.
        if error.code() != NOTHING_TO_ACTIVATE || !active_source_matches(sap, &uri, &source).await?
        {
            return Err(error.into());
        }
    }

    Ok(run_class(sap, &name).await?.output)
}

/// Runs the executor again in a new session, without rewriting or reactivating.
///
/// A class created in a session is not runnable through the console endpoint
/// **in that same session** — SAP answers 200 with "does not implement" — while
/// a new session runs it at once. Measured: retrying in the same session never
/// succeeds, and a fresh session succeeds immediately, so this is session
/// state rather than something that settles with time.
///
/// Only the run is repeated. Nothing is written or activated twice.
///
/// # Errors
///
/// Returns [`ExecClassError`] when the session cannot be restarted or the run
/// fails.
pub async fn rerun_executor(sap: &mut SapClient, username: &str) -> Result<String, ExecClassError> {
    sap.restart_session()
        .await
        .map_err(ExecClassError::Session)?;
    Ok(run_class(sap, &executor_class_name(username)).await?.output)
}

/// Whether the executor's active source is already what was written.
///
/// # Errors
///
/// Returns [`ExecClassError`] when the source cannot be read.
async fn active_source_matches(
    sap: &SapClient,
    uri: &str,
    expected: &str,
) -> Result<bool, ExecClassError> {
    let target = resolve_source_target(uri, None)
        .map_err(|source| ExecClassError::ReadBack(Box::new(source)))?;
    let active = get_source(
        sap,
        &target,
        AdtVersion::Active,
        ByteRangeOptions::default(),
    )
    .await
    .map_err(|source| ExecClassError::ReadBack(Box::new(source)))?;
    Ok(same_source(&active.content, expected))
}

static RUN_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// A token unique to one write, compiled into the executor and echoed back.
pub(super) fn new_run_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    let sequence = RUN_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let digest = Sha256::digest(format!("{}-{nanos}-{sequence}", std::process::id()));
    digest.iter().take(8).fold(String::new(), |mut id, byte| {
        let _ = write!(id, "{byte:02x}");
        id
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_executor_class_is_not_suggested_to_the_caller() {
        let error = AdtObjectCreationError::Verification {
            identity: Box::new(crate::sap::adt_object_identity::AdtObjectIdentity {
                object_type: crate::sap::object_family::AdtObjectFamily::Source(
                    EditableAdtObjectType::Class,
                ),
                name: executor_class_name("developer"),
                object_uri: "/sap/bc/adt/oo/classes/zcl_fractal_exec_developer".to_owned(),
                source_uri: None,
            }),
            source: SapClientError::Network {
                url: "https://sap.example".to_owned(),
                message: "timed out".to_owned(),
            },
        };
        assert!(error.suggested_command().is_some());
        assert_eq!(ExecClassError::from(error).suggested_command(), None);
    }

    #[test]
    fn names_the_class_after_the_user() {
        assert_eq!(
            executor_class_name("developer"),
            "ZCL_FRACTAL_EXEC_DEVELOPER"
        );
    }

    #[test]
    fn keeps_the_name_inside_the_abap_limit() {
        let name = executor_class_name("A_VERY_LONG_USER_NAME_INDEED");
        assert_eq!(name.len(), MAX_CLASS_NAME);
        assert!(name.starts_with(NAME_PREFIX));
    }

    #[test]
    fn replaces_characters_a_name_cannot_hold() {
        assert_eq!(executor_class_name("a.b-c"), "ZCL_FRACTAL_EXEC_A_B_C");
    }
}
