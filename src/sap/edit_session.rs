use reqwest::header::{HeaderMap, HeaderValue};
use thiserror::Error;

use super::{
    adt_version::AdtVersion,
    class_include::ClassInclude,
    client::{SapClient, SapClientError},
    editable_source::{
        AdtSourceReadError, AdtSourceReadResult, EditableAdtObjectType, EditableAdtSourceIdentity,
        read_adt_source,
    },
    transport_check::{TransportRefusal, explain_refusal, is_transport_refusal},
};
use crate::reportable_error::{Report, ReportableError};
use crate::source_change::LineEnding;

const STATEFUL_SESSION_HEADER: &str = "X-sap-adt-sessiontype";
const LOCK_RESULT_MEDIA_TYPE: &str =
    "application/vnd.sap.as+xml; charset=UTF-8; dataname=com.sap.adt.lock.Result";
const CLASS_INCLUDE_MEDIA_TYPE: &str = "application/vnd.sap.adt.oo.classincludes+xml";

/// The code of every write SAP refused over its transport, whichever step it was.
pub const TRANSPORT_REFUSED: &str = "edit_transport_refused";

/// A failure in the reusable native ADT lock/write/unlock session machinery.
#[derive(Debug, Error)]
pub enum AdtEditSessionError {
    #[error("could not acquire an ADT edit lock: {source}")]
    LockFailed {
        transport: Option<String>,
        refusal: Option<Box<TransportRefusal>>,
        #[source]
        source: SapClientError,
    },
    #[error("SAP returned an edit lock response without a lock handle: {response_excerpt}")]
    LockHandleMissing { response_excerpt: String },
    #[error("could not write source through its ADT lock: {source}")]
    SourceWriteFailed {
        transport: Option<String>,
        refusal: Option<Box<TransportRefusal>>,
        #[source]
        source: SapClientError,
    },
    #[error("the ADT object lock could not be released: {0}")]
    UnlockFailed(#[source] SapClientError),
    #[error("could not create the class's {} include: {source}", include.as_str())]
    IncludeCreateFailed {
        include: ClassInclude,
        transport: Option<String>,
        refusal: Option<Box<TransportRefusal>>,
        #[source]
        source: SapClientError,
    },
}

impl AdtEditSessionError {
    /// Whether SAP may hold a lock this client has no handle for: the lock
    /// request never got its answer, or the answer named no handle.
    const fn lock_may_be_held(&self) -> bool {
        matches!(
            self,
            Self::LockFailed {
                source: SapClientError::Network { .. },
                ..
            } | Self::LockHandleMissing { .. }
        )
    }

