use std::fmt::Write as _;

use serde::Serialize;
use thiserror::Error;

use super::{connect, edit_lock_warning::still_locked_warning};
use crate::{
    cli::{TextListArgs, TextSetArgs},
    output::{OutputFormat, print_json},
    reported::Reported,
};
use fractal::journal::entry::RecordedText;
use fractal::journal::recorder::Journal;
use fractal::reportable_error::{Report, ReportableError};
use fractal::sap::{
    adt_version::AdtVersion,
    repository_kind::RepositoryKind,
    text_elements::{TextChanges, TextOwner, TextSection, describe_state, read_texts, set_texts},
};

#[derive(Debug, Serialize)]
pub struct TextListOutput {
    ok: bool,
    profile: String,
    object_type: &'static str,
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    package: Option<String>,
    version: &'static str,
    sections: Vec<ListedSection>,
}

#[derive(Debug, Serialize)]
struct ListedSection {
    section: TextSection,
    texts: Vec<ListedText>,
}

#[derive(Debug, Serialize)]
struct ListedText {
    key: String,
    text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_length: Option<usize>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    dictionary_reference: bool,
    /// A parameter with no selection text: SAP shows `?...` for it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    unset: bool,
}

#[derive(Debug, Serialize)]
pub struct TextSetOutput {
    ok: bool,
    profile: String,
    status: &'static str,
    object_type: &'static str,
    name: String,
    package: String,
    transport: Option<String>,
    activated: bool,
    /// Each text written: `before` is what it held, `after` what it holds now.
    changed: Vec<RecordedText>,
    unchanged: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    warning: Option<String>,
}

#[derive(Debug, Error)]
pub enum TextArgumentError {
    #[error("'{0}' is not PROG:NAME, FUGR:NAME or CLAS:NAME")]
    Object(String),
    #[error("'{text}' is not {expected}")]
    Malformed {
        text: String,
        expected: &'static str,
    },
}

impl ReportableError for TextArgumentError {
    fn report(&self) -> Report {
        match self {
            Self::Object(_) => Report::new("text_owner_invalid").with_hint(
                "Name the owner with its type, such as PROG:ZSAMPLE; only programs, function groups and classes have text elements.",
            ),
            Self::Malformed { .. } => Report::new("text_argument_malformed").with_hint(
                "Write --symbol 001='Open items', --max-length 001=40 and --remove symbol:001; quote the text for the shell.",
            ),
        }
    }
}

fn owner(object: &str) -> Result<(TextOwner, &str), TextArgumentError> {
    let invalid = || TextArgumentError::Object(object.to_owned());
    let (kind, name) = object.split_once(':').ok_or_else(invalid)?;
    let owner = RepositoryKind::parse(kind)
        .ok()
        .and_then(TextOwner::from_kind)
        .ok_or_else(invalid)?;
    if name.trim().is_empty() {
        return Err(invalid());
    }
    Ok((owner, name))
}

pub async fn text_list(
    explicit_profile: Option<&str>,
    args: &TextListArgs,
) -> Result<TextListOutput, Reported> {
    let (owner, name) = owner(&args.object)?;
    let version = args.version.map(AdtVersion::from);
    let (profile_name, _, client) = connect(explicit_profile).await?;
    let pool = read_texts(&client, owner, name, version).await?;
    let sections = pool
        .sections
        .into_iter()
        .map(|(section, entries)| ListedSection {
            section,
            texts: entries
                .into_iter()
                .map(|entry| ListedText {
                    unset: section == TextSection::Selections
                        && entry.text == "?..."
                        && !entry.dictionary_reference,
                    key: entry.key,
                    text: entry.text,
                    max_length: entry.max_length,
                    dictionary_reference: entry.dictionary_reference,
                })
                .collect(),
        })
        .collect();
    Ok(TextListOutput {
        ok: true,
        profile: profile_name,
        object_type: owner.as_str(),
        name: pool.name,
        package: pool.package,
        version: version.map_or("newest", AdtVersion::as_str),
        sections,
    })
}

