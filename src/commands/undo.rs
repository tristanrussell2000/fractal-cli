//! `fractal undo`: reversing an operation the journal recorded.

use std::fmt::Write as _;

use serde::Serialize;

use super::{
    connect,
    dry_run::{ToWrite, announce},
    edit_lock_warning::still_locked_warning,
};
use crate::{
    cli::UndoArgs,
    output::{OutputFormat, print_json},
    reported::Reported,
};
use fractal::journal::blobs::BlobStore;
use fractal::journal::entry::{ActivationUndoStep, EntryRecord, JournalEntry, RecordedText};
use fractal::journal::paths;
use fractal::journal::recorder::Journal;
use fractal::journal::store::EntryStore;
use fractal::reportable_error::{Report, ReportableError};
use fractal::sap::client::SapClient;
use fractal::sap::message_class::{Message, MessageUndoRequest, undo_messages};
use fractal::sap::object_family::AdtObjectFamily;
use fractal::sap::repository_kind::RepositoryKind;
use fractal::sap::table_undo::{plan_table_undo, undo_table_write};
use fractal::sap::text_elements::{TextUndoRequest, describe_state, undo_texts};
use fractal::sap::undo::{
    StreamUndo, UndoOutcome, UndoPlan, plan_activation_undo, undo_activation,
};
use fractal::suggested_command;

/// What one `fractal undo` produced.
///
/// Two shapes, because the two operations have nothing in common to report: an
/// activation undo is three steps over content blobs, a table undo is one
/// guarded statement over fields.
#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum UndoOutput {
    Activation(Box<ActivationUndoOutput>),
    TableRow(Box<TableRowUndoOutput>),
    Messages(Box<MessageUndoOutput>),
    Texts(Box<TextUndoOutput>),
}

/// A reversed `text set`.
#[derive(Debug, Serialize)]
pub struct TextUndoOutput {
    ok: bool,
    profile: String,
    dry_run: bool,
    entry_id: String,
    operation: &'static str,
    object_type: &'static str,
    name: String,
    transport: Option<String>,
    status: &'static str,
    /// Each text put back: `before` is what it held, `after` what it holds now.
    restored: Vec<RecordedText>,
    /// Already as they were before the write, so left alone.
    already_reverted: Vec<String>,
    /// Changed since the write and reversed anyway, because of --force.
    overridden: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    warning: Option<String>,
}

/// A reversed `message set`.
#[derive(Debug, Serialize)]
pub struct MessageUndoOutput {
    ok: bool,
    profile: String,
    dry_run: bool,
    entry_id: String,
    operation: &'static str,
    name: String,
    transport: Option<String>,
    status: &'static str,
    /// Changed messages, with the text and flag put back.
    restored: Vec<Message>,
    /// Added messages, deleted.
    deleted: Vec<String>,
    /// Already as they were before the write, so left alone.
    already_reverted: Vec<String>,
    /// Changed since the write and reversed anyway, because of --force.
    overridden: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    warning: Option<String>,
}

/// A reversed table write.
#[derive(Debug, Serialize)]
pub struct TableRowUndoOutput {
    ok: bool,
    profile: String,
    dry_run: bool,
    entry_id: String,
    operation: &'static str,
    table: String,
    status: String,
    rows_affected: i64,
    keys: std::collections::BTreeMap<String, String>,
    /// Each field, the value the write left, and the value put back.
    restores: Vec<FieldRestoreOutput>,
}

#[derive(Debug, Serialize)]
pub struct FieldRestoreOutput {
    field: String,
    /// What the original write left in place.
    wrote: String,
    /// What the undo puts back.
    restores: String,
}