    /// Whether SAP refused this over the transport named, or the lack of one.
    #[must_use]
    pub fn is_transport_refusal(&self) -> bool {
        match self {
            Self::LockFailed { source, .. }
            | Self::SourceWriteFailed { source, .. }
            | Self::IncludeCreateFailed { source, .. } => is_transport_refusal(source),
            Self::LockHandleMissing { .. } | Self::UnlockFailed(_) => false,
        }
    }
}

impl ReportableError for AdtEditSessionError {
    fn report(&self) -> Report {
        match self {
            Self::LockFailed {
                transport,
                refusal,
                source,
            } => {
                let mut refused = source.report();
                if let Some(hint) = transport_failure_hint(transport.as_deref(), source)
                    .or_else(|| lock_refusal_hint(source).map(str::to_owned))
                {
                    refused = refused.with_hint(hint);
                }
                refused_over(
                    source,
                    refusal.as_deref(),
                    refused.with_code("edit_lock_failed"),
                )
            }
            Self::LockHandleMissing { .. } => Report::new("edit_lock_response_invalid").with_hint(
                "SAP accepted the lock request but returned an unexpected ADT lock payload.",
            ),
            Self::SourceWriteFailed {
                transport,
                refusal,
                source,
            } => source.unless_answer_lost(
                refused_over(
                    source,
                    refusal.as_deref(),
                    write_refused(source, transport.as_deref())
                        .with_code("edit_source_write_failed"),
                ),
                "The source was not written.",
            ),
            Self::IncludeCreateFailed {
                transport,
                refusal,
                source,
                ..
            } => refused_over(
                source,
                refusal.as_deref(),
                write_refused(source, transport.as_deref()).with_code("edit_include_create_failed"),
            ),
            Self::UnlockFailed(source) => lock_left(Report {
                hint: None,
                ..source.report().with_code("edit_unlock_failed")
            }),
        }
    }
}

fn write_refused(source: &SapClientError, transport: Option<&str>) -> Report {
    let report = source.report();
    let line_too_long = sap_error_message(source)
        .is_some_and(|message| message.contains("exceeds 255 characters"))
        .then(|| {
            "Break the line SAP names. It stops at the first one, so check for others.".to_owned()
        });
    match transport_failure_hint(transport, source).or(line_too_long) {
        Some(hint) => report.with_hint(hint),
        None => report,
    }
}

/// What SAP's reason for refusing a lock means. SAP sends no code for either,
/// so the message is matched.
fn lock_refusal_hint(source: &SapClientError) -> Option<&'static str> {
    let message = sap_error_message(source)?;
    if message.contains("currently editing") {
        Some(
            "SAP names the user holding it. If that is you, it is an editor you have open, another command still running, or a Fractal command that lost its session: SAP frees that last one when the session times out (30 minutes by default). Otherwise ask them to leave the object.",
        )
    } else if message.contains("enhanced objects") {
        Some(
            "ADT cannot edit an enhanced object. Change it in SAP GUI, in SE24 or SE80 for example.",
        )
    } else {
        None
    }
}

/// A refused request, under the transport's code when that is why.
fn refused_over(
    source: &SapClientError,
    refusal: Option<&TransportRefusal>,
    refused: Report,
) -> Report {
    let refused = if is_transport_refusal(source) {
        refused.with_code(TRANSPORT_REFUSED)
    } else {
        refused
    };
    TransportRefusal::explain(refusal, refused)
}

