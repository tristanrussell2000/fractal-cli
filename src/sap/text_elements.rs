//! Text elements: the text pool of a program, function group or class.
//!
//! The pool is its own ADT resource, `/sap/bc/adt/textelements/<owners>/<name>`,
//! with one plain-text document per section under `source/<section>`. It locks
//! on its own URI and activates there. While a pool is staged, SAP's syntax
//! check of its program's inactive version fails, so a write activates at once.
//!
//! A pool's document names who last activated it, not who staged it, so
//! another user's staged texts are found in `DWINACTIV`, where SAP files a
//! pool as `REPT` under its program's name.
//!
//! A write is a key-by-key merge: every entry the caller does not name is
//! written back as read, under the pool's lock. ADT renders a parameter with no
//! selection text as `?...`; written back, SAP would store that literally, so
//! such entries are never written.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderMap, HeaderValue};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::{
    activation_request::activate_and_confirm,
    adt_version::AdtVersion,
    client::{SapClient, SapClientError},
    edit_session::{
        AdtEditSessionError, AdtObjectLock, LockedError, TRANSPORT_REFUSED, lock_left,
        stateful_session_headers, with_object_lock,
    },
    editable_source::{
        AdtEditTargetValidationError, canonicalize_transport_request, validate_customer_namespace,
        validate_object_name,
    },
    package_authorization::{
        PackageAuthorizationError, authorize_known_package, package_of_object_xml,
    },
    repository_kind::{RepositoryKind, uri_under},
    table::{QueryOptions, TableError, run_query},
    transport_check::{TransportRefusal, explain_refusal, is_transport_refusal},
};
use crate::config::EditPolicy;
use crate::journal::JournalError;
use crate::journal::entry::{
    EntryRecord, EntryStatus, JournalEntry, ObjectRef, RecordedText, TextState,
};
use crate::journal::recorder::{AfterImages, Journal};
use crate::reportable_error::{Report, ReportableError};

const POOLS: &str = "/sap/bc/adt/textelements";
const POOL_MEDIA_TYPE: &str = "application/vnd.sap.adt.textelements.v1+xml";
/// `TEXTPOOL-ENTRY` holds 132 characters.
pub const SYMBOL_MAX: usize = 132;
/// A selection text is at most 30 characters.
pub const SELECTION_MAX: usize = 30;
/// SAP cuts a list header to 71 characters and a column header to 255.
const LIST_HEADER_MAX: usize = 71;
const COLUMN_HEADER_MAX: usize = 255;
const SELECTION_NAME_WIDTH: usize = 8;
const UNSET_SELECTION: &str = "?...";
const MAX_LENGTH: &str = "@MaxLength:";
const DICTIONARY_REFERENCE: &str = "@DDICReference";
const HEADINGS: [&str; 5] = [
    "listHeader",
    "columnHeader_1",
    "columnHeader_2",
    "columnHeader_3",
    "columnHeader_4",
];

/// What owns a text pool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TextOwner {
    #[serde(rename = "PROG")]
    Program,
    #[serde(rename = "CLAS")]
    Class,
    #[serde(rename = "FUGR")]
    FunctionGroup,
}

impl TextOwner {
    #[must_use]
    pub const fn from_kind(kind: RepositoryKind) -> Option<Self> {
        match kind {
            RepositoryKind::Prog => Some(Self::Program),
            RepositoryKind::Clas => Some(Self::Class),
            RepositoryKind::Fugr => Some(Self::FunctionGroup),
            _ => None,
        }
    }

    #[must_use]
    pub const fn kind(self) -> RepositoryKind {
        match self {
            Self::Program => RepositoryKind::Prog,
            Self::Class => RepositoryKind::Clas,
            Self::FunctionGroup => RepositoryKind::Fugr,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        self.kind().as_str()
    }

    const fn collection(self) -> &'static str {
        match self {
            Self::Program => "programs",
            Self::Class => "classes",
            Self::FunctionGroup => "functiongroups",
        }
    }

    /// A class has text symbols only.
    #[must_use]
    pub const fn sections(self) -> &'static [TextSection] {
        match self {
            Self::Class => &[TextSection::Symbols],
            Self::Program | Self::FunctionGroup => &[
                TextSection::Symbols,
                TextSection::Selections,
                TextSection::Headings,
            ],
        }
    }

    /// The program the pool belongs to, which names it in `DWINACTIV`: a
    /// group's main program, or a class's pool padded with `=` to 30.
    fn pool_program(self, name: &str) -> String {
        match self {
            Self::Program => name.to_owned(),
            Self::FunctionGroup => {
                match name.strip_prefix('/').and_then(|rest| rest.split_once('/')) {
                    Some((namespace, group)) => format!("/{namespace}/SAPL{group}"),
                    None => format!("SAPL{name}"),
                }
            }
            Self::Class => format!("{name:=<30}CP"),
        }
    }

    #[must_use]
    pub fn pool_uri(self, name: &str) -> String {
        uri_under(&format!("{POOLS}/{}", self.collection()), name)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextSection {
    Symbols,
    Selections,
    Headings,
}

impl TextSection {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Symbols => "symbols",
            Self::Selections => "selections",
            Self::Headings => "headings",
        }
    }

    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value.to_ascii_lowercase().as_str() {
            "symbol" | "symbols" => Some(Self::Symbols),
            "selection" | "selections" => Some(Self::Selections),
            "heading" | "headings" => Some(Self::Headings),
            _ => None,
        }
    }

    fn media_type(self) -> String {
        format!("application/vnd.sap.adt.textelements.{}.v1", self.as_str())
    }
}

/// One entry of a section as SAP serves it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextEntry {
    pub key: String,
    pub text: String,
    /// A symbol's `@MaxLength`.
    pub max_length: Option<usize>,
    pub dictionary_reference: bool,
    /// Any other annotation line, kept as served.
    pub annotations: Vec<String>,
}

impl TextEntry {
    /// `None` for what holds no text: an unset selection or an empty heading.
    fn state(&self, section: TextSection) -> Option<TextState> {
        let empty = match section {
            TextSection::Selections => self.text == UNSET_SELECTION && !self.dictionary_reference,
            TextSection::Headings => self.text.is_empty(),
            TextSection::Symbols => false,
        };
        (!empty).then(|| TextState {
            text: self.text.clone(),
            max_length: self.max_length,
            dictionary_reference: self.dictionary_reference,
        })
    }
}