// The flags are the JSON contract, as with the other edit outputs: each answers
// a question a caller must be able to ask without parsing prose.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Serialize)]
pub struct ActivationUndoOutput {
    ok: bool,
    profile: String,
    dry_run: bool,
    entry_id: String,
    object_type: String,
    name: String,
    object_uri: String,
    /// One per stream: the object's only one, or each of a class's includes.
    streams: Vec<StreamUndoOutput>,
    matches_recorded_state: bool,
    forced: bool,
    /// Which refusals `--force` proceeded past, so an override is never silent.
    overridden: Vec<&'static str>,
    /// Pending work that undoing would replace with something else. Not merely
    /// "there is pending work": a redo's pending work is what it would restore.
    pending_work_at_risk: bool,
    /// Which of the three steps this run performed. Fewer than three when an
    /// earlier run got part way, or when there was no pending work to restore.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    steps_run: Vec<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    resumed_from: Option<&'static str>,
    /// A write landed and its lock could not be released. Somebody has to clear
    /// it: it blocks the next edit of this object.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    still_locked: bool,
    /// Every step landed and the entry could not be marked as undone. Running
    /// the undo again is safe.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    journal_entry_incomplete: bool,
    /// What a real run would do, in order.
    steps: Vec<String>,
    /// Where the content lives, for `diff` and an editor.
    content: Vec<UndoContentPath>,
}

/// What the undo does to one stream.
#[derive(Debug, Serialize)]
struct StreamUndoOutput {
    /// The class include. Absent for an object with one stream.
    #[serde(skip_serializing_if = "Option::is_none")]
    include: Option<&'static str>,
    /// What step 1 writes back as the inactive version. Absent when the stream
    /// had no active version, which step 1 writes back empty.
    #[serde(skip_serializing_if = "Option::is_none")]
    restore_sha256: Option<String>,
    restore_bytes: usize,
    /// What step 3 puts back afterwards, without activating it. Absent when
    /// there was no pending work in this stream.
    #[serde(skip_serializing_if = "Option::is_none")]
    restore_inactive_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    expected_active_sha256: Option<String>,
    /// What the stream holds now. Absent when it has no active version.
    #[serde(skip_serializing_if = "Option::is_none")]
    current_active_sha256: Option<String>,
    matches_recorded_state: bool,
    /// Whether step 1 writes it.
    written: bool,
}

#[derive(Debug, Serialize)]
struct UndoContentPath {
    #[serde(skip_serializing_if = "Option::is_none")]
    include: Option<&'static str>,
    field: &'static str,
    sha256: String,
    path: String,
}

/// Undoes one activation, or reports what undoing it would do.
///
/// # Errors
///
/// Returns [`Reported`] when no entry matches, when the entry cannot be undone,
/// when the object has moved since it was recorded, or when a step fails.
pub async fn object_undo(
    explicit_profile: Option<&str>,
    args: &UndoArgs,
) -> Result<UndoOutput, Reported> {
    let (profile_name, profile, mut client) = connect(explicit_profile).await?;
    let journal = Journal::open(&profile_name, &profile)?;
    let blobs = BlobStore::new(paths::blob_root()?);
    let entry = select_entry(journal.entries(), args)?;
    let policy = profile.edit_policy();

    if matches!(entry.record, EntryRecord::Run { .. }) {
        return Err(RunNotReversible(entry.id).into());
    }

    if matches!(entry.record, EntryRecord::MessageWrite { .. }) {
        let result = undo_messages(
            &mut client,
            &policy,
            &journal,
            MessageUndoRequest {
                entry: &entry,
                transport: args.transport.as_deref(),
                force: args.force,
                dry_run: args.dry_run,
            },
        )
        .await?;
        let written = !(result.restored.is_empty() && result.deleted.is_empty());
        return Ok(UndoOutput::Messages(Box::new(MessageUndoOutput {
            ok: true,
            profile: profile_name,
            dry_run: args.dry_run,
            entry_id: result.entry_id,
            operation: "message_write",
            name: result.name,
            transport: result.transport,
            status: match (args.dry_run, written) {
                (true, _) => "would_restore",
                (false, true) => "restored",
                (false, false) => "already_reverted",
            },
            restored: result.restored,
            deleted: result.deleted,
            already_reverted: result.already_reverted,
            overridden: result.overridden,
            warning: still_locked_warning(result.still_locked),
        })));
    }

    if matches!(entry.record, EntryRecord::TextWrite { .. }) {
        return undo_text_write(&mut client, &policy, &journal, &entry, profile_name, args).await;
    }

    // A table write is reversed by its own path: one guarded statement, not
    // three steps over content blobs.
    if matches!(entry.record, EntryRecord::TableWrite { .. }) {
        return undo_table_row(
            &mut client,
            RowUndo {
                policy: &policy,
                username: &profile.username,
                entry: &entry,
                journal: &journal,
                blobs: &blobs,
                profile_name,
                args,
            },
        )
        .await;
    }

    let plan = plan_activation_undo(&mut client, &policy, entry, &blobs, args.force).await?;
    if args.dry_run {
        return Ok(UndoOutput::Activation(Box::new(report(
            profile_name,
            args,
            &plan,
            None,
            &blobs,
        ))));
    }

    let outcome = undo_activation(
        &mut client,
        &policy,
        &plan,
        args.transport.as_deref(),
        &journal,
    )
    .await?;
    Ok(UndoOutput::Activation(Box::new(report(
        profile_name,
        args,
        &plan,
        Some(&outcome),
        &blobs,
    ))))
}

