//! Message classes read and written message by message.
//!
//! SAP's PUT on a message class is an upsert by number: a message the body
//! leaves out is not touched. So a write carries only the messages it changes,
//! under the class lock, which also excludes the per-message locks Eclipse
//! takes. There is no inactive version: the texts are live once written.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderValue};
use serde::Serialize;
use thiserror::Error;

use super::{
    adt_object_identity::AdtObjectIdentity,
    client::{SapClient, SapClientError},
    edit_session::{
        AdtEditSessionError, AdtObjectLock, LockedWorkError, TRANSPORT_REFUSED, lock_left_hint,
        stateful_session_headers, with_object_lock,
    },
    editable_source::{AdtEditTargetValidationError, canonicalize_transport_request},
    metadata_object::{MetadataAdtObjectType, metadata_object_identity},
    package_authorization::{PackageAuthorizationError, authorize_known_package},
    table::{QueryOptions, TableError, run_query},
    transport_check::{TransportRefusal, explain_refusal, is_transport_refusal},
};
use crate::config::EditPolicy;
use crate::journal::JournalError;
use crate::journal::entry::{
    EntryRecord, EntryStatus, JournalEntry, MessageClassRef, MessageState, RecordedMessage,
};
use crate::journal::recorder::{AfterImages, Journal};
use crate::reportable_error::{ReportableError, sap_http_status};

pub const MEDIA_TYPE: &str = "application/vnd.sap.adt.mc.messageclass+xml";
/// `T100-TEXT` is `CHAR 73`.
pub const TEXT_MAX: usize = 73;
const MC_NAMESPACE: &str = "http://www.sap.com/adt/MessageClass";
const ADTCORE_NAMESPACE: &str = "http://www.sap.com/adt/core";
/// Messages per long-text query.
const DOKIL_CHUNK: usize = 50;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Message {
    pub number: String,
    pub text: String,
    pub self_explanatory: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_changed_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_changed_on: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageClassDocument {
    pub name: String,
    pub language: String,
    pub master_language: String,
    pub description: String,
    pub package: String,
    pub messages: Vec<Message>,
}

/// One requested change; at least one of the two is set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageChange {
    pub number: String,
    pub text: Option<String>,
    pub self_explanatory: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MessagePlan {
    pub creates: Vec<Message>,
    pub updates: Vec<Message>,
    /// Named, but already holding exactly that text and flag.
    pub unchanged: Vec<String>,
}

impl MessagePlan {
    const fn is_empty(&self) -> bool {
        self.creates.is_empty() && self.updates.is_empty()
    }

    fn written(&self) -> impl Iterator<Item = &Message> {
        self.creates.iter().chain(&self.updates)
    }
}

/// One `DOKIL` row of a message's documentation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentationRow {
    pub language: String,
    pub doc_type: String,
    pub state: String,
    pub self_definition: String,
    pub text_lines: String,
}

impl DocumentationRow {
    /// The self-explanatory marker SAP writes: `SELFDEF '3'` and no text.
    fn is_marker(&self) -> bool {
        self.self_definition == "3" && self.text_lines.trim_start_matches('0').is_empty()
    }
}