#[derive(Debug, Error)]
pub enum TextElementsError {
    #[error(transparent)]
    Validation(#[from] AdtEditTargetValidationError),
    #[error(transparent)]
    Package(#[from] PackageAuthorizationError),
    #[error(transparent)]
    Lock(#[from] AdtEditSessionError),
    #[error(transparent)]
    Journal(#[from] JournalError),
    #[error("{owner} {name} does not exist")]
    NotFound { owner: &'static str, name: String },
    #[error("who has the text elements of {name} staged could not be read: {source}")]
    StagedUnreadable {
        name: String,
        #[source]
        source: Box<TableError>,
    },
    #[error("the text elements of {name} could not be read: {source}")]
    Read {
        name: String,
        #[source]
        source: SapClientError,
    },
    #[error("line {line} of {name}'s {section} is neither an annotation nor KEY=TEXT")]
    Parse {
        name: String,
        section: &'static str,
        line: usize,
    },
    #[error("a class has text symbols only, so it takes no {0}")]
    SectionNotTaken(&'static str),
    #[error("nothing to change: name at least one text")]
    Empty,
    #[error("{section} {key} is named twice")]
    Duplicate { section: &'static str, key: String },
    #[error("{key} is not a text symbol key: three letters or digits")]
    SymbolKey { key: String },
    #[error("{key} is not a heading: listHeader or columnHeader_1 to columnHeader_4")]
    HeadingKey { key: String },
    #[error("{name} has no parameter or select-option {key}")]
    UnknownSelection { name: String, key: String },
    #[error("{section} {key} is {length} characters, and at most {max} fit")]
    TooLong {
        section: &'static str,
        key: String,
        length: usize,
        max: usize,
    },
    #[error("--max-length for {key} names no symbol the pool holds or this write sets")]
    MaxLengthWithoutSymbol { key: String },
    #[error("{section} {key} holds no text to remove")]
    NothingToRemove { section: &'static str, key: String },
    #[error("{name} is in package {package}, which is transportable, so --transport is needed")]
    TransportRequired { name: String, package: String },
    #[error(
        "{author} has staged a change to the text elements of {name}, which activating would publish"
    )]
    StagedByAnother { name: String, author: String },
    #[error("the text elements of {name} changed while this write waited for the lock")]
    Changed { name: String },
    #[error("SAP refused the {section} of {name}: {source}")]
    Write {
        name: String,
        section: &'static str,
        #[source]
        source: Box<SapClientError>,
        refusal: Option<Box<TransportRefusal>>,
        /// Sections stored before the refusal, inactive.
        written: Vec<&'static str>,
    },
    #[error("the text elements of {name} were stored but did not activate: {reason}")]
    NotActivated { name: String, reason: String },
    #[error("the active text elements of {name} do not hold what was written, in: {keys}")]
    NotApplied { name: String, keys: String },
    #[error("{0}")]
    AbandonedLock(Box<Self>),
}

impl LockedError for TextElementsError {
    fn abandoned_lock(cause: Box<Self>) -> Self {
        Self::AbandonedLock(cause)
    }
}

impl ReportableError for TextElementsError {
    fn report(&self) -> Report {
        match self {
            Self::Validation(error) => error.report(),
            Self::Package(error) => error.report(),
            Self::Lock(error) => error.report(),
            Self::Journal(error) => error.report(),
            Self::NotFound { owner, name } => Report::new("object_not_found")
                .with_hint("Check the name, or search for it.")
                .with_command(crate::suggested_command::object_search(owner, name)),
            Self::Read { source, .. } => source.report().with_code("text_elements_unreadable"),
            Self::StagedUnreadable { source, .. } => {
                source.report().with_code("text_elements_staged_unreadable")
            }
            Self::Parse { .. } => Report::new("text_elements_unparsable")
                .with_hint("SAP served a line Fractal does not recognise, so nothing was written."),
            Self::SectionNotTaken(_) => Report::new("text_section_not_taken")
                .with_hint("Pass --symbol only: a class has no selection texts or list headings."),
            Self::Empty => Report::new("text_nothing_to_change")
                .with_hint("Pass --symbol, --selection, --heading, --max-length or --remove."),
            Self::Duplicate { .. } => Report::new("text_key_named_twice")
                .with_hint("Name each key once per command."),
            Self::SymbolKey { .. } => Report::new("text_symbol_key_invalid")
                .with_hint("A text symbol key is three letters or digits, such as 001 or A01; ABAP reads it as TEXT-001."),
            Self::HeadingKey { .. } => Report::new("text_heading_key_invalid")
                .with_hint("The list headings are listHeader and columnHeader_1 to columnHeader_4."),
            Self::UnknownSelection { .. } => Report::new("text_selection_unknown")
                .with_hint("A selection text belongs to a PARAMETERS or SELECT-OPTIONS name in the source. `fractal text list` shows the names."),
            Self::TooLong { .. } => Report::new("text_too_long")
                .with_hint("Shorten it. For a symbol, --max-length raises its limit up to 132."),
            Self::MaxLengthWithoutSymbol { .. } => Report::new("text_max_length_without_symbol")
                .with_hint("Set the symbol's text with --symbol in the same command."),
            Self::NothingToRemove { .. } => Report::new("text_nothing_to_remove")
                .with_hint("`fractal text list` shows what the pool holds."),
            Self::TransportRequired { .. } => Report::new("transport_required")
                .with_hint("Pass --transport with a modifiable request."),
            Self::StagedByAnother { .. } => Report::new("text_elements_staged_by_another")
                .with_hint("Nothing was written. Ask them to activate or discard their change, then retry."),
            Self::Changed { .. } => Report::new("text_elements_changed")
                .with_hint("Nothing was written. Someone saved the texts in between; run the command again."),
            Self::Write {
                written,
                source,
                refusal,
                ..
            } => {
                let cause = source.report().with_code(if is_transport_refusal(source) {
                    TRANSPORT_REFUSED
                } else {
                    "text_elements_write_failed"
                });
                let landed = if written.is_empty() {
                    "Nothing was written.".to_owned()
                } else {
                    format!(
                        "The {} were stored inactive before the refusal, and nothing was activated.",
                        written.join(" and ")
                    )
                };
                TransportRefusal::explain(refusal.as_deref(), Report { hint: None, ..cause })
                    .led_by(&landed)
            }
            Self::NotActivated { .. } => Report::new("text_elements_not_activated")
                .with_hint("The texts are stored inactive, and while they are, the program's syntax check fails. Fix the cause and run the command again, or activate them in Eclipse."),
            Self::NotApplied { .. } => Report::new("text_elements_not_applied")
                .with_hint("SAP accepted the write, but reading the active texts back disagrees. `fractal text list --version active` shows what is running."),
            Self::AbandonedLock(cause) => lock_left(cause.report()),
        }
    }
}

/// A text pool, section by section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextPool {
    pub owner: TextOwner,
    pub name: String,
    pub package: Option<String>,
    pub sections: BTreeMap<TextSection, Vec<TextEntry>>,
}

/// Reads a text pool: the newest saved version, or the active one.
///
/// # Errors
///
/// Returns [`TextElementsError`] for an invalid name, a missing owner, or a
/// pool that cannot be read or parsed.
pub async fn read_texts(
    sap: &SapClient,
    owner: TextOwner,
    name: &str,
    version: Option<AdtVersion>,
) -> Result<TextPool, TextElementsError> {
    let name = validate_object_name(name).map_err(AdtEditTargetValidationError::InvalidObject)?;
    let uri = owner.pool_uri(&name);
    let document = read_pool_document(sap, owner, &name, &uri).await?;
    let sections = read_sections(sap, &name, &uri, owner.sections(), version, false).await?;
    Ok(TextPool {
        owner,
        package: package_of_object_xml(&document).ok().flatten(),
        name,
        sections,
    })
}

/// What `text set` was asked to do.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TextChanges {
    pub symbols: Vec<(String, String)>,
    pub selections: Vec<(String, String)>,
    pub headings: Vec<(String, String)>,
    pub max_lengths: Vec<(String, usize)>,
    pub removals: Vec<(TextSection, String)>,
}

impl TextChanges {
    const fn is_empty(&self) -> bool {
        self.symbols.is_empty()
            && self.selections.is_empty()
            && self.headings.is_empty()
            && self.max_lengths.is_empty()
            && self.removals.is_empty()
    }
}

/// What `text set` did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextSetResult {
    pub owner: TextOwner,
    pub name: String,
    pub package: String,
    pub transport: Option<String>,
    pub changed: Vec<RecordedText>,
    /// Named, and already holding what was asked.
    pub unchanged: Vec<String>,
    pub still_locked: bool,
}

/// Sets and removes text elements, activating the pool.
///
/// # Errors
///
/// Returns [`TextElementsError`] for an invalid request, the namespace,
/// package and transport rules, another user's staged texts, a refused lock or
/// write, a failed activation, or a read-back that disagrees.
pub async fn set_texts(
    sap: &mut SapClient,
    policy: &EditPolicy,
    owner: TextOwner,
    name: &str,
    changes: &TextChanges,
    transport: Option<&str>,
    journal: Option<&Journal>,
) -> Result<TextSetResult, TextElementsError> {
    if changes.is_empty() {
        return Err(TextElementsError::Empty);
    }
    validate_request(owner, changes)?;
    let name = validate_object_name(name).map_err(AdtEditTargetValidationError::InvalidObject)?;
    validate_customer_namespace(&name, &policy.customer_namespaces)
        .map_err(AdtEditTargetValidationError::from)?;
    let transport =
        canonicalize_transport_request(transport).map_err(AdtEditTargetValidationError::from)?;
    let target = Target::settle(sap, policy, owner, name, transport).await?;

    let current = target.read(sap, false).await?;
    let (plan, unchanged) = plan_changes(&target.name, &current, changes)?;
    let mut result = TextSetResult {
        owner,
        name: target.name.clone(),
        package: target.package.clone(),
        transport: target.transport.clone(),
        changed: plan.clone(),
        unchanged,
        still_locked: false,
    };
    if plan.is_empty() {
        return Ok(result);
    }
    result.still_locked = target
        .apply(sap, &plan, journal, |locked| {
            plan_changes(&target.name, locked, changes).map(|(plan, _)| plan)
        })
        .await?;
    Ok(result)
}

/// A pool settled for writing: its URI, package and transport.
struct Target {
    owner: TextOwner,
    name: String,
    uri: String,
    package: String,
    transport: Option<String>,
}

impl Target {
    async fn settle(
        sap: &mut SapClient,
        policy: &EditPolicy,
        owner: TextOwner,
        name: String,
        transport: Option<String>,
    ) -> Result<Self, TextElementsError> {
        let uri = owner.pool_uri(&name);
        let document = read_pool_document(sap, owner, &name, &uri).await?;
        let package = package_of_object_xml(&document)
            .ok()
            .flatten()
            .unwrap_or_default();
        authorize_known_package(policy, &name, &package)?;
        if transport.is_none() && !package.starts_with('$') {
            return Err(TextElementsError::TransportRequired { name, package });
        }
        if let Some(author) = staged_by_another(sap, owner, &name).await? {
            return Err(TextElementsError::StagedByAnother { name, author });
        }
        Ok(Self {
            owner,
            name,
            uri,
            package,
            transport,
        })
    }

    async fn read(
        &self,
        sap: &SapClient,
        stateful: bool,
    ) -> Result<BTreeMap<TextSection, Vec<TextEntry>>, TextElementsError> {
        read_sections(
            sap,
            &self.name,
            &self.uri,
            self.owner.sections(),
            None,
            stateful,
        )
        .await
    }

    /// Writes `plan` under the pool's lock, activates and verifies it.
    /// `replan` makes the plan again from what the lock sees; a different
    /// plan means someone saved in between. Returns whether the lock is
    /// still held.
    async fn apply(
        &self,
        sap: &mut SapClient,
        plan: &[RecordedText],
        journal: Option<&Journal>,
        replan: impl Fn(
            &BTreeMap<TextSection, Vec<TextEntry>>,
        ) -> Result<Vec<RecordedText>, TextElementsError>
        + Sync,
    ) -> Result<bool, TextElementsError> {
        let released = with_object_lock(sap, &self.uri, self.transport.as_deref(), async |sap, lock| {
            let locked = self.read(sap, true).await?;
            if replan(&locked)? != plan {
                return Err(TextElementsError::Changed {
                    name: self.name.clone(),
                });
            }
            let entry = journal
                .map(|journal| {
                    journal.begin_text_write(
                        self.owner,
                        ObjectRef {
                            name: self.name.clone(),
                            uri: self.uri.clone(),
                        },
                        plan.to_vec(),
                        lock.transport().map(str::to_owned),
                    )
                })
                .transpose()?;
            match self.put_sections(sap, lock, &locked, plan).await {
                Ok(()) => Ok(entry),
                Err(error) => {
                    if let (Some(journal), Some(entry)) = (journal, entry) {
                        let nothing_landed =
                            matches!(&error, TextElementsError::Write { written, .. } if written.is_empty());
                        if nothing_landed {
                            journal.failed(entry)?;
                        } else {
                            journal.unverified(entry, &AfterImages::new())?;
                        }
                    }
                    Err(error)
                }
            }
        })
        .await?;
        let outcome = self.activate_and_verify(sap, plan).await;
        if let (Some(journal), Some(entry)) = (journal, released.value) {
            if outcome.is_ok() {
                journal.succeeded(entry, &AfterImages::new())?;
            } else {
                journal.unverified(entry, &AfterImages::new())?;
            }
        }
        outcome.map_err(|error| error.abandoned_if(released.still_locked))?;
        Ok(released.still_locked)
    }

    async fn put_sections(
        &self,
        sap: &mut SapClient,
        lock: &AdtObjectLock,
        locked: &BTreeMap<TextSection, Vec<TextEntry>>,
        plan: &[RecordedText],
    ) -> Result<(), TextElementsError> {
        let mut written = Vec::new();
        for section in self.owner.sections() {
            let changes: Vec<&RecordedText> = plan
                .iter()
                .filter(|change| change.section == *section)
                .collect();
            if changes.is_empty() {
                continue;
            }
            let entries = merged(
                *section,
                locked.get(section).map_or(&[][..], Vec::as_slice),
                &changes,
            );
            let body = serialize_section(*section, &entries);
            let mut headers = stateful_session_headers();
            headers.insert(
                CONTENT_TYPE,
                HeaderValue::from_str(&format!("{}; charset=utf-8", section.media_type()))
                    .expect("a static media type"),
            );
            let mut query = vec![("lockHandle", lock.handle())];
            if let Some(transport) = lock.transport() {
                query.push(("corrNr", transport));
            }
            let path = format!("{}/source/{}", self.uri, section.as_str());
            if let Err(source) = sap.put_text(&path, &query, &body, headers).await {
                let refusal = explain_refusal(
                    sap,
                    &self.uri,
                    lock.transport(),
                    &source,
                    stateful_session_headers(),
                )
                .await;
                return Err(TextElementsError::Write {
                    name: self.name.clone(),
                    section: section.as_str(),
                    source: Box::new(source),
                    refusal,
                    written,
                });
            }
            written.push(section.as_str());
        }
        Ok(())
    }

    async fn activate_and_verify(
        &self,
        sap: &mut SapClient,
        plan: &[RecordedText],
    ) -> Result<(), TextElementsError> {
        activate_and_confirm(sap, &self.uri, &self.name, &self.uri)
            .await
            .map_err(|reason| TextElementsError::NotActivated {
                name: self.name.clone(),
                reason,
            })?;
        let sections: Vec<TextSection> = self
            .owner
            .sections()
            .iter()
            .copied()
            .filter(|section| plan.iter().any(|change| change.section == *section))
            .collect();
        let active = read_sections(
            sap,
            &self.name,
            &self.uri,
            &sections,
            Some(AdtVersion::Active),
            false,
        )
        .await?;
        let missed: Vec<String> = plan
            .iter()
            .filter(|change| state_of(&active, change.section, &change.key) != change.after)
            .map(|change| format!("{} {}", change.section.as_str(), change.key))
            .collect();
        if missed.is_empty() {
            Ok(())
        } else {
            Err(TextElementsError::NotApplied {
                name: self.name.clone(),
                keys: missed.join(", "),
            })
        }
    }
}

/// One side of a recorded text, for people: the text, with its room or its
/// Dictionary reference.
#[must_use]
pub fn describe_state(state: Option<&TextState>) -> String {
    state.map_or_else(
        || "(none)".to_owned(),
        |state| {
            let mut described = format!("{:?}", state.text);
            if let Some(length) = state.max_length {
                let _ = write!(described, "  (room {length})");
            }
            if state.dictionary_reference {
                described.push_str("  (from the Dictionary)");
            }
            described
        },
    )
}

/// Which recorded write to reverse, and how.
#[derive(Debug, Clone, Copy)]
pub struct TextUndoRequest<'a> {
    pub entry: &'a JournalEntry,
    pub transport: Option<&'a str>,
    /// Reverse texts changed since the write too.
    pub force: bool,
    pub dry_run: bool,
}

/// What undoing a text write did, or would do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextUndoResult {
    pub entry_id: String,
    pub owner: TextOwner,
    pub name: String,
    pub transport: Option<String>,
    pub restored: Vec<RecordedText>,
    pub already_reverted: Vec<String>,
    /// Changed by someone since the write, and reversed anyway under --force.
    pub overridden: Vec<String>,
    pub still_locked: bool,
}

#[derive(Debug, Error)]
pub enum TextUndoError {
    #[error("journal entry {id} records no text write")]
    NotATextWrite { id: String },
    #[error("journal entry {id} is {status} and has no result to undo")]
    Unresolved { id: String, status: String },
    #[error("journal entry {id} has already been undone")]
    AlreadyUndone { id: String },
    #[error(
        "the text elements of {name} have changed since journal entry {id} wrote them, in: {keys}"
    )]
    Moved {
        id: String,
        name: String,
        keys: String,
    },
    #[error(transparent)]
    Texts(#[from] TextElementsError),
    #[error(transparent)]
    Journal(#[from] JournalError),
}

impl ReportableError for TextUndoError {
    fn report(&self) -> Report {
        match self {
            Self::NotATextWrite { .. } => Report::new("undo_not_a_text_write")
                .with_hint("`fractal journal show` prints what the entry records."),
            Self::Unresolved { .. } => Report::new("undo_entry_unresolved")
                .with_hint("Only a write recorded as having succeeded can be reversed. `fractal text list` shows what the pool holds."),
            Self::AlreadyUndone { .. } => Report::new("undo_already_undone")
                .with_hint("The texts are already back the way they were."),
            Self::Moved { .. } => Report::new("undo_texts_changed_since")
                .with_hint("Nothing was written. Undoing now would discard the later change. Read the pool with `fractal text list`; pass --force to put back what the entry recorded anyway."),
            Self::Texts(error) => error.report(),
            Self::Journal(error) => error.report(),
        }
    }
}

/// Reverses a recorded `text set`, or reports what reversing would do.
///
/// # Errors
///
/// Returns [`TextUndoError`] when the entry cannot be undone, a text has
/// changed since and the undo is not forced, or the write fails.
pub async fn undo_texts(
    sap: &mut SapClient,
    policy: &EditPolicy,
    journal: &Journal,
    request: TextUndoRequest<'_>,
) -> Result<TextUndoResult, TextUndoError> {
    let TextUndoRequest {
        entry,
        transport,
        force,
        dry_run,
    } = request;
    match entry.status {
        EntryStatus::Undone => {
            return Err(TextUndoError::AlreadyUndone {
                id: entry.id.clone(),
            });
        }
        status if !status.is_undoable() => {
            return Err(TextUndoError::Unresolved {
                id: entry.id.clone(),
                status: status.as_str().to_owned(),
            });
        }
        _ => {}
    }
    let EntryRecord::TextWrite { owner, pool, texts } = &entry.record else {
        return Err(TextUndoError::NotATextWrite {
            id: entry.id.clone(),
        });
    };
    let transport = canonicalize_transport_request(transport)
        .map_err(AdtEditTargetValidationError::from)
        .map_err(TextElementsError::from)?;
    let target = Target::settle(sap, policy, *owner, pool.name.clone(), transport).await?;
    let current = target.read(sap, false).await?;
    let plan = plan_undo(texts, &current);
    if !plan.moved.is_empty() && !force {
        return Err(TextUndoError::Moved {
            id: entry.id.clone(),
            name: target.name,
            keys: plan.moved.join(", "),
        });
    }
    let mut result = TextUndoResult {
        entry_id: entry.id.clone(),
        owner: *owner,
        name: target.name.clone(),
        transport: target.transport.clone(),
        restored: plan.restores.clone(),
        already_reverted: plan.already_reverted.clone(),
        overridden: plan.moved.clone(),
        still_locked: false,
    };
    if dry_run {
        return Ok(result);
    }
    if !plan.restores.is_empty() {
        result.still_locked = target
            .apply(sap, &plan.restores, None, |locked| {
                Ok(plan_undo(texts, locked).restores)
            })
            .await?;
    }
    let mut undone = entry.clone();
    undone.undone();
    journal.entries().update(&undone)?;
    Ok(result)
}

#[derive(Debug, Default)]
struct TextUndoPlan {
    restores: Vec<RecordedText>,
    already_reverted: Vec<String>,
    moved: Vec<String>,
}

fn plan_undo(
    recorded: &[RecordedText],
    current: &BTreeMap<TextSection, Vec<TextEntry>>,
) -> TextUndoPlan {
    let mut plan = TextUndoPlan::default();
    for text in recorded {
        let label = format!("{} {}", text.section.as_str(), text.key);
        let now = state_of(current, text.section, &text.key);
        if now == text.before {
            plan.already_reverted.push(label);
            continue;
        }
        if now != text.after {
            plan.moved.push(label);
        }
        plan.restores.push(RecordedText {
            section: text.section,
            key: text.key.clone(),
            before: now,
            after: text.before.clone(),
        });
    }
    plan
}

/// Another user who has the pool staged.
async fn staged_by_another(
    sap: &mut SapClient,
    owner: TextOwner,
    name: &str,
) -> Result<Option<String>, TextElementsError> {
    let query = format!(
        "SELECT uname FROM dwinactiv WHERE object = 'REPT' AND obj_name = '{}'",
        owner.pool_program(name).replace('\'', "''")
    );
    let caller = sap.username().to_owned();
    let result = run_query(
        sap,
        &query,
        &QueryOptions {
            offset: 0,
            limit: 10,
        },
    )
    .await
    .map_err(|source| TextElementsError::StagedUnreadable {
        name: name.to_owned(),
        source: Box::new(source),
    })?;
    Ok(result
        .rows
        .iter()
        .filter_map(|row| row.first().map(|user| user.trim().to_owned()))
        .find(|user| !user.is_empty() && !user.eq_ignore_ascii_case(&caller)))
}

async fn read_pool_document(
    sap: &SapClient,
    owner: TextOwner,
    name: &str,
    uri: &str,
) -> Result<String, TextElementsError> {
    let mut headers = HeaderMap::new();
    headers.insert(ACCEPT, HeaderValue::from_static(POOL_MEDIA_TYPE));
    let bytes = sap
        .get_bytes_with_query_and_headers(uri, &[], headers)
        .await
        .map_err(|source| {
            if source.is_not_found() {
                TextElementsError::NotFound {
                    owner: owner.as_str(),
                    name: name.to_owned(),
                }
            } else {
                TextElementsError::Read {
                    name: name.to_owned(),
                    source,
                }
            }
        })?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

async fn read_sections(
    sap: &SapClient,
    name: &str,
    uri: &str,
    sections: &[TextSection],
    version: Option<AdtVersion>,
    stateful: bool,
) -> Result<BTreeMap<TextSection, Vec<TextEntry>>, TextElementsError> {
    let mut read = BTreeMap::new();
    for section in sections {
        let mut headers = if stateful {
            stateful_session_headers()
        } else {
            HeaderMap::new()
        };
        headers.insert(
            ACCEPT,
            HeaderValue::from_str(&section.media_type()).expect("a static media type"),
        );
        let query: Vec<(&str, &str)> = version
            .map(|version| ("version", version.as_str()))
            .into_iter()
            .collect();
        let bytes = sap
            .get_bytes_with_query_and_headers(
                &format!("{uri}/source/{}", section.as_str()),
                &query,
                headers,
            )
            .await
            .map_err(|source| TextElementsError::Read {
                name: name.to_owned(),
                source,
            })?;
        let raw = String::from_utf8_lossy(&bytes);
        let entries = parse_section(*section, &raw).map_err(|line| TextElementsError::Parse {
            name: name.to_owned(),
            section: section.as_str(),
            line,
        })?;
        read.insert(*section, entries);
    }
    Ok(read)
}

/// Parses one section.
///
/// # Errors
///
/// Returns the 1-based number of a line that is neither an annotation nor
/// `KEY=TEXT`.
pub fn parse_section(section: TextSection, raw: &str) -> Result<Vec<TextEntry>, usize> {
    let mut entries = Vec::new();
    let mut max_length = None;
    let mut dictionary_reference = false;
    let mut annotations = Vec::new();
    for (index, line) in raw.lines().enumerate() {
        let line = line.trim_end_matches('\r');
        if line.trim().is_empty() {
            continue;
        }
        if line.starts_with('@') {
            let length = (section == TextSection::Symbols)
                .then(|| line.strip_prefix(MAX_LENGTH))
                .flatten()
                .and_then(|value| value.trim().parse().ok());
            if length.is_some() {
                max_length = length;
            } else if section == TextSection::Selections
                && line.trim().eq_ignore_ascii_case(DICTIONARY_REFERENCE)
            {
                dictionary_reference = true;
            } else {
                annotations.push(line.to_owned());
            }
            continue;
        }
        let (key, text) = line.split_once('=').ok_or(index + 1)?;
        entries.push(TextEntry {
            key: key.trim_end().to_owned(),
            text: text.to_owned(),
            max_length: max_length.take(),
            dictionary_reference: std::mem::take(&mut dictionary_reference),
            annotations: std::mem::take(&mut annotations),
        });
    }
    Ok(entries)
}

/// Writes one section in SAP's own layout, leaving out unset selections.
#[must_use]
pub fn serialize_section(section: TextSection, entries: &[TextEntry]) -> String {
    let mut blocks: Vec<String> = Vec::new();
    for entry in entries {
        if section == TextSection::Selections && entry.state(section).is_none() {
            continue;
        }
        let mut block = String::new();
        if let Some(length) = entry.max_length.filter(|_| section == TextSection::Symbols) {
            let _ = write!(block, "{MAX_LENGTH}{length}\r\n");
        }
        if entry.dictionary_reference && section == TextSection::Selections {
            let _ = write!(block, "{DICTIONARY_REFERENCE}\r\n");
        }
        for annotation in &entry.annotations {
            let _ = write!(block, "{annotation}\r\n");
        }
        let key = if section == TextSection::Selections {
            format!("{:<SELECTION_NAME_WIDTH$}", entry.key)
        } else {
            entry.key.clone()
        };
        let _ = write!(block, "{key}={}", entry.text);
        blocks.push(block);
    }
    if section == TextSection::Headings {
        let (list, columns) = blocks.split_at(blocks.len().min(1));
        return [list.join(""), columns.join("\r\n")]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("\r\n\r\n");
    }
    blocks.join("\r\n\r\n")
}

/// A section's entries with `changes` applied. Headings come out as SAP's
/// five, in order.
fn merged(
    section: TextSection,
    current: &[TextEntry],
    changes: &[&RecordedText],
) -> Vec<TextEntry> {
    let mut entries: Vec<TextEntry> = if section == TextSection::Headings {
        HEADINGS
            .iter()
            .map(|key| {
                current
                    .iter()
                    .find(|entry| entry.key == *key)
                    .cloned()
                    .unwrap_or_else(|| entry(key, None))
            })
            .collect()
    } else {
        current.to_vec()
    };
    for change in changes {
        let position = entries.iter().position(|entry| entry.key == change.key);
        match (&change.after, position) {
            (None, Some(index)) if section == TextSection::Headings => {
                entries[index].text.clear();
            }
            (None, Some(index)) => {
                entries.remove(index);
            }
            (None, None) => {}
            (Some(state), Some(index)) => {
                let kept = std::mem::take(&mut entries[index].annotations);
                entries[index] = TextEntry {
                    annotations: kept,
                    ..entry(&change.key, Some(state))
                };
            }
            (Some(state), None) => entries.push(entry(&change.key, Some(state))),
        }
    }
    entries
}

fn entry(key: &str, state: Option<&TextState>) -> TextEntry {
    TextEntry {
        key: key.to_owned(),
        text: state.map(|state| state.text.clone()).unwrap_or_default(),
        max_length: state.and_then(|state| state.max_length),
        dictionary_reference: state.is_some_and(|state| state.dictionary_reference),
        annotations: Vec::new(),
    }
}

fn state_of(
    sections: &BTreeMap<TextSection, Vec<TextEntry>>,
    section: TextSection,
    key: &str,
) -> Option<TextState> {
    sections
        .get(&section)?
        .iter()
        .find(|entry| entry.key == key)?
        .state(section)
}

/// The checks that need nothing from SAP.
fn validate_request(owner: TextOwner, changes: &TextChanges) -> Result<(), TextElementsError> {
    let sections = owner.sections();
    let named = [
        (TextSection::Selections, !changes.selections.is_empty()),
        (TextSection::Headings, !changes.headings.is_empty()),
    ];
    for (section, asked) in named {
        let removed = changes
            .removals
            .iter()
            .any(|(removed, _)| *removed == section);
        if (asked || removed) && !sections.contains(&section) {
            return Err(TextElementsError::SectionNotTaken(section.as_str()));
        }
    }
    let mut seen: Vec<(TextSection, String)> = Vec::new();
    let keys = changes
        .symbols
        .iter()
        .map(|(key, _)| (TextSection::Symbols, symbol_key(key)))
        .chain(
            changes
                .selections
                .iter()
                .map(|(key, _)| (TextSection::Selections, key.trim().to_ascii_uppercase())),
        )
        .chain(changes.headings.iter().map(|(key, _)| {
            (
                TextSection::Headings,
                heading_key(key).unwrap_or_else(|| key.clone()),
            )
        }))
        .chain(
            changes
                .removals
                .iter()
                .map(|(section, key)| (*section, canonical_key(*section, key))),
        );
    for key in keys {
        if seen.contains(&key) {
            return Err(TextElementsError::Duplicate {
                section: key.0.as_str(),
                key: key.1,
            });
        }
        seen.push(key);
    }
    for (key, text) in &changes.headings {
        let heading =
            heading_key(key).ok_or_else(|| TextElementsError::HeadingKey { key: key.clone() })?;
        let max = if heading == HEADINGS[0] {
            LIST_HEADER_MAX
        } else {
            COLUMN_HEADER_MAX
        };
        check_length(TextSection::Headings, &heading, text, max)?;
    }
    for (key, text) in &changes.selections {
        check_length(TextSection::Selections, key, text, SELECTION_MAX)?;
    }
    for (key, text) in &changes.symbols {
        check_length(TextSection::Symbols, key, text, SYMBOL_MAX)?;
    }
    for (key, length) in &changes.max_lengths {
        if *length == 0 || *length > SYMBOL_MAX {
            return Err(TextElementsError::TooLong {
                section: "symbols",
                key: symbol_key(key),
                length: *length,
                max: SYMBOL_MAX,
            });
        }
    }
    Ok(())
}

fn check_length(
    section: TextSection,
    key: &str,
    text: &str,
    max: usize,
) -> Result<(), TextElementsError> {
    let length = text.chars().count();
    if length > max {
        return Err(TextElementsError::TooLong {
            section: section.as_str(),
            key: key.to_owned(),
            length,
            max,
        });
    }
    Ok(())
}

fn symbol_key(key: &str) -> String {
    key.trim().to_ascii_uppercase()
}

fn heading_key(key: &str) -> Option<String> {
    HEADINGS
        .iter()
        .find(|heading| heading.eq_ignore_ascii_case(key.trim()))
        .map(|heading| (*heading).to_owned())
}

fn canonical_key(section: TextSection, key: &str) -> String {
    match section {
        TextSection::Headings => heading_key(key).unwrap_or_else(|| key.to_owned()),
        TextSection::Symbols | TextSection::Selections => key.trim().to_ascii_uppercase(),
    }
}

/// The changes, against what the pool holds, and the keys already as asked.
fn plan_changes(
    name: &str,
    current: &BTreeMap<TextSection, Vec<TextEntry>>,
    changes: &TextChanges,
) -> Result<(Vec<RecordedText>, Vec<String>), TextElementsError> {
    let mut targets = symbol_targets(current, changes)?;
    let served: Vec<&str> = current
        .get(&TextSection::Selections)
        .map_or(&[][..], Vec::as_slice)
        .iter()
        .map(|entry| entry.key.as_str())
        .collect();
    for (key, text) in &changes.selections {
        let key = key.trim().to_ascii_uppercase();
        if !served.contains(&key.as_str()) {
            return Err(TextElementsError::UnknownSelection {
                name: name.to_owned(),
                key,
            });
        }
        targets.push((
            TextSection::Selections,
            key,
            Some(TextState {
                text: text.clone(),
                max_length: None,
                dictionary_reference: false,
            }),
        ));
    }
    for (key, text) in &changes.headings {
        let key = heading_key(key).unwrap_or_else(|| key.clone());
        let after = (!text.is_empty()).then(|| TextState {
            text: text.clone(),
            max_length: None,
            dictionary_reference: false,
        });
        targets.push((TextSection::Headings, key, after));
    }
    for (section, key) in &changes.removals {
        let key = canonical_key(*section, key);
        if state_of(current, *section, &key).is_none() {
            return Err(TextElementsError::NothingToRemove {
                section: section.as_str(),
                key,
            });
        }
        targets.push((*section, key, None));
    }
    let mut plan = Vec::new();
    let mut unchanged = Vec::new();
    for (section, key, after) in targets {
        let before = state_of(current, section, &key);
        if before == after {
            unchanged.push(format!("{} {key}", section.as_str()));
        } else {
            plan.push(RecordedText {
                section,
                key,
                before,
                after,
            });
        }
    }
    Ok((plan, unchanged))
}

type Wanted = (TextSection, String, Option<TextState>);

/// What `--symbol` and `--max-length` ask for.
fn symbol_targets(
    current: &BTreeMap<TextSection, Vec<TextEntry>>,
    changes: &TextChanges,
) -> Result<Vec<Wanted>, TextElementsError> {
    let mut targets = Vec::new();
    let max_length_of = |key: &str| {
        changes
            .max_lengths
            .iter()
            .find(|(named, _)| symbol_key(named) == key)
            .map(|(_, length)| *length)
    };
    for (key, text) in &changes.symbols {
        let key = symbol_key(key);
        let before = state_of(current, TextSection::Symbols, &key);
        if before.is_none() && !(key.len() == 3 && key.chars().all(|c| c.is_ascii_alphanumeric())) {
            return Err(TextElementsError::SymbolKey { key });
        }
        let length = text.chars().count();
        let max_length = max_length_of(&key).unwrap_or_else(|| {
            before
                .as_ref()
                .and_then(|state| state.max_length)
                .map_or(length, |stored| stored.max(length))
        });
        check_length(TextSection::Symbols, &key, text, max_length)?;
        targets.push((
            TextSection::Symbols,
            key,
            Some(TextState {
                text: text.clone(),
                max_length: Some(max_length.max(1)),
                dictionary_reference: false,
            }),
        ));
    }
    for (key, length) in &changes.max_lengths {
        let key = symbol_key(key);
        if changes
            .symbols
            .iter()
            .any(|(named, _)| symbol_key(named) == key)
        {
            continue;
        }
        let before = state_of(current, TextSection::Symbols, &key)
            .ok_or_else(|| TextElementsError::MaxLengthWithoutSymbol { key: key.clone() })?;
        check_length(TextSection::Symbols, &key, &before.text, *length)?;
        targets.push((
            TextSection::Symbols,
            key,
            Some(TextState {
                max_length: Some(*length),
                ..before
            }),
        ));
    }
    Ok(targets)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SYMBOLS: &str =
        "@MaxLength:50\r\n001=Item Data\r\n\r\n@MaxLength:132\r\nA01=Display = all";
    const SELECTIONS: &str =
        "@DDICReference\r\nALV_DEF =Layout\r\n\r\nP_NAME  =?...\r\n\r\nP_TEST  =Test mode";
    const HEADINGS_RAW: &str = "listHeader=Report\r\n\r\ncolumnHeader_1=Key\r\ncolumnHeader_2=\r\ncolumnHeader_3=\r\ncolumnHeader_4=";

    #[test]
    fn a_pool_is_filed_under_its_program() {
        assert_eq!(TextOwner::Program.pool_program("ZSAMPLE"), "ZSAMPLE");
        assert_eq!(
            TextOwner::FunctionGroup.pool_program("ZSAMPLE"),
            "SAPLZSAMPLE"
        );
        assert_eq!(
            TextOwner::FunctionGroup.pool_program("/ACME/SAMPLE"),
            "/ACME/SAPLSAMPLE"
        );
        assert_eq!(
            TextOwner::Class.pool_program("ZCL_SAMPLE"),
            "ZCL_SAMPLE====================CP"
        );
    }

    #[test]
    fn sections_round_trip_in_sap_layout() {
        for (section, raw) in [
            (TextSection::Symbols, SYMBOLS),
            (TextSection::Headings, HEADINGS_RAW),
        ] {
            let entries = parse_section(section, raw).unwrap();
            assert_eq!(serialize_section(section, &entries), raw);
        }
        let symbols = parse_section(TextSection::Symbols, SYMBOLS).unwrap();
        assert_eq!(symbols[1].text, "Display = all");
        assert_eq!(symbols[0].max_length, Some(50));
    }

    #[test]
    fn an_unset_selection_is_never_written_back() {
        let entries = parse_section(TextSection::Selections, SELECTIONS).unwrap();
        assert_eq!(entries.len(), 3);
        assert!(entries[0].dictionary_reference);
        assert_eq!(entries[1].state(TextSection::Selections), None);
        assert_eq!(
            serialize_section(TextSection::Selections, &entries),
            "@DDICReference\r\nALV_DEF =Layout\r\n\r\nP_TEST  =Test mode"
        );
    }

    fn pool() -> BTreeMap<TextSection, Vec<TextEntry>> {
        BTreeMap::from([
            (
                TextSection::Symbols,
                parse_section(TextSection::Symbols, SYMBOLS).unwrap(),
            ),
            (
                TextSection::Selections,
                parse_section(TextSection::Selections, SELECTIONS).unwrap(),
            ),
            (
                TextSection::Headings,
                parse_section(TextSection::Headings, HEADINGS_RAW).unwrap(),
            ),
        ])
    }

    #[test]
    fn a_symbol_keeps_its_room_grows_to_fit_and_a_new_one_fits_its_text() {
        let changes = TextChanges {
            symbols: vec![
                ("001".to_owned(), "Item".to_owned()),
                (
                    "a01".to_owned(),
                    "x".repeat(140).chars().take(132).collect(),
                ),
                ("002".to_owned(), "New".to_owned()),
            ],
            ..TextChanges::default()
        };
        let (plan, _) = plan_changes("ZSAMPLE", &pool(), &changes).unwrap();
        let after = |key: &str| {
            plan.iter()
                .find(|c| c.key == key)
                .unwrap()
                .after
                .clone()
                .unwrap()
        };
        assert_eq!(after("001").max_length, Some(50));
        assert_eq!(after("A01").max_length, Some(132));
        assert_eq!(after("002").max_length, Some(3));
    }

    #[test]
    fn a_text_past_its_max_length_is_refused() {
        let changes = TextChanges {
            symbols: vec![("001".to_owned(), "Item".to_owned())],
            max_lengths: vec![("001".to_owned(), 3)],
            ..TextChanges::default()
        };
        assert!(matches!(
            plan_changes("ZSAMPLE", &pool(), &changes),
            Err(TextElementsError::TooLong { .. })
        ));
    }

    #[test]
    fn a_selection_must_belong_to_the_program_and_setting_one_drops_its_dictionary_reference() {
        let unknown = TextChanges {
            selections: vec![("P_OTHER".to_owned(), "x".to_owned())],
            ..TextChanges::default()
        };
        assert!(matches!(
            plan_changes("ZSAMPLE", &pool(), &unknown),
            Err(TextElementsError::UnknownSelection { .. })
        ));
        let set = TextChanges {
            selections: vec![
                ("alv_def".to_owned(), "Variant".to_owned()),
                ("p_name".to_owned(), "Name".to_owned()),
            ],
            ..TextChanges::default()
        };
        let (plan, _) = plan_changes("ZSAMPLE", &pool(), &set).unwrap();
        assert!(plan[0].before.as_ref().unwrap().dictionary_reference);
        assert!(!plan[0].after.as_ref().unwrap().dictionary_reference);
        assert_eq!(plan[1].before, None);
    }

    #[test]
    fn a_merge_keeps_what_it_was_not_asked_to_change() {
        let changes = TextChanges {
            symbols: vec![("002".to_owned(), "New".to_owned())],
            removals: vec![
                (TextSection::Symbols, "001".to_owned()),
                (TextSection::Headings, "columnheader_1".to_owned()),
            ],
            ..TextChanges::default()
        };
        let (plan, _) = plan_changes("ZSAMPLE", &pool(), &changes).unwrap();
        let current = pool();
        let symbols: Vec<&RecordedText> = plan
            .iter()
            .filter(|c| c.section == TextSection::Symbols)
            .collect();
        let merged_symbols = merged(
            TextSection::Symbols,
            &current[&TextSection::Symbols],
            &symbols,
        );
        assert_eq!(
            serialize_section(TextSection::Symbols, &merged_symbols),
            "@MaxLength:132\r\nA01=Display = all\r\n\r\n@MaxLength:3\r\n002=New"
        );
        let headings: Vec<&RecordedText> = plan
            .iter()
            .filter(|c| c.section == TextSection::Headings)
            .collect();
        let merged_headings = merged(
            TextSection::Headings,
            &current[&TextSection::Headings],
            &headings,
        );
        assert!(
            serialize_section(TextSection::Headings, &merged_headings)
                .contains("columnHeader_1=\r\n")
        );
    }

    #[test]
    fn a_class_takes_symbols_only_and_keys_are_checked_before_any_request() {
        let selection = TextChanges {
            selections: vec![("P_TEST".to_owned(), "x".to_owned())],
            ..TextChanges::default()
        };
        assert!(matches!(
            validate_request(TextOwner::Class, &selection),
            Err(TextElementsError::SectionNotTaken("selections"))
        ));
        let long = TextChanges {
            headings: vec![("listheader".to_owned(), "x".repeat(72))],
            ..TextChanges::default()
        };
        assert!(matches!(
            validate_request(TextOwner::Program, &long),
            Err(TextElementsError::TooLong { max: 71, .. })
        ));
        let heading = TextChanges {
            headings: vec![("title".to_owned(), "x".to_owned())],
            ..TextChanges::default()
        };
        assert!(matches!(
            validate_request(TextOwner::Program, &heading),
            Err(TextElementsError::HeadingKey { .. })
        ));
        let twice = TextChanges {
            symbols: vec![("001".to_owned(), "x".to_owned())],
            removals: vec![(TextSection::Symbols, "001".to_owned())],
            ..TextChanges::default()
        };
        assert!(matches!(
            validate_request(TextOwner::Program, &twice),
            Err(TextElementsError::Duplicate { .. })
        ));
    }

    #[test]
    fn an_undo_restores_what_the_write_left_and_flags_what_moved_since() {
        let written = RecordedText {
            section: TextSection::Symbols,
            key: "001".to_owned(),
            before: Some(TextState {
                text: "Old".to_owned(),
                max_length: Some(50),
                dictionary_reference: false,
            }),
            after: Some(TextState {
                text: "Item Data".to_owned(),
                max_length: Some(50),
                dictionary_reference: false,
            }),
        };
        let plan = plan_undo(std::slice::from_ref(&written), &pool());
        assert!(plan.moved.is_empty());
        assert_eq!(plan.restores[0].after, written.before);

        let moved = RecordedText {
            key: "A01".to_owned(),
            ..written
        };
        assert_eq!(plan_undo(&[moved], &pool()).moved, ["symbols A01"]);
    }
}