/// Reverses a recorded table write.
///
/// A dry run reports the plan without running anything; there is no statement
/// to rehearse, because the reversal is gated on the row still holding what the
/// write left and that gate is checked by the statement itself.
struct RowUndo<'a> {
    policy: &'a fractal::config::EditPolicy,
    username: &'a str,
    entry: &'a JournalEntry,
    journal: &'a Journal,
    blobs: &'a BlobStore,
    profile_name: String,
    args: &'a UndoArgs,
}

async fn undo_table_row(sap: &mut SapClient, context: RowUndo<'_>) -> Result<UndoOutput, Reported> {
    let RowUndo {
        policy,
        username,
        entry,
        journal,
        blobs,
        profile_name,
        args,
    } = context;
    let plan = plan_table_undo(entry)?;
    let row = &plan.row;
    let keys = row
        .key
        .iter()
        .map(|key| (key.field.clone(), key.value.clone()))
        .collect();
    let restores = row
        .restore
        .iter()
        .map(|(field, wrote, restores)| FieldRestoreOutput {
            field: field.clone(),
            wrote: wrote.clone(),
            restores: restores.clone(),
        })
        .collect();

    if args.dry_run {
        return Ok(UndoOutput::TableRow(Box::new(TableRowUndoOutput {
            ok: true,
            profile: profile_name,
            dry_run: true,
            entry_id: plan.entry_id,
            operation: "table_write",
            table: plan.table,
            status: "would_restore".to_owned(),
            rows_affected: 0,
            keys,
            restores,
        })));
    }

    let outcome = undo_table_write(sap, policy, username, entry, journal, blobs).await?;
    Ok(UndoOutput::TableRow(Box::new(TableRowUndoOutput {
        ok: true,
        profile: profile_name,
        dry_run: false,
        entry_id: outcome.plan.entry_id,
        operation: "table_write",
        table: outcome.plan.table,
        status: outcome.status,
        rows_affected: outcome.rows_affected,
        keys,
        restores,
    })))
}

/// The entry to act on: the one named, or the object's most recent.
fn select_entry(entries: &EntryStore, args: &UndoArgs) -> Result<JournalEntry, Reported> {
    if let Some(id) = &args.entry {
        return Ok(entries.find(id)?);
    }
    let (Some(object_type), Some(name)) = (&args.object_type, &args.name) else {
        return Err(NothingSelected.into());
    };

    let kind = RepositoryKind::parse(object_type)?;
    let mut matching = entries
        .list()?
        .into_iter()
        .filter(|entry| entry.record.is_for(Some(kind), Some(name)));
    // The list is oldest first, so the last match is the most recent.
    matching.next_back().ok_or_else(|| {
        NoEntryForObject {
            object_type: kind.as_str(),
            name: name.clone(),
        }
        .into()
    })
}

/// A `fractal run` entry: a record of code, with nothing to put back.
#[derive(Debug, thiserror::Error)]
#[error("entry {0} records a `fractal run`, which cannot be undone")]
struct RunNotReversible(String);

impl ReportableError for RunNotReversible {
    fn report(&self) -> Report {
        Report::new("undo_run_not_reversible").with_hint(format!(
            "Fractal does not know what the code changed. `fractal journal show {}` prints where its code and output are; reverse its effect with another run.",
            self.0
        ))
    }
}

#[derive(Debug)]
struct NothingSelected;

impl std::fmt::Display for NothingSelected {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "no entry or object was named")
    }
}

impl std::error::Error for NothingSelected {}

impl ReportableError for NothingSelected {
    fn report(&self) -> Report {
        Report::new("undo_no_target")
            .with_hint("Name what to undo: --entry <id>, or --type and --name for that object's most recent recorded activation.")
            .with_command(suggested_command::journal_list(None))
    }
}