#[derive(Debug, Error)]
pub enum MessageClassError {
    #[error(transparent)]
    Validation(#[from] AdtEditTargetValidationError),
    #[error("nothing to write: pass --message NNN=TEXT or --self-explanatory NNN=true|false")]
    NothingRequested,
    #[error("message number '{value}' is not three digits")]
    InvalidNumber { value: String },
    #[error("message {number} is named more than once")]
    DuplicateNumber { number: String },
    #[error("message {number} has an empty text")]
    EmptyText { number: String },
    #[error("message {number} is {length} characters; a message holds at most {TEXT_MAX}")]
    TextTooLong { number: String, length: usize },
    #[error("message {number} contains a line break, tab or other control character")]
    TextUnusable { number: String },
    #[error("message {number} ends in whitespace, which SAP drops")]
    TrailingWhitespace { number: String },
    #[error("message {number} does not exist, so it needs a text")]
    NewMessageNeedsText { number: String },
    #[error("could not read message class {name}: {source}")]
    Read {
        name: String,
        #[source]
        source: SapClientError,
    },
    #[error("message class {name} could not be read: {reason}")]
    Parse { name: String, reason: String },
    #[error(
        "message class {name} is served in {language} but its original language is {master_language}"
    )]
    LanguageMismatch {
        name: String,
        language: String,
        master_language: String,
    },
    #[error(
        "message class {name} is in transportable package {package} and no --transport was given"
    )]
    TransportRequired { name: String, package: String },
    #[error(transparent)]
    Package(#[from] PackageAuthorizationError),
    #[error(
        "message {number} has a long text ({languages}) that this write would delete: {reason}"
    )]
    LongTextAtRisk {
        number: String,
        languages: String,
        reason: &'static str,
    },
    #[error("could not read the long texts of {name}: {source}")]
    LongTextRead {
        name: String,
        #[source]
        source: Box<TableError>,
    },
    #[error("could not tell whether every long text of {name} was seen")]
    LongTextIncomplete { name: String },
    #[error(transparent)]
    Lock(#[from] AdtEditSessionError),
    #[error("SAP refused the write to {name}: {source}")]
    Write {
        name: String,
        #[source]
        source: SapClientError,
        refusal: Option<Box<TransportRefusal>>,
        /// Messages an earlier request of the same write already added.
        added: Vec<String>,
    },
    #[error("message class {name} changed while it was being written; nothing was written")]
    Changed { name: String },
    #[error("message class {name} does not read back as written: {numbers}")]
    NotApplied { name: String, numbers: String },
    #[error("could not record the change in the journal: {0}")]
    Journal(#[from] JournalError),
    /// Wraps the cause when the class lock outlived it.
    #[error(transparent)]
    AbandonedLock(Box<Self>),
}

impl ReportableError for MessageClassError {
    fn code(&self) -> &'static str {
        match self {
            Self::Validation(error) => error.code(),
            Self::NothingRequested => "message_nothing_requested",
            Self::InvalidNumber { .. } => "message_number_invalid",
            Self::DuplicateNumber { .. } => "message_number_duplicate",
            Self::EmptyText { .. } => "message_text_empty",
            Self::TextTooLong { .. } => "message_text_too_long",
            Self::TextUnusable { .. } => "message_text_unusable",
            Self::TrailingWhitespace { .. } => "message_text_trailing_whitespace",
            Self::NewMessageNeedsText { .. } => "message_new_needs_text",
            Self::Read { .. } => "message_class_read_failed",
            Self::Parse { .. } => "message_class_unreadable",
            Self::LanguageMismatch { .. } => "message_class_language_mismatch",
            Self::TransportRequired { .. } => "message_class_transport_required",
            Self::Package(error) => error.code(),
            Self::LongTextAtRisk { .. } => "message_long_text_at_risk",
            Self::LongTextRead { .. } | Self::LongTextIncomplete { .. } => {
                "message_long_text_read_failed"
            }
            Self::Lock(error) => error.code(),
            Self::Write { source, .. } if is_transport_refusal(source) => TRANSPORT_REFUSED,
            Self::Write { .. } => "message_class_write_failed",
            Self::Changed { .. } => "message_class_changed",
            Self::NotApplied { .. } => "message_class_write_not_applied",
            Self::Journal(error) => error.code(),
            Self::AbandonedLock(error) => error.code(),
        }
    }

    fn status(&self) -> Option<u16> {
        match self {
            Self::Read { source, .. } | Self::Write { source, .. } => sap_http_status(Some(source)),
            Self::Lock(error) => error.status(),
            Self::LongTextRead { source, .. } => source.status(),
            Self::Journal(error) => error.status(),
            Self::AbandonedLock(error) => error.status(),
            _ => None,
        }
    }

    fn hint(&self) -> Option<String> {
        Some(match self {
            Self::Validation(error) => return error.hint(),
            Self::Package(error) => return error.hint(),
            Self::Lock(error) => return error.hint(),
            Self::LongTextRead { source, .. } => return source.hint(),
            Self::Journal(error) => return error.hint(),
            Self::NothingRequested => "Name at least one message.".to_owned(),
            Self::InvalidNumber { .. } => "Numbers run from 000 to 999.".to_owned(),
            Self::DuplicateNumber { .. } => "Give each message once.".to_owned(),
            Self::EmptyText { .. } => "A message needs a text.".to_owned(),
            Self::TextTooLong { .. } => {
                format!("Shorten it to {TEXT_MAX} characters or fewer, placeholders such as &1 included.")
            }
            Self::TextUnusable { .. } => "A message is a single line.".to_owned(),
            Self::TrailingWhitespace { .. } => "Trim the end of the text.".to_owned(),
            Self::NewMessageNeedsText { .. } => {
                "Pass --message NNN=TEXT for it; `fractal message list` shows which numbers exist."
                    .to_owned()
            }
            Self::Read { .. } => "Check the class name: `fractal object search` finds it.".to_owned(),
            Self::Parse { .. } => "Read it with `fractal object xml` to see what SAP sent.".to_owned(),
            Self::LanguageMismatch { master_language, .. } => format!(
                "Fractal writes texts only in a class's original language. Use a profile that logs on in {master_language}."
            ),
            Self::TransportRequired { .. } => "Pass --transport. Without one SAP writes the messages and records them in no request.".to_owned(),
            Self::LongTextAtRisk { .. } => "Nothing was written. Edit this message in SE91, where its long text can be kept or rewritten.".to_owned(),
            Self::LongTextIncomplete { .. } => "Nothing was written. Retry; if it persists, name fewer messages.".to_owned(),
            Self::Write { refusal, added, .. } => {
                let landed = if added.is_empty() {
                    "Nothing was written.".to_owned()
                } else {
                    format!(
                        "Messages {} were added; the changes to existing messages were not written.",
                        added.join(", ")
                    )
                };
                match refusal.as_ref().and_then(|refusal| refusal.hint()) {
                    Some(hint) => format!("{landed} {hint}"),
                    None => landed,
                }
            }
            Self::Changed { .. } => "Someone changed these messages at the same moment. Read the class and retry.".to_owned(),
            Self::NotApplied { .. } => "SAP answered success. Read the class with `fractal message list` and compare; a message held in another user's request is one known cause.".to_owned(),
            Self::AbandonedLock(error) => lock_left_hint(error.hint()),
        })
    }

    fn suggested_command(&self) -> Option<String> {
        match self {
            Self::Write { refusal, .. } => refusal
                .as_ref()
                .and_then(|refusal| refusal.suggested_command()),
            Self::AbandonedLock(error) => error.suggested_command(),
            _ => None,
        }
    }
}

/// What `message list` returns.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MessageClassListing {
    pub name: String,
    pub description: String,
    pub package: String,
    pub original_language: String,
    pub messages: Vec<ListedMessage>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ListedMessage {
    #[serde(flatten)]
    pub message: Message,
    /// A real long text exists, in any language: `DOKIL` rows other than the
    /// self-explanatory marker.
    pub long_text: bool,
}

/// What `message set` changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MessageSetResult {
    pub name: String,
    pub package: String,
    pub transport: Option<String>,
    pub added: Vec<String>,
    pub updated: Vec<String>,
    pub unchanged: Vec<String>,
    pub messages: Vec<Message>,
    /// The messages were written, but the class lock could not be released.
    #[serde(skip)]
    pub still_locked: bool,
}

/// Reads a class's messages and whether each has a long text.
///
/// # Errors
///
/// Returns [`MessageClassError`] when the class or its long texts cannot be
/// read.
pub async fn list_messages(
    sap: &mut SapClient,
    policy: &EditPolicy,
    name: &str,
) -> Result<MessageClassListing, MessageClassError> {
    let identity = identity(name, policy)?;
    let document = read_document(sap, &identity, false).await?;
    let numbers: Vec<String> = document.messages.iter().map(|m| m.number.clone()).collect();
    let rows = read_documentation(sap, &document.name, &numbers).await?;
    Ok(MessageClassListing {
        name: document.name,
        description: document.description,
        package: document.package,
        original_language: document.master_language,
        messages: document
            .messages
            .into_iter()
            .map(|message| {
                let long_text = rows
                    .get(&message.number)
                    .is_some_and(|rows| rows.iter().any(|row| !row.is_marker()));
                ListedMessage { message, long_text }
            })
            .collect(),
    })
}