impl AdtEditSessionError {
    /// The report, under the operation's own codes for its lock and its write.
    pub(super) fn report_as(
        &self,
        lock_failed: &'static str,
        write_failed: &'static str,
    ) -> Report {
        let report = self.report();
        match self {
            _ if self.is_transport_refusal() => report,
            Self::LockFailed { .. } | Self::LockHandleMissing { .. } => {
                report.with_code(lock_failed)
            }
            Self::SourceWriteFailed { .. } => report.with_code(write_failed),
            Self::UnlockFailed(_) | Self::IncludeCreateFailed { .. } => report,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct AdtObjectLock {
    handle: String,
    transport: Option<String>,
}

impl AdtObjectLock {
    /// The handle SAP requires on every request made under this lock.
    pub(super) fn handle(&self) -> &str {
        &self.handle
    }

    /// The transport the lock was taken under, which write requests repeat.
    pub(super) fn transport(&self) -> Option<&str> {
        self.transport.as_deref()
    }
}

/// The report of an error whose lock outlived it: the cause's, with the lock
/// added to its advice, because a retry would fail on the lock instead.
#[must_use]
pub fn lock_left(cause: Report) -> Report {
    let lock = "Releasing its lock failed, and so did logging the SAP session off, so the object is still locked until SAP times the session out (30 minutes by default) or the lock is cleared in SM12; a retry before then fails on the lock rather than the original cause.";
    let hint = cause
        .hint
        .as_ref()
        .map_or_else(|| lock.to_owned(), |hint| format!("{hint} {lock}"));
    cause.with_hint(hint)
}

/// An operation's error, as [`with_object_lock`] returns it: a lock that was
/// not taken is one, and one whose lock outlived it says so.
pub(super) trait LockedError: From<AdtEditSessionError> {
    /// Wraps the failure that stopped the operation.
    fn abandoned_lock(cause: Box<Self>) -> Self;

    fn abandoned_if(self, still_locked: bool) -> Self {
        if still_locked {
            Self::abandoned_lock(Box::new(self))
        } else {
            self
        }
    }
}

/// What came back from work done under [`with_object_lock`].
pub(super) struct Released<T> {
    pub(super) value: T,
    /// SAP still holds the lock: neither the unlock nor a logoff released it.
    pub(super) still_locked: bool,
}

/// Locks an object, runs `work` under the lock, and releases it whatever the
/// work returned.
///
/// The only way an operation in this crate holds an object lock. A lock request
/// whose answer was lost, and an unlock SAP refuses, both end in a logoff,
/// because a logoff releases every lock of the session; whether the lock really
/// went is then checked from the new session rather than assumed.
///
/// **The transport is not named on the lock**, only recorded for the write to
/// repeat as `corrNr`. This is what Eclipse does, and it is the difference
/// between editing a class whose components sit in several tasks and not being
/// able to edit it at all: naming a transport on the lock makes SAP check the
/// whole object's task membership first, and it refuses with "object
/// components locked in different tasks" when a colleague — or you, earlier —
/// put another method in a task under a different request. The write still
/// names the transport, so the change is still recorded against it.
pub(super) async fn with_object_lock<T, E: LockedError>(
    sap: &mut SapClient,
    object_uri: &str,
    transport: Option<&str>,
    work: impl AsyncFnOnce(&mut SapClient, &AdtObjectLock) -> Result<T, E>,
) -> Result<Released<T>, E> {
    let lock = lock_object(sap, object_uri, transport, None).await?;
    let outcome = work(sap, &lock).await;
    let still_locked = release_or_log_off(sap, object_uri, &lock).await.is_err();
    match outcome {
        Ok(value) => Ok(Released {
            value,
            still_locked,
        }),
        Err(error) => Err(error.abandoned_if(still_locked)),
    }
}

/// Releases a lock. When SAP refuses, logs the session off and checks from a
/// new session that the lock went with it; the unlock's error is returned only
/// when it did not.
pub(super) async fn release_or_log_off(
    sap: &mut SapClient,
    object_uri: &str,
    lock: &AdtObjectLock,
) -> Result<(), AdtEditSessionError> {
    let Err(error) = release_adt_object_lock(sap, object_uri, lock).await else {
        return Ok(());
    };
    let Ok(logged_off) = sap.restart_session().await else {
        return Err(error);
    };
    // Whether the new session can take the lock, releasing it again if so.
    let free = match request_adt_object_lock(sap, object_uri, None).await {
        Ok(response) => {
            let released = match into_lock(&response, None) {
                Ok(lock) => release_adt_object_lock(sap, object_uri, &lock)
                    .await
                    .is_ok(),
                Err(_) => false,
            };
            if !released {
                let _ = sap.restart_session().await;
            }
            Some(true)
        }
        // Of an object that no longer exists, SAP answers a lock with 404 and
        // says nothing about the name, so the logoff's answer has to stand.
        Err(error) if error.is_not_found() => None,
        Err(_) => Some(false),
    };
    if free.unwrap_or(logged_off) {
        Ok(())
    } else {
        Err(error)
    }
}

/// Sends the lock request; `named` is the transport named on the lock itself.
///
/// When SAP may have granted the lock without this client learning its handle
/// — the answer timed out, was cut off, or had no handle — the session is
/// logged off, which releases whatever it was granted.
async fn lock_object(
    sap: &mut SapClient,
    object_uri: &str,
    transport: Option<&str>,
    named: Option<&str>,
) -> Result<AdtObjectLock, AdtEditSessionError> {
    let result = match request_adt_object_lock(sap, object_uri, named).await {
        Ok(response) => into_lock(&response, transport),
        Err(source) => Err(AdtEditSessionError::LockFailed {
            refusal: explain_refusal(
                sap,
                object_uri,
                transport,
                &source,
                stateful_session_headers(),
            )
            .await,
            transport: transport.map(str::to_owned),
            source,
        }),
    };
    if result
        .as_ref()
        .is_err_and(AdtEditSessionError::lock_may_be_held)
    {
        let _ = sap.restart_session().await;
    }
    result
}

fn into_lock(
    response: &str,
    transport: Option<&str>,
) -> Result<AdtObjectLock, AdtEditSessionError> {
    let handle =
        parse_lock_handle(response).ok_or_else(|| AdtEditSessionError::LockHandleMissing {
            response_excerpt: response.chars().take(400).collect(),
        })?;
    Ok(AdtObjectLock {
        handle,
        transport: transport.map(str::to_owned),
    })
}

async fn release_adt_object_lock(
    sap: &mut SapClient,
    object_uri: &str,
    lock: &AdtObjectLock,
) -> Result<(), AdtEditSessionError> {
    sap.post_text_without_change(
        object_uri,
        &[("_action", "UNLOCK"), ("lockHandle", &lock.handle)],
        None,
        stateful_session_headers(),
    )
    .await
    .map(|_| ())
    .map_err(AdtEditSessionError::UnlockFailed)
}

/// Records an object against a transport by locking it with `corrNr` and
/// letting go again.
///
/// The one place the transport *is* named on the lock, because here the naming
/// is the whole point: there is no write afterwards to carry it.
pub(super) async fn attach_adt_object_to_transport(
    sap: &mut SapClient,
    object_uri: &str,
    transport: &str,
) -> Result<(), AdtEditSessionError> {
    let lock = lock_object(sap, object_uri, Some(transport), Some(transport)).await?;
    release_or_log_off(sap, object_uri, &lock).await
}

/// Writes LF `source` with the line endings its object is stored with.
pub(super) async fn write_adt_source(
    sap: &mut SapClient,
    identity: &EditableAdtSourceIdentity,
    lock: &AdtObjectLock,
    source: &str,
    line_ending: LineEnding,
) -> Result<(), AdtEditSessionError> {
    let mut headers = stateful_session_headers();
    headers.insert(
        "Content-Type",
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    let mut query = vec![("lockHandle", lock.handle.as_str())];
    if let Some(transport) = &lock.transport {
        query.push(("corrNr", transport));
    }
    match sap
        .put_text(
            &identity.source_uri,
            &query,
            &line_ending.restore(source),
            headers,
        )
        .await
    {
        Ok(_) => Ok(()),
        Err(source) => Err(AdtEditSessionError::SourceWriteFailed {
            refusal: explain_refusal(
                sap,
                &identity.source_uri,
                lock.transport(),
                &source,
                stateful_session_headers(),
            )
            .await,
            transport: lock.transport.clone(),
            source,
        }),
    }
}

/// Creates one of a class's includes under the class's lock.
///
/// Only the test-classes include can be missing: the other four exist from the
/// moment a class is created. Writing to it before it exists is a 500, so it is
/// created first. SAP answers 200 with an empty body, and the new include
/// reads back empty. Creating it also stages `main`, with unchanged text, as a
/// header change.
pub(super) async fn create_class_include(
    sap: &mut SapClient,
    class_uri: &str,
    lock: &AdtObjectLock,
    include: ClassInclude,
) -> Result<(), AdtEditSessionError> {
    let mut headers = stateful_session_headers();
    headers.insert(
        "Content-Type",
        HeaderValue::from_static(CLASS_INCLUDE_MEDIA_TYPE),
    );
    let mut query = vec![("lockHandle", lock.handle.as_str())];
    if let Some(transport) = &lock.transport {
        query.push(("corrNr", transport));
    }
    let body = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><class:abapClassInclude xmlns:class="http://www.sap.com/adt/oo/classes" xmlns:adtcore="http://www.sap.com/adt/core" adtcore:name="dummy" class:includeType="{}"/>"#,
        include.as_str()
    );
    match sap
        .post_text(
            &format!("{}/includes", class_uri.trim_end_matches('/')),
            &query,
            Some(&body),
            headers,
        )
        .await
    {
        Ok(_) => Ok(()),
        Err(source) => Err(AdtEditSessionError::IncludeCreateFailed {
            include,
            refusal: explain_refusal(
                sap,
                class_uri,
                lock.transport(),
                &source,
                stateful_session_headers(),
            )
            .await,
            transport: lock.transport.clone(),
            source,
        }),
    }
}

pub(super) async fn read_adt_source_in_stateful_session(
    sap: &SapClient,
    identity: &EditableAdtSourceIdentity,
    version: AdtVersion,
) -> Result<AdtSourceReadResult, AdtSourceReadError> {
    // Under its lock, asking for a function module's inactive version when it
    // has none makes SAP drop the lock, and the next write is refused as "not
    // locked". Without `version` SAP answers with the inactive version where
    // there is one and the active otherwise, which is the same answer.
    let version_named = !(version == AdtVersion::Inactive
        && identity.object_type == EditableAdtObjectType::FunctionModule);
    read_adt_source(
        sap,
        identity,
        version,
        stateful_session_headers(),
        version_named,
    )
    .await
}

async fn request_adt_object_lock(
    sap: &mut SapClient,
    object_uri: &str,
    transport: Option<&str>,
) -> Result<String, SapClientError> {
    let mut headers = stateful_session_headers();
    headers.insert("Accept", HeaderValue::from_static(LOCK_RESULT_MEDIA_TYPE));
    let mut query = vec![("_action", "LOCK"), ("accessMode", "MODIFY")];
    if let Some(transport) = transport {
        query.push(("corrNr", transport));
    }
    sap.post_text_without_change(object_uri, &query, None, headers)
        .await
}

/// The header that keeps a request in the same stateful ADT session as its lock.
pub(super) fn stateful_session_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
        STATEFUL_SESSION_HEADER,
        HeaderValue::from_static("stateful"),
    );
    headers
}

fn transport_failure_hint(transport: Option<&str>, error: &SapClientError) -> Option<String> {
    let existing = transport_request_from_sap_error(error)?;
    match transport {
        None => Some(format!(
            "SAP reports that the object belongs to transport {existing}. Retry with --transport {existing} if that is the intended parent change request."
        )),
        Some(requested) if requested.eq_ignore_ascii_case(&existing) => Some(format!(
            "SAP still refused transport {existing}. Confirm that it is the parent change request rather than a task and that your user may write to it."
        )),
        Some(requested) => Some(format!(
            "SAP reports that the object belongs to transport {existing}, not the requested transport {requested}. Use the correct parent request or reassign the object in SAP."
        )),
    }
}

fn transport_request_from_sap_error(error: &SapClientError) -> Option<String> {
    let message = sap_error_message(error)?.to_ascii_uppercase();
    if !message.contains("LOCKED") {
        return None;
    }
    ["REQUEST ", "TRANSPORT "].into_iter().find_map(|marker| {
        let after_marker = message.split_once(marker)?.1;
        let candidate = after_marker
            .chars()
            .take_while(char::is_ascii_alphanumeric)
            .collect::<String>();
        (!candidate.is_empty()).then_some(candidate)
    })
}

fn sap_error_message(error: &SapClientError) -> Option<&str> {
    match error {
        SapClientError::Http { message, .. } => Some(message),
        _ => None,
    }
}

fn parse_lock_handle(response: &str) -> Option<String> {
    let document = roxmltree::Document::parse(response).ok()?;
    document.descendants().find_map(|node| {
        if !node.is_element() {
            return None;
        }
        if node.tag_name().name().eq_ignore_ascii_case("LOCK_HANDLE") {
            return node
                .text()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned);
        }
        node.attributes().find_map(|attribute| {
            attribute
                .name()
                .eq_ignore_ascii_case("lockHandle")
                .then(|| attribute.value().trim())
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
        })
    })
}