#[derive(Debug)]
struct NoEntryForObject {
    object_type: &'static str,
    name: String,
}

impl std::fmt::Display for NoEntryForObject {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "nothing recorded for {} {}",
            self.object_type, self.name
        )
    }
}

impl std::error::Error for NoEntryForObject {}

impl ReportableError for NoEntryForObject {
    fn report(&self) -> Report {
        Report::new("undo_no_entry_for_object")
            .with_hint("The journal holds nothing for this object on the selected profile's system. Only operations Fractal performed are recorded.")
            .with_command(suggested_command::journal_list(Some((self.object_type, &self.name))))
    }
}

fn report(
    profile: String,
    args: &UndoArgs,
    plan: &UndoPlan,
    outcome: Option<&UndoOutcome>,
    blobs: &BlobStore,
) -> ActivationUndoOutput {
    ActivationUndoOutput {
        ok: true,
        profile,
        dry_run: args.dry_run,
        entry_id: plan.entry.id.clone(),
        object_type: plan.entry.record.object_type().to_owned(),
        name: plan.entry.record.object_name().to_owned(),
        object_uri: plan.object_uri.clone(),
        streams: plan.streams.iter().map(stream_output).collect(),
        matches_recorded_state: plan.matches_recorded_state(),
        forced: args.force,
        overridden: plan
            .overridden
            .iter()
            .map(|override_| override_.as_str())
            .collect(),
        pending_work_at_risk: plan.pending_work_at_risk,
        steps_run: outcome
            .map(|outcome| outcome.steps_run.iter().copied().map(step_name).collect())
            .unwrap_or_default(),
        resumed_from: outcome.and_then(|outcome| outcome.resumed_from.map(step_name)),
        still_locked: outcome.is_some_and(|outcome| outcome.still_locked),
        journal_entry_incomplete: outcome.is_some_and(|outcome| outcome.journal_entry_incomplete),
        steps: steps(plan),
        content: content_paths(plan, blobs),
    }
}

fn stream_output(stream: &StreamUndo) -> StreamUndoOutput {
    StreamUndoOutput {
        include: stream
            .stream
            .include()
            .map(fractal::sap::class_include::ClassInclude::as_str),
        restore_sha256: stream.restore_sha256.clone(),
        restore_bytes: stream.restore.as_ref().map_or(0, String::len),
        restore_inactive_sha256: stream.restore_inactive_sha256.clone(),
        expected_active_sha256: stream
            .expected_active
            .as_ref()
            .and_then(|expected| expected.sha256())
            .map(str::to_owned),
        current_active_sha256: stream.current_active_sha256.clone(),
        matches_recorded_state: stream.matches_recorded_state(),
        written: stream.written(),
    }
}

/// Reverses a recorded `text set`.
async fn undo_text_write(
    sap: &mut SapClient,
    policy: &fractal::config::EditPolicy,
    journal: &Journal,
    entry: &JournalEntry,
    profile_name: String,
    args: &UndoArgs,
) -> Result<UndoOutput, Reported> {
    let result = undo_texts(
        sap,
        policy,
        journal,
        TextUndoRequest {
            entry,
            transport: args.transport.as_deref(),
            force: args.force,
            dry_run: args.dry_run,
        },
    )
    .await?;
    Ok(UndoOutput::Texts(Box::new(TextUndoOutput {
        ok: true,
        profile: profile_name,
        dry_run: args.dry_run,
        entry_id: result.entry_id,
        operation: "text_write",
        object_type: result.owner.as_str(),
        name: result.name,
        transport: result.transport,
        status: match (args.dry_run, result.restored.is_empty()) {
            (true, _) => "would_restore",
            (false, false) => "restored",
            (false, true) => "already_reverted",
        },
        restored: result.restored,
        already_reverted: result.already_reverted,
        overridden: result.overridden,
        warning: still_locked_warning(result.still_locked),
    })))
}