/// Adds and changes messages, leaving every other message alone.
///
/// # Errors
///
/// Returns [`MessageClassError`] for an invalid request, a long text the write
/// would delete, a refused lock or write, or a read-back that disagrees.
pub async fn set_messages(
    sap: &mut SapClient,
    policy: &EditPolicy,
    name: &str,
    changes: &[MessageChange],
    transport: Option<&str>,
    journal: Option<&Journal>,
) -> Result<MessageSetResult, MessageClassError> {
    validate_changes(changes)?;
    let identity = identity(name, policy)?;
    let transport =
        canonicalize_transport_request(transport).map_err(AdtEditTargetValidationError::from)?;

    let before = read_document(sap, &identity, false).await?;
    check_writable(&before, policy, transport.as_deref())?;
    let plan = plan_changes(&before, changes)?;
    let numbers: Vec<String> = plan.written().map(|m| m.number.clone()).collect();
    let documentation = read_documentation(sap, &before.name, &numbers).await?;
    for message in plan.written() {
        let rows = documentation
            .get(&message.number)
            .map_or(&[][..], Vec::as_slice);
        check_long_text(message, rows)?;
    }
    if plan.is_empty() {
        return Ok(result(&before, transport, plan));
    }

    match with_object_lock(
        sap,
        &identity.object_uri,
        transport.as_deref(),
        async |sap, lock| write_under_lock(sap, &identity, lock, changes, &plan, journal).await,
    )
    .await
    {
        Ok(released) => Ok(MessageSetResult {
            still_locked: released.still_locked,
            ..result(&before, transport, plan)
        }),
        Err(LockedWorkError::Lock(error)) => Err(error.into()),
        Err(LockedWorkError::Work {
            error,
            still_locked: false,
        }) => Err(error),
        Err(LockedWorkError::Work {
            error,
            still_locked: true,
        }) => Err(MessageClassError::AbandonedLock(Box::new(error))),
    }
}

async fn write_under_lock(
    sap: &mut SapClient,
    identity: &AdtObjectIdentity,
    lock: &AdtObjectLock,
    changes: &[MessageChange],
    plan: &MessagePlan,
    journal: Option<&Journal>,
) -> Result<(), MessageClassError> {
    // The long-text check was made on the plan read before the lock; a plan
    // that differs now was made on stale messages.
    let locked = read_document(sap, identity, true).await?;
    if plan_changes(&locked, changes)? != *plan {
        return Err(MessageClassError::Changed { name: locked.name });
    }
    let Some(journal) = journal else {
        return write_and_verify(sap, identity, lock, &locked, plan).await;
    };
    let entry = journal.begin_message_write(
        MessageClassRef {
            name: locked.name.clone(),
            uri: identity.object_uri.clone(),
        },
        recorded_messages(&locked, plan),
        lock.transport().map(str::to_owned),
    )?;
    let outcome = write_and_verify(sap, identity, lock, &locked, plan).await;
    match &outcome {
        Ok(()) => journal.succeeded(entry, &AfterImages::new())?,
        // The first request was refused, so nothing landed.
        Err(MessageClassError::Write { added, .. }) if added.is_empty() => journal.failed(entry)?,
        Err(_) => journal.unverified(entry, &AfterImages::new())?,
    };
    outcome
}

/// Each message the plan writes, as the class held it and as it will.
fn recorded_messages(locked: &MessageClassDocument, plan: &MessagePlan) -> Vec<RecordedMessage> {
    plan.written()
        .map(|message| RecordedMessage {
            number: message.number.clone(),
            before: locked
                .messages
                .iter()
                .find(|current| current.number == message.number)
                .map(state),
            after: state(message),
        })
        .collect()
}

fn state(message: &Message) -> MessageState {
    MessageState {
        text: message.text.clone(),
        self_explanatory: message.self_explanatory,
    }
}

async fn write_and_verify(
    sap: &mut SapClient,
    identity: &AdtObjectIdentity,
    lock: &AdtObjectLock,
    locked: &MessageClassDocument,
    plan: &MessagePlan,
) -> Result<(), MessageClassError> {
    // Separate requests: SAP applies an update's self-explanatory flag only
    // when the same request creates nothing.
    if !plan.creates.is_empty() {
        put_messages(sap, identity, lock, locked, &plan.creates, None, &[]).await?;
    }
    if !plan.updates.is_empty() {
        put_messages(
            sap,
            identity,
            lock,
            locked,
            &plan.updates,
            Some(lock.handle()),
            &[],
        )
        .await
        .map_err(|error| match error {
            MessageClassError::Write {
                name,
                source,
                refusal,
                ..
            } => MessageClassError::Write {
                name,
                source,
                refusal,
                added: plan.creates.iter().map(|m| m.number.clone()).collect(),
            },
            other => other,
        })?;
    }
    // Read on the server that wrote: the T100 buffer of another lags.
    let after = read_document(sap, identity, true).await?;
    let mismatched = mismatches(locked, plan, &after);
    if mismatched.is_empty() {
        Ok(())
    } else {
        Err(MessageClassError::NotApplied {
            name: after.name,
            numbers: mismatched.join(", "),
        })
    }
}

async fn put_messages(
    sap: &mut SapClient,
    identity: &AdtObjectIdentity,
    lock: &AdtObjectLock,
    document: &MessageClassDocument,
    messages: &[Message],
    message_lock: Option<&str>,
    deleted: &[String],
) -> Result<(), MessageClassError> {
    let mut headers = stateful_session_headers();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static(MEDIA_TYPE));
    let mut query = vec![("lockHandle", lock.handle())];
    if let Some(transport) = lock.transport() {
        query.push(("corrNr", transport));
    }
    let body = messages_body(document, messages, message_lock, deleted);
    let Err(source) = sap
        .put_text(&identity.object_uri, &query, &body, headers)
        .await
    else {
        return Ok(());
    };
    let refusal = explain_refusal(
        sap,
        &identity.object_uri,
        lock.transport(),
        &source,
        stateful_session_headers(),
    )
    .await;
    Err(MessageClassError::Write {
        name: document.name.clone(),
        source,
        refusal,
        added: Vec::new(),
    })
}

fn identity(name: &str, policy: &EditPolicy) -> Result<AdtObjectIdentity, MessageClassError> {
    Ok(metadata_object_identity(
        MetadataAdtObjectType::MessageClass,
        name,
        policy,
    )?)
}

fn check_writable(
    document: &MessageClassDocument,
    policy: &EditPolicy,
    transport: Option<&str>,
) -> Result<(), MessageClassError> {
    if !document
        .language
        .eq_ignore_ascii_case(&document.master_language)
    {
        return Err(MessageClassError::LanguageMismatch {
            name: document.name.clone(),
            language: document.language.clone(),
            master_language: document.master_language.clone(),
        });
    }
    if policy.restricts_packages() {
        authorize_known_package(policy, &document.name, &document.package)?;
    }
    if transport.is_none() && !document.package.starts_with('$') {
        return Err(MessageClassError::TransportRequired {
            name: document.name.clone(),
            package: document.package.clone(),
        });
    }
    Ok(())
}