#[cfg(test)]
mod tests {
    use reqwest::StatusCode;

    use super::*;
    use crate::sap::client::SapHttpErrorKind;

    fn unreachable() -> SapClientError {
        SapClientError::Network {
            url: "https://sap.example".to_owned(),
            message: "timed out".to_owned(),
        }
    }

    #[test]
    fn a_write_that_never_reached_sap_suggests_checking_the_connection() {
        let error = AdtEditSessionError::SourceWriteFailed {
            transport: None,
            refusal: None,
            source: unreachable(),
        };
        assert_eq!(
            error.suggested_command().as_deref(),
            Some("fractal system test")
        );
    }

    #[test]
    fn a_lock_failure_says_what_stopped_it() {
        let lock_failed = |source| AdtEditSessionError::LockFailed {
            transport: None,
            refusal: None,
            source,
        };
        let refused = |status, message: &str| {
            lock_failed(SapClientError::Http {
                kind: SapHttpErrorKind::Other,
                status,
                url: "https://sap.example".to_owned(),
                message: message.to_owned(),
            })
            .hint()
            .unwrap()
        };

        assert!(
            refused(
                StatusCode::FORBIDDEN,
                "User DEVELOPER is currently editing ZCL_SAMPLE"
            )
            .contains("30 minutes")
        );
        assert!(
            refused(
                StatusCode::METHOD_NOT_ALLOWED,
                "The editor does not support enhanced objects (use SAP GUI instead)"
            )
            .contains("SAP GUI")
        );
        assert!(lock_failed(unreachable()).hint().unwrap().contains("VPN"));
    }