/// The three steps, spelled out. Step 3 is the one worth naming explicitly:
/// without it an undo silently discards whatever pending work the activation
/// consumed.
fn steps(plan: &UndoPlan) -> Vec<String> {
    let write = match plan.entry.record {
        EntryRecord::Activate { ref object, .. } => match object.family() {
            AdtObjectFamily::Source(_) => "source",
            AdtObjectFamily::Metadata(_) => "document",
        },
        // Unreachable: only an activation gets this far.
        EntryRecord::Delete { .. }
        | EntryRecord::TableWrite { .. }
        | EntryRecord::MessageWrite { .. }
        | EntryRecord::TextWrite { .. }
        | EntryRecord::Run { .. } => "content",
    };
    let short = |sha256: Option<&String>| {
        sha256.map_or_else(|| "empty".to_owned(), |sha256| sha256[..12].to_owned())
    };
    let named = |stream: &StreamUndo| {
        stream
            .stream
            .include()
            .map_or_else(String::new, |include| format!("{} ", include.as_str()))
    };

    // Only the streams whose content changes. The others are written too,
    // but what they get back is what they already hold.
    let mut steps = Vec::new();
    for stream in plan
        .streams
        .iter()
        .filter(|stream| stream.written() && stream.restore_sha256 != stream.current_active_sha256)
    {
        steps.push(format!(
            "write the previous active {}{write} ({}) as the inactive version",
            named(stream),
            short(stream.restore_sha256.as_ref())
        ));
    }
    steps.push("activate it".to_owned());
    let pending: Vec<&StreamUndo> = plan
        .streams
        .iter()
        .filter(|stream| stream.restore_inactive_sha256.is_some())
        .collect();
    if pending.is_empty() {
        steps.push("leave the inactive layer empty, as it was before the activation".to_owned());
    }
    for stream in pending {
        steps.push(format!(
            "restore the pending {}{write} ({}) without activating it",
            named(stream),
            short(stream.restore_inactive_sha256.as_ref())
        ));
    }
    steps
}

/// The JSON spelling of a step, which is what a caller reading the output sees.
const fn step_name(step: ActivationUndoStep) -> &'static str {
    match step {
        ActivationUndoStep::WroteInactive => "wrote_inactive",
        ActivationUndoStep::Activated => "activated",
        ActivationUndoStep::RestoredInactive => "restored_inactive",
    }
}

fn content_paths(plan: &UndoPlan, blobs: &BlobStore) -> Vec<UndoContentPath> {
    plan.streams
        .iter()
        .flat_map(|stream| {
            let include = stream
                .stream
                .include()
                .map(fractal::sap::class_include::ClassInclude::as_str);
            [
                ("restore", stream.restore_sha256.as_ref()),
                ("restore_inactive", stream.restore_inactive_sha256.as_ref()),
            ]
            .into_iter()
            .filter_map(move |(field, sha256)| {
                let sha256 = sha256?;
                Some(UndoContentPath {
                    include,
                    field,
                    sha256: sha256.clone(),
                    path: blobs.path_of(sha256).display().to_string(),
                })
            })
        })
        .collect()
}

pub fn print_object_undo(result: &UndoOutput, output: OutputFormat) {
    let dry_run = match result {
        UndoOutput::Activation(activation) => activation.dry_run,
        UndoOutput::TableRow(row) => row.dry_run,
        UndoOutput::Messages(messages) => messages.dry_run,
        UndoOutput::Texts(texts) => texts.dry_run,
    };
    announce(dry_run, ToWrite::DropDryRun);
    if matches!(output, OutputFormat::Json) {
        print_json(result);
        return;
    }
    match result {
        UndoOutput::Activation(activation) => print_activation_undo(activation),
        UndoOutput::TableRow(row) => print_table_row_undo(row),
        UndoOutput::Messages(messages) => print_message_undo(messages),
        UndoOutput::Texts(texts) => print_text_undo(texts),
    }
}

fn print_text_undo(result: &TextUndoOutput) {
    outln!(
        "{} entry {} on the text elements of {} {}",
        if result.dry_run {
            "would undo"
        } else {
            "undid"
        },
        result.entry_id,
        result.object_type,
        result.name
    );
    outln!("status: {}", result.status);
    for text in &result.restored {
        outln!(
            "  {} {} back to: {}",
            text.section.as_str(),
            text.key,
            describe_state(text.after.as_ref())
        );
    }
    if !result.already_reverted.is_empty() {
        outln!("already as before: {}", result.already_reverted.join(", "));
    }
    if !result.overridden.is_empty() {
        outln!(
            "forced past later changes to: {}",
            result.overridden.join(", ")
        );
    }
    if let Some(warning) = &result.warning {
        outln!("warning: {warning}");
    }
}

