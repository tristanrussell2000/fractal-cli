use std::fmt::Write as _;

use serde::Serialize;
use thiserror::Error;

use super::{connect, edit_lock_warning::still_locked_warning};
use crate::{
    cli::{MessageListArgs, MessageSetArgs},
    output::{OutputFormat, print_json},
    reported::Reported,
};
use fractal::journal::recorder::Journal;
use fractal::reportable_error::ReportableError;
use fractal::sap::message_class::{
    ListedMessage, MessageChange, MessageClassListing, MessageSetResult, list_messages,
    set_messages,
};

#[derive(Debug, Serialize)]
pub struct MessageListOutput {
    ok: bool,
    profile: String,
    #[serde(flatten)]
    listing: MessageClassListing,
}

#[derive(Debug, Serialize)]
pub struct MessageSetOutput {
    ok: bool,
    profile: String,
    status: &'static str,
    #[serde(flatten)]
    result: MessageSetResult,
    /// Present when the messages were written but the class lock stuck.
    #[serde(skip_serializing_if = "Option::is_none")]
    warning: Option<String>,
}

#[derive(Debug, Error)]
#[error("'{text}' is not {expected}")]
pub struct MalformedMessageArgument {
    text: String,
    expected: &'static str,
}

impl ReportableError for MalformedMessageArgument {
    fn code(&self) -> &'static str {
        "message_argument_malformed"
    }

    fn hint(&self) -> Option<String> {
        Some(
            "Write --message 012='Text with &1' and --self-explanatory 012=false; quote the text for the shell."
                .to_owned(),
        )
    }
}

pub async fn message_list(
    explicit_profile: Option<&str>,
    args: &MessageListArgs,
) -> Result<MessageListOutput, Reported> {
    let (profile_name, profile, mut client) = connect(explicit_profile).await?;
    let listing = list_messages(&mut client, &profile.edit_policy(), &args.name).await?;
    Ok(MessageListOutput {
        ok: true,
        profile: profile_name,
        listing,
    })
}

pub async fn message_set(
    explicit_profile: Option<&str>,
    args: &MessageSetArgs,
) -> Result<MessageSetOutput, Reported> {
    let changes = parse_changes(&args.messages, &args.self_explanatory)?;
    let (profile_name, profile, mut client) = connect(explicit_profile).await?;
    let journal = if args.no_journal {
        None
    } else {
        Some(Journal::open(&profile_name, &profile)?)
    };
    let result = set_messages(
        &mut client,
        &profile.edit_policy(),
        &args.name,
        &changes,
        args.transport.as_deref(),
        journal.as_ref(),
    )
    .await?;
    Ok(MessageSetOutput {
        ok: true,
        profile: profile_name,
        status: if result.messages.is_empty() {
            "unchanged"
        } else {
            "written"
        },
        warning: still_locked_warning(result.still_locked),
        result,
    })
}

/// Merges `--message` and `--self-explanatory` by number, in the order given.
///
/// A number named twice by the same flag becomes two changes, which the
/// request validation then refuses as a duplicate.
fn parse_changes(
    messages: &[String],
    flags: &[String],
) -> Result<Vec<MessageChange>, MalformedMessageArgument> {
    let mut changes: Vec<MessageChange> = Vec::new();
    for text in messages {
        let (number, message) = split(text, "NNN=TEXT")?;
        changes.push(MessageChange {
            number,
            text: Some(message.to_owned()),
            self_explanatory: None,
        });
    }
    for text in flags {
        let (number, value) = split(text, "NNN=true or NNN=false")?;
        let flag = match value.trim().to_ascii_lowercase().as_str() {
            "true" => true,
            "false" => false,
            _ => {
                return Err(MalformedMessageArgument {
                    text: text.clone(),
                    expected: "NNN=true or NNN=false",
                });
            }
        };
        match changes
            .iter_mut()
            .find(|change| change.number == number && change.self_explanatory.is_none())
        {
            Some(change) => change.self_explanatory = Some(flag),
            None => changes.push(MessageChange {
                number,
                text: None,
                self_explanatory: Some(flag),
            }),
        }
    }
    Ok(changes)
}

fn split<'a>(
    text: &'a str,
    expected: &'static str,
) -> Result<(String, &'a str), MalformedMessageArgument> {
    text.split_once('=')
        .filter(|(number, _)| !number.trim().is_empty())
        .map(|(number, rest)| (number.trim().to_owned(), rest))
        .ok_or_else(|| MalformedMessageArgument {
            text: text.to_owned(),
            expected,
        })
}

pub fn print_message_list(result: &MessageListOutput, output: OutputFormat) {
    if matches!(output, OutputFormat::Json) {
        print_json(result);
        return;
    }
    let listing = &result.listing;
    let mut readable = String::new();
    let _ = writeln!(readable, "profile: {}", result.profile);
    let _ = writeln!(
        readable,
        "message class: {} ({})",
        listing.name, listing.description
    );
    let _ = writeln!(readable, "package: {}", listing.package);
    let _ = writeln!(readable, "original language: {}", listing.original_language);
    let _ = writeln!(readable, "messages: {}", listing.messages.len());
    for ListedMessage { message, long_text } in &listing.messages {
        let marks = match (message.self_explanatory, *long_text) {
            (true, false) => "",
            (true, true) => " [self-explanatory, long text]",
            (false, true) => " [long text]",
            (false, false) => " [not self-explanatory, no long text]",
        };
        let _ = writeln!(readable, "{}  {}{marks}", message.number, message.text);
    }
    out!("{readable}");
}

pub fn print_message_set(result: &MessageSetOutput, output: OutputFormat) {
    if matches!(output, OutputFormat::Json) {
        print_json(result);
        return;
    }
    let written = &result.result;
    let mut readable = String::new();
    let _ = writeln!(readable, "profile: {}", result.profile);
    let _ = writeln!(readable, "message class: {}", written.name);
    if let Some(transport) = &written.transport {
        let _ = writeln!(readable, "transport: {transport}");
    }
    let _ = writeln!(readable, "status: {}", result.status);
    for (label, numbers) in [
        ("added", &written.added),
        ("updated", &written.updated),
        ("unchanged", &written.unchanged),
    ] {
        if !numbers.is_empty() {
            let _ = writeln!(readable, "{label}: {}", numbers.join(", "));
        }
    }
    if let Some(warning) = &result.warning {
        let _ = writeln!(readable, "warning: {warning}");
    }
    out!("{readable}");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn merges_text_and_flag_by_number() {
        let changes = parse_changes(
            &strings(&["012=Order &1 = locked", "013=Other"]),
            &strings(&["012=false", "014=TRUE"]),
        )
        .unwrap();
        assert_eq!(changes.len(), 3);
        assert_eq!(changes[0].text.as_deref(), Some("Order &1 = locked"));
        assert_eq!(changes[0].self_explanatory, Some(false));
        assert_eq!(changes[1].self_explanatory, None);
        assert_eq!(changes[2].text, None);
        assert_eq!(changes[2].self_explanatory, Some(true));
    }

    #[test]
    fn refuses_what_it_cannot_read() {
        for (messages, flags) in [
            (strings(&["no equals sign"]), vec![]),
            (strings(&["=text"]), vec![]),
            (vec![], strings(&["012=maybe"])),
        ] {
            assert_eq!(
                parse_changes(&messages, &flags).unwrap_err().code(),
                "message_argument_malformed"
            );
        }
    }
}