fn result(
    document: &MessageClassDocument,
    transport: Option<String>,
    plan: MessagePlan,
) -> MessageSetResult {
    MessageSetResult {
        name: document.name.clone(),
        package: document.package.clone(),
        transport,
        added: plan.creates.iter().map(|m| m.number.clone()).collect(),
        updated: plan.updates.iter().map(|m| m.number.clone()).collect(),
        unchanged: plan.unchanged,
        messages: plan.creates.into_iter().chain(plan.updates).collect(),
        still_locked: false,
    }
}

async fn read_document(
    sap: &SapClient,
    identity: &AdtObjectIdentity,
    stateful: bool,
) -> Result<MessageClassDocument, MessageClassError> {
    let mut headers = if stateful {
        stateful_session_headers()
    } else {
        reqwest::header::HeaderMap::new()
    };
    headers.insert(ACCEPT, HeaderValue::from_static(MEDIA_TYPE));
    let read_failed = |source| MessageClassError::Read {
        name: identity.name.clone(),
        source,
    };
    let bytes = sap
        .get_bytes_with_query_and_headers(&identity.object_uri, &[], headers)
        .await
        .map_err(read_failed)?;
    let xml = String::from_utf8(bytes).map_err(|_| MessageClassError::Parse {
        name: identity.name.clone(),
        reason: "the response is not UTF-8".to_owned(),
    })?;
    parse_document(&xml).map_err(|reason| MessageClassError::Parse {
        name: identity.name.clone(),
        reason,
    })
}

/// Which recorded write to reverse, and how.
#[derive(Debug, Clone, Copy)]
pub struct MessageUndoRequest<'a> {
    pub entry: &'a JournalEntry,
    pub transport: Option<&'a str>,
    /// Reverse messages changed since the write too.
    pub force: bool,
    pub dry_run: bool,
}

/// What undoing a message write did, or would do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageUndoResult {
    pub entry_id: String,
    pub name: String,
    pub transport: Option<String>,
    /// Changed messages put back as they were.
    pub restored: Vec<Message>,
    /// Added messages deleted.
    pub deleted: Vec<String>,
    /// Already as they were before the write, so left alone.
    pub already_reverted: Vec<String>,
    /// Changed by someone since the write, and reversed anyway under --force.
    pub overridden: Vec<String>,
    pub still_locked: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct MessageUndoPlan {
    restores: Vec<Message>,
    deletes: Vec<String>,
    already_reverted: Vec<String>,
    moved: Vec<String>,
}

impl MessageUndoPlan {
    const fn is_empty(&self) -> bool {
        self.restores.is_empty() && self.deletes.is_empty()
    }
}