    #[test]
    fn a_lost_answer_is_not_reported_as_an_unwritten_source() {
        let write_failed = |source| {
            AdtEditSessionError::SourceWriteFailed {
                transport: None,
                refusal: None,
                source,
            }
            .hint()
            .unwrap()
        };

        let lost = write_failed(SapClientError::AnswerLost {
            url: "https://sap.example".to_owned(),
            message: "timed out".to_owned(),
        });
        assert!(!lost.contains("not written"), "{lost}");
        assert!(write_failed(unreachable()).starts_with("The source was not written."));
    }

    #[test]
    fn a_line_over_the_limit_is_named_as_the_thing_to_fix() {
        let error = AdtEditSessionError::SourceWriteFailed {
            transport: None,
            refusal: None,
            source: SapClientError::Http {
                kind: SapHttpErrorKind::Other,
                status: StatusCode::BAD_REQUEST,
                url: "https://sap.example".to_owned(),
                message: "The line 2 exceeds 255 characters. Source code cannot be processed"
                    .to_owned(),
            },
        };
        assert_eq!(
            error.hint().unwrap(),
            "The source was not written. Break the line SAP names. It stops at the first one, so check for others."
        );
    }

    #[test]
    fn parses_lock_handles_from_element_text_or_attributes() {
        assert_eq!(
            parse_lock_handle("<lock><LOCK_HANDLE> handle-1 </LOCK_HANDLE></lock>").as_deref(),
            Some("handle-1")
        );
        assert_eq!(
            parse_lock_handle(r#"<lock lockHandle="handle-2"/>"#).as_deref(),
            Some("handle-2")
        );
    }

    #[test]
    fn rejects_missing_blank_and_malformed_lock_handles() {
        for response in [
            "<lock/>",
            "<lock><LOCK_HANDLE> </LOCK_HANDLE></lock>",
            "not XML",
        ] {
            assert_eq!(parse_lock_handle(response), None);
        }
    }
}