pub async fn text_set(
    explicit_profile: Option<&str>,
    args: &TextSetArgs,
) -> Result<TextSetOutput, Reported> {
    let (owner, name) = owner(&args.object)?;
    let changes = parse_changes(args)?;
    let (profile_name, profile, mut client) = connect(explicit_profile).await?;
    let journal = if args.no_journal {
        None
    } else {
        Some(Journal::open(&profile_name, &profile)?)
    };
    let result = set_texts(
        &mut client,
        &profile.edit_policy(),
        owner,
        name,
        &changes,
        args.transport.as_deref(),
        journal.as_ref(),
    )
    .await?;
    let written = !result.changed.is_empty();
    Ok(TextSetOutput {
        ok: true,
        profile: profile_name,
        status: if written { "activated" } else { "unchanged" },
        object_type: result.owner.as_str(),
        name: result.name,
        package: result.package,
        transport: result.transport,
        activated: written,
        changed: result.changed,
        unchanged: result.unchanged,
        warning: still_locked_warning(result.still_locked),
    })
}

fn parse_changes(args: &TextSetArgs) -> Result<TextChanges, TextArgumentError> {
    let pairs = |values: &[String]| -> Result<Vec<(String, String)>, TextArgumentError> {
        values
            .iter()
            .map(|value| {
                value
                    .split_once('=')
                    .map(|(key, text)| (key.trim().to_owned(), text.to_owned()))
                    .filter(|(key, _)| !key.is_empty())
                    .ok_or_else(|| TextArgumentError::Malformed {
                        text: value.clone(),
                        expected: "KEY=TEXT",
                    })
            })
            .collect()
    };
    let max_lengths = args
        .max_lengths
        .iter()
        .map(|value| {
            value
                .split_once('=')
                .and_then(|(key, length)| {
                    Some((key.trim().to_owned(), length.trim().parse().ok()?))
                })
                .ok_or_else(|| TextArgumentError::Malformed {
                    text: value.clone(),
                    expected: "KEY=N",
                })
        })
        .collect::<Result<_, _>>()?;
    let removals = args
        .removals
        .iter()
        .map(|value| {
            value
                .split_once(':')
                .and_then(|(section, key)| {
                    Some((TextSection::parse(section)?, key.trim().to_owned()))
                })
                .filter(|(_, key)| !key.is_empty())
                .ok_or_else(|| TextArgumentError::Malformed {
                    text: value.clone(),
                    expected: "symbol:KEY, selection:NAME or heading:KEY",
                })
        })
        .collect::<Result<_, _>>()?;
    Ok(TextChanges {
        symbols: pairs(&args.symbols)?,
        selections: pairs(&args.selections)?,
        headings: pairs(&args.headings)?,
        max_lengths,
        removals,
    })
}

pub fn print_text_list(result: &TextListOutput, output: OutputFormat) {
    if matches!(output, OutputFormat::Json) {
        print_json(result);
        return;
    }
    let mut rendered = String::new();
    let _ = writeln!(
        rendered,
        "{} {} ({} texts)",
        result.object_type, result.name, result.version
    );
    for section in &result.sections {
        let _ = writeln!(rendered, "\n{}:", section.section.as_str());
        if section.texts.is_empty() {
            let _ = writeln!(rendered, "  (none)");
        }
        for text in &section.texts {
            let mut notes = Vec::new();
            if let Some(length) = text.max_length {
                notes.push(format!("room {length}"));
            }
            if text.dictionary_reference {
                notes.push("from the Dictionary".to_owned());
            }
            let notes = if notes.is_empty() {
                String::new()
            } else {
                format!("  ({})", notes.join(", "))
            };
            let shown = if text.unset {
                "(no text)"
            } else {
                text.text.as_str()
            };
            let _ = writeln!(rendered, "  {:<14} {shown}{notes}", text.key);
        }
    }
    out!("{rendered}");
}

pub fn print_text_set(result: &TextSetOutput, output: OutputFormat) {
    if matches!(output, OutputFormat::Json) {
        print_json(result);
        return;
    }
    let mut rendered = String::new();
    let _ = writeln!(rendered, "profile: {}", result.profile);
    let _ = writeln!(rendered, "object: {} {}", result.object_type, result.name);
    if let Some(transport) = &result.transport {
        let _ = writeln!(rendered, "transport: {transport}");
    }
    let _ = writeln!(
        rendered,
        "status: {}",
        if result.activated {
            "written and activated"
        } else {
            "nothing to change"
        }
    );
    for text in &result.changed {
        let _ = writeln!(
            rendered,
            "  {} {}: {} -> {}",
            text.section.as_str(),
            text.key,
            describe_state(text.before.as_ref()),
            describe_state(text.after.as_ref())
        );
    }
    if !result.unchanged.is_empty() {
        let _ = writeln!(
            rendered,
            "already as asked: {}",
            result.unchanged.join(", ")
        );
    }
    if let Some(warning) = &result.warning {
        let _ = writeln!(rendered, "warning: {warning}");
    }
    out!("{rendered}");
}