#[derive(Debug, Error)]
pub enum MessageUndoError {
    #[error("journal entry {id} records no message write")]
    NotAMessageWrite { id: String },
    #[error("journal entry {id} is {status} and has no result to undo")]
    Unresolved { id: String, status: String },
    #[error("journal entry {id} has already been undone")]
    AlreadyUndone { id: String },
    #[error("{name} has changed since journal entry {id} wrote it, in: {numbers}")]
    Moved {
        id: String,
        name: String,
        numbers: String,
    },
    #[error("message {number} of {name} has a long text now, and undoing would delete the message")]
    DeletionLosesLongText { name: String, number: String },
    #[error(transparent)]
    Class(#[from] MessageClassError),
    #[error(transparent)]
    Journal(#[from] JournalError),
}

impl ReportableError for MessageUndoError {
    fn code(&self) -> &'static str {
        match self {
            Self::NotAMessageWrite { .. } => "undo_not_a_message_write",
            Self::Unresolved { .. } => "undo_entry_unresolved",
            Self::AlreadyUndone { .. } => "undo_already_undone",
            Self::Moved { .. } => "undo_messages_changed_since",
            Self::DeletionLosesLongText { .. } => "message_long_text_at_risk",
            Self::Class(error) => error.code(),
            Self::Journal(error) => error.code(),
        }
    }

    fn status(&self) -> Option<u16> {
        match self {
            Self::Class(error) => error.status(),
            Self::Journal(error) => error.status(),
            _ => None,
        }
    }

    fn hint(&self) -> Option<String> {
        Some(match self {
            Self::NotAMessageWrite { .. } => {
                "`fractal journal show` prints what the entry records.".to_owned()
            }
            Self::Unresolved { .. } => {
                "Only a write recorded as having succeeded can be reversed. `fractal message list` shows what the class holds."
                    .to_owned()
            }
            Self::AlreadyUndone { .. } => "The messages are already back the way they were.".to_owned(),
            Self::Moved { .. } => {
                "Nothing was written. Undoing now would discard the later change. Read the class with `fractal message list`; pass --force to put back what the entry recorded anyway."
                    .to_owned()
            }
            Self::DeletionLosesLongText { .. } => {
                "Nothing was written. Delete the message in SE91, where its long text can be kept or moved."
                    .to_owned()
            }
            Self::Class(error) => return error.hint(),
            Self::Journal(error) => return error.hint(),
        })
    }

    fn suggested_command(&self) -> Option<String> {
        match self {
            Self::Class(error) => error.suggested_command(),
            _ => None,
        }
    }
}

/// Reverses a recorded `message set`, or reports what reversing would do.
///
/// Per message: one still holding what the write left goes back, one already
/// as it was is left alone, and one changed since refuses the whole undo
/// unless forced. Changed messages are written back and added ones deleted in
/// one request, under the class lock.
///
/// # Errors
///
/// Returns [`MessageUndoError`] when the entry cannot be undone, a message has
/// changed since, a long text is at risk, or the write fails.
pub async fn undo_messages(
    sap: &mut SapClient,
    policy: &EditPolicy,
    journal: &Journal,
    request: MessageUndoRequest<'_>,
) -> Result<MessageUndoResult, MessageUndoError> {
    let MessageUndoRequest {
        entry,
        transport,
        force,
        dry_run,
    } = request;
    match entry.status {
        EntryStatus::Undone => {
            return Err(MessageUndoError::AlreadyUndone {
                id: entry.id.clone(),
            });
        }
        status if !status.is_undoable() => {
            return Err(MessageUndoError::Unresolved {
                id: entry.id.clone(),
                status: status.as_str().to_owned(),
            });
        }
        _ => {}
    }
    let EntryRecord::MessageWrite { class, messages } = &entry.record else {
        return Err(MessageUndoError::NotAMessageWrite {
            id: entry.id.clone(),
        });
    };
    let identity = identity(&class.name, policy)?;
    let transport = canonicalize_transport_request(transport)
        .map_err(AdtEditTargetValidationError::from)
        .map_err(MessageClassError::from)?;

    let before = read_document(sap, &identity, false).await?;
    check_writable(&before, policy, transport.as_deref())?;
    let plan = plan_undo(messages, &before);
    if !plan.moved.is_empty() && !force {
        return Err(MessageUndoError::Moved {
            id: entry.id.clone(),
            name: before.name,
            numbers: plan.moved.join(", "),
        });
    }
    let numbers: Vec<String> = plan
        .restores
        .iter()
        .map(|message| message.number.clone())
        .chain(plan.deletes.iter().cloned())
        .collect();
    let documentation = read_documentation(sap, &before.name, &numbers).await?;
    let rows = |number: &str| documentation.get(number).map_or(&[][..], Vec::as_slice);
    for message in &plan.restores {
        check_long_text(message, rows(&message.number))?;
    }
    if let Some(number) = plan
        .deletes
        .iter()
        .find(|number| rows(number).iter().any(|row| !row.is_marker()))
    {
        return Err(MessageUndoError::DeletionLosesLongText {
            name: before.name,
            number: number.clone(),
        });
    }

    let mut result = MessageUndoResult {
        entry_id: entry.id.clone(),
        name: before.name.clone(),
        transport: transport.clone(),
        restored: plan.restores.clone(),
        deleted: plan.deletes.clone(),
        already_reverted: plan.already_reverted.clone(),
        overridden: plan.moved.clone(),
        still_locked: false,
    };
    if dry_run {
        return Ok(result);
    }
    if !plan.is_empty() {
        let locked = with_object_lock(
            sap,
            &identity.object_uri,
            transport.as_deref(),
            async |sap, lock| reverse_under_lock(sap, &identity, lock, messages, &plan).await,
        )
        .await;
        result.still_locked = match locked {
            Ok(released) => released.still_locked,
            Err(LockedWorkError::Lock(error)) => return Err(MessageClassError::from(error).into()),
            Err(LockedWorkError::Work {
                error,
                still_locked: false,
            }) => return Err(error.into()),
            Err(LockedWorkError::Work {
                error,
                still_locked: true,
            }) => return Err(MessageClassError::AbandonedLock(Box::new(error)).into()),
        };
    }
    let mut undone = entry.clone();
    undone.undone();
    journal.entries().update(&undone)?;
    Ok(result)
}

async fn reverse_under_lock(
    sap: &mut SapClient,
    identity: &AdtObjectIdentity,
    lock: &AdtObjectLock,
    recorded: &[RecordedMessage],
    plan: &MessageUndoPlan,
) -> Result<(), MessageClassError> {
    let locked = read_document(sap, identity, true).await?;
    if plan_undo(recorded, &locked) != *plan {
        return Err(MessageClassError::Changed { name: locked.name });
    }
    // One request: it creates nothing, so SAP applies each restored flag.
    put_messages(
        sap,
        identity,
        lock,
        &locked,
        &plan.restores,
        Some(lock.handle()),
        &plan.deletes,
    )
    .await?;
    let after = read_document(sap, identity, true).await?;
    let current = |number: &str| after.messages.iter().find(|m| m.number == number);
    let mut missed: Vec<String> = plan
        .restores
        .iter()
        .filter(|message| {
            current(&message.number).is_none_or(|stored| state(stored) != state(message))
        })
        .map(|message| message.number.clone())
        .chain(
            plan.deletes
                .iter()
                .filter(|number| current(number).is_some())
                .cloned(),
        )
        .collect();
    missed.sort();
    if missed.is_empty() {
        Ok(())
    } else {
        Err(MessageClassError::NotApplied {
            name: after.name,
            numbers: missed.join(", "),
        })
    }
}

/// Sorts each recorded message by what the class holds for it now.
fn plan_undo(recorded: &[RecordedMessage], document: &MessageClassDocument) -> MessageUndoPlan {
    let mut plan = MessageUndoPlan::default();
    for message in recorded {
        let current = document
            .messages
            .iter()
            .find(|current| current.number == message.number)
            .map(state);
        if current == message.before {
            plan.already_reverted.push(message.number.clone());
            continue;
        }
        if current.as_ref() != Some(&message.after) {
            plan.moved.push(message.number.clone());
        }
        match &message.before {
            Some(before) => plan.restores.push(Message {
                number: message.number.clone(),
                text: before.text.clone(),
                self_explanatory: before.self_explanatory,
                last_changed_by: None,
                last_changed_on: None,
            }),
            None => plan.deletes.push(message.number.clone()),
        }
    }
    plan
}

/// Parses SAP's message class document.
///
/// # Errors
///
/// Returns why the document is not a message class Fractal can work with.
pub fn parse_document(xml: &str) -> Result<MessageClassDocument, String> {
    let document = roxmltree::Document::parse(xml).map_err(|error| error.to_string())?;
    let root = document.root_element();
    if root.tag_name().namespace() != Some(MC_NAMESPACE) || root.tag_name().name() != "messageClass"
    {
        return Err(format!(
            "the root element is {}, not mc:messageClass",
            root.tag_name().name()
        ));
    }
    let core = |node: roxmltree::Node<'_, '_>, name: &str| {
        node.attribute((ADTCORE_NAMESPACE, name)).map(str::to_owned)
    };
    let name = core(root, "name").ok_or("the class has no adtcore:name")?;
    let package = root
        .children()
        .find(|child| child.has_tag_name((ADTCORE_NAMESPACE, "packageRef")))
        .and_then(|node| core(node, "name"))
        .ok_or("the class has no package")?;

    let mut messages = Vec::new();
    let mut seen = BTreeSet::new();
    for node in root
        .children()
        .filter(|child| child.has_tag_name((MC_NAMESPACE, "messages")))
    {
        let number = mc(node, "msgno").unwrap_or_default().to_owned();
        if !is_message_number(&number) {
            return Err(format!("a message number '{number}' is not three digits"));
        }
        if !seen.insert(number.clone()) {
            return Err(format!("message {number} appears twice"));
        }
        let text = mc(node, "msgtext")
            .ok_or_else(|| format!("message {number} has no text attribute"))?
            .to_owned();
        let self_explanatory = match mc(node, "selfexplainatory") {
            Some("true") => true,
            Some("false") => false,
            other => {
                return Err(format!(
                    "message {number} has self-explanatory '{}'",
                    other.unwrap_or_default()
                ));
            }
        };
        messages.push(Message {
            number,
            text,
            self_explanatory,
            last_changed_by: mc(node, "lastchangedby")
                .filter(|value| !value.is_empty())
                .map(str::to_owned),
            last_changed_on: mc(node, "lastmodified")
                .filter(|value| !value.is_empty())
                .map(str::to_owned),
        });
    }
    messages.sort_by(|a, b| a.number.cmp(&b.number));
    Ok(MessageClassDocument {
        name: name.to_ascii_uppercase(),
        language: core(root, "language").unwrap_or_default(),
        master_language: core(root, "masterLanguage").unwrap_or_default(),
        description: core(root, "description").unwrap_or_default(),
        package: package.to_ascii_uppercase(),
        messages,
    })
}

fn mc<'a>(node: roxmltree::Node<'a, '_>, name: &str) -> Option<&'a str> {
    node.attribute((MC_NAMESPACE, name))
}

fn is_message_number(value: &str) -> bool {
    value.len() == 3 && value.bytes().all(|byte| byte.is_ascii_digit())
}

/// Checks the request alone, before anything is read.
///
/// # Errors
///
/// Returns the first problem found.
pub fn validate_changes(changes: &[MessageChange]) -> Result<(), MessageClassError> {
    if changes.is_empty() {
        return Err(MessageClassError::NothingRequested);
    }
    let mut seen = BTreeSet::new();
    for change in changes {
        let number = &change.number;
        if !is_message_number(number) {
            return Err(MessageClassError::InvalidNumber {
                value: number.clone(),
            });
        }
        if !seen.insert(number) {
            return Err(MessageClassError::DuplicateNumber {
                number: number.clone(),
            });
        }
        let Some(text) = &change.text else {
            continue;
        };
        let number = number.clone();
        if text.trim().is_empty() {
            return Err(MessageClassError::EmptyText { number });
        }
        if text
            .chars()
            .any(|c| c.is_control() || c == '\u{2028}' || c == '\u{2029}')
        {
            return Err(MessageClassError::TextUnusable { number });
        }
        if text.ends_with(char::is_whitespace) {
            return Err(MessageClassError::TrailingWhitespace { number });
        }
        // A CHAR field on a Unicode system counts UTF-16 code units.
        let length = text.encode_utf16().count();
        if length > TEXT_MAX {
            return Err(MessageClassError::TextTooLong { number, length });
        }
    }
    Ok(())
}

/// Splits a validated request into creates, updates and no-ops.
///
/// A new message is self-explanatory unless told otherwise, as in SE91; an
/// existing one keeps its flag.
///
/// # Errors
///
/// Returns [`MessageClassError::NewMessageNeedsText`] for a flag-only change to
/// a message that does not exist.
pub fn plan_changes(
    document: &MessageClassDocument,
    changes: &[MessageChange],
) -> Result<MessagePlan, MessageClassError> {
    let existing: BTreeMap<&str, &Message> = document
        .messages
        .iter()
        .map(|message| (message.number.as_str(), message))
        .collect();
    let mut plan = MessagePlan::default();
    for change in changes {
        match existing.get(change.number.as_str()) {
            None => {
                let text =
                    change
                        .text
                        .clone()
                        .ok_or_else(|| MessageClassError::NewMessageNeedsText {
                            number: change.number.clone(),
                        })?;
                plan.creates.push(Message {
                    number: change.number.clone(),
                    text,
                    self_explanatory: change.self_explanatory.unwrap_or(true),
                    last_changed_by: None,
                    last_changed_on: None,
                });
            }
            Some(current) => {
                let next = Message {
                    number: change.number.clone(),
                    text: change.text.clone().unwrap_or_else(|| current.text.clone()),
                    self_explanatory: change.self_explanatory.unwrap_or(current.self_explanatory),
                    last_changed_by: None,
                    last_changed_on: None,
                };
                if next.text == current.text && next.self_explanatory == current.self_explanatory {
                    plan.unchanged.push(change.number.clone());
                } else {
                    plan.updates.push(next);
                }
            }
        }
    }
    for list in [&mut plan.creates, &mut plan.updates] {
        list.sort_by(|a, b| a.number.cmp(&b.number));
    }
    plan.unchanged.sort();
    Ok(plan)
}

/// Refuses a write that would delete a real long text.
///
/// SAP's write runs `update_self_def` for every message it writes: unless an
/// active English long text exists it deletes every documentation row of the
/// message, and a self-explanatory message loses them all.
///
/// # Errors
///
/// Returns [`MessageClassError::LongTextAtRisk`] when that would happen.
pub fn check_long_text(
    message: &Message,
    rows: &[DocumentationRow],
) -> Result<(), MessageClassError> {
    let real: Vec<&DocumentationRow> = rows.iter().filter(|row| !row.is_marker()).collect();
    if real.is_empty() {
        return Ok(());
    }
    let languages = real
        .iter()
        .map(|row| row.language.as_str())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>()
        .join(", ");
    let reason = if message.self_explanatory {
        "SAP deletes the long text of a self-explanatory message"
    } else if !real
        .iter()
        .any(|row| row.language == "E" && row.doc_type == "E" && row.state == "A")
    {
        "SAP deletes a long text that has no active English version"
    } else {
        return Ok(());
    };
    Err(MessageClassError::LongTextAtRisk {
        number: message.number.clone(),
        languages,
        reason,
    })
}

async fn read_documentation(
    sap: &mut SapClient,
    class: &str,
    numbers: &[String],
) -> Result<BTreeMap<String, Vec<DocumentationRow>>, MessageClassError> {
    let mut rows: BTreeMap<String, Vec<DocumentationRow>> = BTreeMap::new();
    for chunk in numbers.chunks(DOKIL_CHUNK) {
        let objects = chunk
            .iter()
            .map(|number| format!("'{class}{number}'"))
            .collect::<Vec<_>>()
            .join(", ");
        let query = format!(
            "SELECT object, langu, typ, dokstate, selfdef, txtlines FROM dokil WHERE id = 'NA' AND object IN ( {objects} )"
        );
        let result = run_query(
            sap,
            &query,
            &QueryOptions {
                offset: 0,
                limit: 5000,
            },
        )
        .await
        .map_err(|source| MessageClassError::LongTextRead {
            name: class.to_owned(),
            source: Box::new(source),
        })?;
        if result
            .total_rows
            .is_some_and(|total| total > result.rows.len() as u64)
        {
            return Err(MessageClassError::LongTextIncomplete {
                name: class.to_owned(),
            });
        }
        for row in &result.rows {
            let field = |index: usize| row.get(index).map_or("", |value| value.trim()).to_owned();
            let Some(number) = field(0).strip_prefix(class).map(str::to_owned) else {
                continue;
            };
            rows.entry(number).or_default().push(DocumentationRow {
                language: field(1),
                doc_type: field(2),
                state: field(3),
                self_definition: field(4),
                text_lines: field(5),
            });
        }
    }
    Ok(rows)
}

/// The body for one PUT. Every root attribute is load-bearing: SAP clears the
/// class description when it is missing and writes a blank language when the
/// language is. A lock handle on an updated message makes SAP apply a flag
/// change whose text is unchanged, which it otherwise skips.
fn messages_body(
    document: &MessageClassDocument,
    messages: &[Message],
    lock_handle: Option<&str>,
    deleted: &[String],
) -> String {
    let mut body = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><mc:messageClass xmlns:mc="{MC_NAMESPACE}" xmlns:adtcore="{ADTCORE_NAMESPACE}" adtcore:name="{}" adtcore:type="MSAG/N" adtcore:language="{}" adtcore:description="{}"><adtcore:packageRef adtcore:name="{}"/>"#,
        escape(&document.name),
        escape(&document.master_language),
        escape(&document.description),
        escape(&document.package),
    );
    let lock_attribute = lock_handle
        .map(|handle| format!(r#" mc:lockhandle="{}""#, escape(handle)))
        .unwrap_or_default();
    for message in messages {
        let _ = write!(
            body,
            r#"<mc:messages mc:msgno="{}" mc:msgtext="{}" mc:selfexplainatory="{}" mc:documented="{}"{lock_attribute}/>"#,
            message.number,
            escape(&message.text),
            message.self_explanatory,
            !message.self_explanatory,
        );
    }
    for number in deleted {
        let _ = write!(body, r#"<mc:deletedmessages mc:msgno="{number}"/>"#);
    }
    body.push_str("</mc:messageClass>");
    body
}

fn escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}

/// Numbers whose stored state differs from what the write should have left.
fn mismatches(
    before: &MessageClassDocument,
    plan: &MessagePlan,
    after: &MessageClassDocument,
) -> Vec<String> {
    let after: BTreeMap<&str, &Message> = after
        .messages
        .iter()
        .map(|message| (message.number.as_str(), message))
        .collect();
    let mut expected: BTreeMap<&str, (&str, bool)> = before
        .messages
        .iter()
        .map(|m| (m.number.as_str(), (m.text.as_str(), m.self_explanatory)))
        .collect();
    for message in plan.written() {
        expected.insert(&message.number, (&message.text, message.self_explanatory));
    }
    let mut numbers: Vec<String> = expected
        .iter()
        .filter(|(number, (text, flag))| {
            after
                .get(*number)
                .is_none_or(|stored| stored.text != *text || stored.self_explanatory != *flag)
        })
        .map(|(number, _)| (*number).to_owned())
        .collect();
    numbers.extend(
        after
            .keys()
            .filter(|number| !expected.contains_key(*number))
            .map(|number| (*number).to_owned()),
    );
    numbers
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(number: &str, text: &str, self_explanatory: bool) -> Message {
        Message {
            number: number.to_owned(),
            text: text.to_owned(),
            self_explanatory,
            last_changed_by: None,
            last_changed_on: None,
        }
    }

    fn class(messages: Vec<Message>) -> MessageClassDocument {
        MessageClassDocument {
            name: "ZSAMPLE".to_owned(),
            language: "EN".to_owned(),
            master_language: "EN".to_owned(),
            description: "Sample & messages".to_owned(),
            package: "ZSAMPLE_PKG".to_owned(),
            messages,
        }
    }

    fn change(number: &str, text: Option<&str>, flag: Option<bool>) -> MessageChange {
        MessageChange {
            number: number.to_owned(),
            text: text.map(str::to_owned),
            self_explanatory: flag,
        }
    }

    fn row(language: &str, state: &str, self_definition: &str, lines: &str) -> DocumentationRow {
        DocumentationRow {
            language: language.to_owned(),
            doc_type: "E".to_owned(),
            state: state.to_owned(),
            self_definition: self_definition.to_owned(),
            text_lines: lines.to_owned(),
        }
    }

    #[test]
    fn parses_the_document_sap_serves() {
        let xml = std::fs::read_to_string("testdata/message_class/zsample.xml").unwrap();
        let document = parse_document(&xml).unwrap();
        assert_eq!(document.name, "ZSAMPLE");
        assert_eq!(document.package, "$TMP");
        assert_eq!(document.master_language, "EN");
        assert_eq!(document.description, "Sample message class");
        assert_eq!(document.messages.len(), 2);
        assert_eq!(document.messages[0].text, "Value &1 is not allowed");
        assert!(document.messages[0].self_explanatory);
        assert!(!document.messages[1].self_explanatory);
        assert_eq!(
            document.messages[1].last_changed_by.as_deref(),
            Some("DEVUSER1")
        );
    }

    #[test]
    fn refuses_texts_sap_would_reject_or_change() {
        let too_long = "x".repeat(TEXT_MAX + 1);
        let cases = [
            (change("1", Some("a"), None), "message_number_invalid"),
            (change("001", Some("   "), None), "message_text_empty"),
            (
                change("001", Some(&too_long), None),
                "message_text_too_long",
            ),
            (change("001", Some("a\tb"), None), "message_text_unusable"),
            (
                change("001", Some("ends "), None),
                "message_text_trailing_whitespace",
            ),
        ];
        for (request, code) in cases {
            assert_eq!(validate_changes(&[request]).unwrap_err().code(), code);
        }
        assert_eq!(
            validate_changes(&[
                change("001", Some("a"), None),
                change("001", None, Some(true))
            ])
            .unwrap_err()
            .code(),
            "message_number_duplicate"
        );
        assert!(validate_changes(&[change("001", Some(&"x".repeat(TEXT_MAX)), None)]).is_ok());
    }

    #[test]
    fn counts_length_as_sap_does() {
        // One character outside the BMP takes two UTF-16 units, as in ABAP.
        let text = format!("{}😀", "x".repeat(TEXT_MAX - 1));
        assert_eq!(
            validate_changes(&[change("001", Some(&text), None)])
                .unwrap_err()
                .code(),
            "message_text_too_long"
        );
    }

    #[test]
    fn plans_creates_updates_and_no_ops() {
        let document = class(vec![
            message("001", "One", true),
            message("002", "Two", false),
        ]);
        let plan = plan_changes(
            &document,
            &[
                change("003", Some("Three"), None),
                change("001", Some("One"), None),
                change("002", None, Some(true)),
            ],
        )
        .unwrap();
        assert_eq!(plan.creates, vec![message("003", "Three", true)]);
        assert_eq!(plan.updates, vec![message("002", "Two", true)]);
        assert_eq!(plan.unchanged, vec!["001"]);
    }

    #[test]
    fn a_new_message_needs_a_text() {
        let error = plan_changes(&class(vec![]), &[change("004", None, Some(false))]).unwrap_err();
        assert_eq!(error.code(), "message_new_needs_text");
    }

    #[test]
    fn guards_real_long_texts_only() {
        let marker = row("D", "N", "3", "00000");
        let english = row("E", "A", "", "00004");
        let german = row("D", "A", "", "00004");
        assert!(check_long_text(&message("001", "x", true), &[marker]).is_ok());
        assert!(
            check_long_text(&message("001", "x", false), std::slice::from_ref(&english)).is_ok()
        );
        for (msg, rows) in [
            (message("001", "x", true), vec![english]),
            (message("001", "x", false), vec![german]),
        ] {
            assert_eq!(
                check_long_text(&msg, &rows).unwrap_err().code(),
                "message_long_text_at_risk"
            );
        }
    }

    #[test]
    fn the_body_carries_everything_sap_would_otherwise_clear() {
        let body = messages_body(
            &class(vec![]),
            &[message("005", "Value <&1> isn't \"ok\"", false)],
            Some("HANDLE"),
            &[],
        );
        assert!(
            body.contains(r#"adtcore:description="Sample &amp; messages""#),
            "{body}"
        );
        assert!(body.contains(r#"adtcore:language="EN""#));
        assert!(body.contains(r#"adtcore:packageRef adtcore:name="ZSAMPLE_PKG""#));
        assert!(body.contains(
            r#"mc:msgtext="Value &lt;&amp;1&gt; isn&apos;t &quot;ok&quot;" mc:selfexplainatory="false" mc:documented="true" mc:lockhandle="HANDLE""#
        ), "{body}");
        let parsed = roxmltree::Document::parse(&body).unwrap();
        assert_eq!(parsed.root_element().tag_name().name(), "messageClass");
        let created = messages_body(&class(vec![]), &[message("006", "New", true)], None, &[]);
        assert!(!created.contains("lockhandle"), "{created}");
    }

    fn recorded(
        number: &str,
        before: Option<(&str, bool)>,
        after: (&str, bool),
    ) -> RecordedMessage {
        let state = |(text, flag): (&str, bool)| MessageState {
            text: text.to_owned(),
            self_explanatory: flag,
        };
        RecordedMessage {
            number: number.to_owned(),
            before: before.map(state),
            after: state(after),
        }
    }

    #[test]
    fn an_undo_sorts_each_message_by_what_the_class_holds_now() {
        let entry = [
            recorded("001", Some(("Old", true)), ("New", true)),
            recorded("002", None, ("Added", true)),
            recorded("003", Some(("Was", true)), ("Wrote", false)),
            recorded("004", None, ("Gone", true)),
            recorded("005", Some(("Before", true)), ("After", true)),
        ];
        let now = class(vec![
            message("001", "New", true),
            message("002", "Added", true),
            message("003", "Was", true),
            message("005", "Someone else", true),
        ]);

        let plan = plan_undo(&entry, &now);

        assert_eq!(
            plan.restores
                .iter()
                .map(|m| (m.number.as_str(), m.text.as_str()))
                .collect::<Vec<_>>(),
            [("001", "Old"), ("005", "Before")]
        );
        assert_eq!(plan.deletes, ["002"]);
        assert_eq!(plan.already_reverted, ["003", "004"]);
        assert_eq!(plan.moved, ["005"]);
    }

    #[test]
    fn a_deletion_rides_in_the_same_body() {
        let body = messages_body(&class(vec![]), &[], Some("HANDLE"), &["007".to_owned()]);
        assert!(
            body.contains(r#"<mc:deletedmessages mc:msgno="007"/></mc:messageClass>"#),
            "{body}"
        );
        assert!(roxmltree::Document::parse(&body).is_ok());
    }

    #[test]
    fn read_back_names_every_message_that_moved() {
        let before = class(vec![
            message("001", "One", true),
            message("002", "Two", true),
        ]);
        let plan = plan_changes(&before, &[change("003", Some("Three"), None)]).unwrap();
        let good = class(vec![
            message("001", "One", true),
            message("002", "Two", true),
            message("003", "Three", true),
        ]);
        assert!(mismatches(&before, &plan, &good).is_empty());
        let bad = class(vec![
            message("001", "One", false),
            message("003", "Three", true),
            message("009", "Stray", true),
        ]);
        assert_eq!(mismatches(&before, &plan, &bad), vec!["001", "002", "009"]);
    }

    #[test]
    fn a_class_outside_a_local_package_needs_a_transport() {
        let policy = EditPolicy {
            customer_namespaces: vec!["Z*".to_owned()],
            edit_packages: None,
            allow_temporary_package: true,
        };
        let document = class(vec![]);
        assert_eq!(
            check_writable(&document, &policy, None).unwrap_err().code(),
            "message_class_transport_required"
        );
        assert!(check_writable(&document, &policy, Some("A4HK900001")).is_ok());
        let local = MessageClassDocument {
            package: "$TMP".to_owned(),
            ..class(vec![])
        };
        assert!(check_writable(&local, &policy, None).is_ok());
        let translated = MessageClassDocument {
            language: "DE".to_owned(),
            ..local
        };
        assert_eq!(
            check_writable(&translated, &policy, None)
                .unwrap_err()
                .code(),
            "message_class_language_mismatch"
        );
    }
}