fn print_message_undo(result: &MessageUndoOutput) {
    outln!(
        "{} entry {} on message class {}",
        if result.dry_run {
            "would undo"
        } else {
            "undid"
        },
        result.entry_id,
        result.name
    );
    outln!("status: {}", result.status);
    for message in &result.restored {
        outln!(
            "  {} back to: {}{}",
            message.number,
            message.text,
            if message.self_explanatory {
                ""
            } else {
                "  (not self-explanatory)"
            }
        );
    }
    for number in &result.deleted {
        outln!("  {number} deleted: the write added it");
    }
    if !result.already_reverted.is_empty() {
        outln!("already as before: {}", result.already_reverted.join(", "));
    }
    if !result.overridden.is_empty() {
        outln!(
            "forced past later changes to: {}",
            result.overridden.join(", ")
        );
    }
    if let Some(warning) = &result.warning {
        outln!("warning: {warning}");
    }
}

fn print_table_row_undo(result: &TableRowUndoOutput) {
    let keys = result
        .keys
        .iter()
        .map(|(field, value)| format!("{field}={value}"))
        .collect::<Vec<_>>()
        .join(" ");
    outln!(
        "{} entry {} on {} {keys}",
        if result.dry_run {
            "would undo"
        } else {
            "undid"
        },
        result.entry_id,
        result.table
    );
    outln!("status: {}  rows: {}", result.status, result.rows_affected);
    for restore in &result.restores {
        outln!(
            "  {}: {} -> {}",
            restore.field,
            restore.wrote,
            restore.restores
        );
    }
}

fn print_activation_undo(result: &ActivationUndoOutput) {
    let mut rendered = String::new();
    let _ = writeln!(
        rendered,
        "{} {} on {} {}",
        if result.dry_run {
            "would undo"
        } else {
            "undid"
        },
        result.entry_id,
        result.object_type,
        result.name
    );
    if !result.overridden.is_empty() {
        let _ = writeln!(rendered, "forced past: {}", result.overridden.join(", "));
    }
    if let Some(resumed) = result.resumed_from {
        let _ = writeln!(rendered, "resumed after: {resumed}");
    }
    for (index, step) in result.steps.iter().enumerate() {
        let _ = writeln!(rendered, "  {}. {step}", index + 1);
    }
    if result.journal_entry_incomplete {
        let _ = writeln!(
            rendered,
            "warning: the undo is done, but the entry could not be marked as undone"
        );
    }
    if result.still_locked {
        let _ = writeln!(
            rendered,
            "the object is still locked: clear it before the next edit"
        );
    }
    for content in &result.content {
        let include = content
            .include
            .map_or_else(String::new, |include| format!("{include} "));
        let _ = writeln!(rendered, "{include}{}: {}", content.field, content.path);
    }
    out!("{rendered}");
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use crate::cli::{Cli, Command};

    fn parse(args: &[&str]) -> Result<Command, clap::Error> {
        Cli::try_parse_from(args).map(|cli| cli.command)
    }

    #[test]
    fn an_entry_id_and_an_object_are_two_ways_to_say_the_same_thing() {
        // Naming both would leave which one wins up to argument order.
        assert!(
            parse(&[
                "fractal",
                "undo",
                "--entry",
                "20260909T201150.262Z",
                "--type",
                "CLAS",
                "--name",
                "ZCL_SAMPLE",
            ])
            .is_err()
        );
    }

    #[test]
    fn naming_an_object_takes_both_halves() {
        assert!(parse(&["fractal", "undo", "--type", "CLAS"]).is_err());
        assert!(parse(&["fractal", "undo", "--name", "ZCL_SAMPLE"]).is_err());
        assert!(parse(&["fractal", "undo", "--type", "CLAS", "--name", "ZCL_SAMPLE"]).is_ok());
    }

    #[test]
    fn nothing_is_forced_or_dry_by_default() {
        let Ok(Command::Undo(args)) =
            parse(&["fractal", "undo", "--entry", "20260909T201150.262Z"])
        else {
            panic!("expected undo");
        };
        assert!(!args.force);
        assert!(!args.dry_run);
    }
}
