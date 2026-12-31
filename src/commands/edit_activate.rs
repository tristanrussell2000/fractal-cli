use fractal::sap::object_address::{ObjectSpecError, parse_object_spec};
use std::fmt::Write as _;

use serde::Serialize;

use super::{connect, edit_object_identity::EditObjectIdentityOutput};
use crate::{
    cli::EditActivateArgs,
    output::{OutputFormat, print_json},
    reported::Reported,
};
use fractal::config::Profile;
use fractal::journal::recorder::Journal;
use fractal::reportable_error::{Report, ReportableError};
use fractal::sap::client::SapClient;
use fractal::sap::group_activation::{
    GroupActivationRequest, GroupActivationResult, GroupOutcome, activate_adt_sources_together,
};
use fractal::sap::{
    activation_request::AdtActivationMessage,
    editable_source::EditableAdtObjectType,
    metadata_activation::{
        MetadataObjectActivationRequest, MetadataObjectActivationResult, activate_metadata_object,
    },
    object_family::AdtObjectFamily,
    source_activation::{
        AdtSourceActivationRequest, AdtSourceActivationResult, PublishedInclude,
        activate_adt_source,
    },
    source_check::AdtSourceCheckMessage,
};
use fractal::source_change::source_sha256;
use fractal::suggested_command::writes;

#[derive(Debug, Serialize)]
pub struct EditActivationDiagnosticOutput {
    severity: String,
    text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    uri: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    include: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    line: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    column: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    object_description: Option<String>,
}

/// One activation, of either object family.
///
/// The fields only a source activation can report are grouped into
/// `source_details` and omitted entirely for a metadata object, rather than
/// being filled with plausible-looking defaults: a caller must never read
/// `precheck_errors: 0` and conclude a check passed when none was possible.
// The flags are the JSON contract, as with the other edit outputs: each answers
// a question a caller must be able to ask without parsing prose.
#[derive(Debug, Serialize)]
pub struct EditActivationOutput {
    ok: bool,
    profile: String,
    #[serde(flatten)]
    activation: ActivationOutput,
}

/// One activation, of either object family: what `edit activate` reports, and
/// what a write with `--activate` adds.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Serialize)]
pub struct ActivationOutput {
    pub(super) status: String,
    activated: bool,
    verified: bool,
    #[serde(flatten)]
    object: EditObjectIdentityOutput,
    transport: Option<String>,
    /// Absent for a class: each include has its own, in `published`.
    #[serde(skip_serializing_if = "Option::is_none")]
    active_sha256_after: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    active_bytes_after: Option<usize>,
    /// The activation landed and this journal entry could not be completed, so
    /// it is stuck at `pending`. The object is activated either way; the entry
    /// still holds the previous version and `undo` will take it with `--force`.
    #[serde(skip_serializing_if = "Option::is_none")]
    journal_entry_incomplete: Option<String>,
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    source_details: Option<SourceActivationDetails>,
    sap_reported_activation_executed: Option<bool>,
    activation_response_parsed: bool,
    activation_messages: Vec<EditActivationDiagnosticOutput>,
}

/// What only a source activation can report: a metadata object has no source
/// to pre-check and no inactive snapshot to compare against.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Serialize)]
pub struct SourceActivationDetails {
    precheck_clean: bool,
    precheck_errors: usize,
    precheck_warnings: usize,
    precheck_infos: usize,
    precheck_messages: Vec<EditActivationDiagnosticOutput>,
    #[serde(skip_serializing_if = "Option::is_none")]
    inactive_sha256_before: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    inactive_bytes_before: Option<usize>,
    active_matches_inactive: bool,
    inactive_version_exists_after: bool,
    /// For a class: each include this activation published, verified.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    published: Vec<PublishedIncludeOutput>,
    /// For a class: includes other users still have staged, which this
    /// activation left alone. Absent when it could not be read.
    #[serde(skip_serializing_if = "Option::is_none")]
    staged_by_others: Option<Vec<StagedIncludeOutput>>,
}

#[derive(Debug, Serialize)]
pub struct PublishedIncludeOutput {
    include: &'static str,
    inactive_sha256_before: String,
    active_sha256_after: String,
}

impl From<PublishedInclude> for PublishedIncludeOutput {
    fn from(published: PublishedInclude) -> Self {
        Self {
            include: published.include.as_str(),
            inactive_sha256_before: published.inactive.sha256,
            active_sha256_after: published.active.sha256,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct StagedIncludeOutput {
    include: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    user: Option<String>,
}

pub async fn edit_object_activate(
    explicit_profile: Option<&str>,
    args: &EditActivateArgs,
) -> Result<EditActivationOutput, Reported> {
    let (object_type, name) = single_object(args)?;
    AdtObjectFamily::parse(&object_type)?;
    let (profile_name, profile, mut client) = connect(explicit_profile).await?;
    let activation = activate_one(
        &mut client,
        &profile_name,
        &profile,
        &object_type,
        name,
        args.transport.clone(),
        args.no_journal,
    )
    .await?;
    Ok(EditActivationOutput {
        ok: true,
        profile: profile_name,
        activation,
    })
}

/// Activates what a write just stored, for its `--activate`. A failure keeps
/// the write, so the error says it is saved inactive and how to activate it.
pub(super) async fn activate_written(
    client: &mut SapClient,
    profile_name: &str,
    profile: &Profile,
    written: Written<'_>,
) -> Result<ActivationOutput, Reported> {
    activate_one(
        client,
        profile_name,
        profile,
        written.object_type,
        written.name.to_owned(),
        written.transport.clone(),
        false,
    )
    .await
    .map_err(|cause| {
        SavedInactive {
            object_type: written.object_type.to_ascii_uppercase(),
            name: written.name.to_ascii_uppercase(),
            stored_sha256: written.stored_sha256.to_owned(),
            cause,
        }
        .into()
    })
}

/// The object a write stored, as `--activate` needs it.
pub(super) struct Written<'a> {
    pub(super) object_type: &'a str,
    pub(super) name: &'a str,
    pub(super) transport: &'a Option<String>,
    pub(super) stored_sha256: &'a str,
}

async fn activate_one(
    client: &mut SapClient,
    profile_name: &str,
    profile: &Profile,
    object_type: &str,
    name: String,
    transport: Option<String>,
    no_journal: bool,
) -> Result<ActivationOutput, Reported> {
    let policy = profile.edit_policy();
    let journal = if no_journal {
        None
    } else {
        Some(Journal::open(profile_name, profile)?)
    };
    match AdtObjectFamily::parse(object_type)? {
        AdtObjectFamily::Source(object_type) => {
            let request = AdtSourceActivationRequest {
                object_type,
                name,
                transport,
            };
            let result = activate_adt_source(client, &policy, &request, journal.as_ref()).await?;
            Ok(map_source_activation_result(result))
        }
        AdtObjectFamily::Metadata(object_type) => {
            let request = MetadataObjectActivationRequest {
                object_type,
                name,
                transport,
            };
            let result =
                activate_metadata_object(client, &policy, &request, journal.as_ref()).await?;
            Ok(map_metadata_activation_result(result))
        }
    }
}

/// A write with `--activate` landed and its activation did not.
#[derive(Debug, thiserror::Error)]
#[error("{object_type} {name} was saved, but not activated: {}", cause.message())]
pub(super) struct SavedInactive {
    object_type: String,
    name: String,
    stored_sha256: String,
    cause: Reported,
}

impl ReportableError for SavedInactive {
    fn report(&self) -> Report {
        let lead = format!(
            "The write is saved inactive (stored SHA-256 {}): build the fix on it rather than repeating the write, then activate.",
            self.stored_sha256
        );
        let report = Report {
            code: self.cause.code(),
            status: self.cause.status(),
            hint: self.cause.hint(),
            suggested_command: None,
        }
        .led_by(&lead);
        report.with_command(
            self.cause
                .suggested_command()
                .unwrap_or_else(|| writes::edit_activate(&self.object_type, &self.name)),
        )
    }
}

/// The one object of a single activation: `--type` and `--name`, or a lone
/// `--object`.
fn single_object(args: &EditActivateArgs) -> Result<(String, String), ObjectSpecError> {
    if let [spec] = args.objects.as_slice() {
        return parse_object_spec(spec);
    }
    match (&args.object_type, &args.name) {
        (Some(object_type), Some(name)) => Ok((object_type.clone(), name.clone())),
        // clap requires both unless --object is given.
        _ => Err(ObjectSpecError(String::new())),
    }
}

/// A group of two or more names a type outside the source family.
#[derive(Debug, thiserror::Error)]
#[error("{0} cannot be activated in a group; group activation covers source-based types only")]
pub struct GroupTypeError(String);

impl ReportableError for GroupTypeError {
    fn report(&self) -> Report {
        Report::new("edit_activation_group_type_unsupported").with_hint(format!(
            "Activate it on its own with `--type` and `--name`; the group can take CLAS, INTF, PROG, INCL, FUNC, DDLS, TABL, STRU, BDEF, SRVD, DDLX and DCLS. ({})",
            self.0
        ))
    }
}

#[derive(Debug, Serialize)]
pub struct GroupMemberOutput {
    object_type: &'static str,
    name: String,
    object_uri: String,
    status: &'static str,
    activated: bool,
    verified: bool,
    /// Absent for a class: each include has its own, in `published`.
    #[serde(skip_serializing_if = "Option::is_none")]
    active_sha256_after: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    published: Vec<PublishedIncludeOutput>,
    #[serde(skip_serializing_if = "Option::is_none")]
    journal_entry_incomplete: Option<String>,
    activation_messages: Vec<EditActivationDiagnosticOutput>,
}

#[derive(Debug, Serialize)]
pub struct GroupActivationOutput {
    ok: bool,
    profile: String,
    status: &'static str,
    /// As a single activation reports them. A group succeeds only when every
    /// member is activated and verified; anything less is an error.
    activated: bool,
    verified: bool,
    transport: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    journal_group: Option<String>,
    objects: Vec<GroupMemberOutput>,
    /// Named, but with nothing staged, so left out of the request.
    nothing_to_activate: Vec<String>,
    sap_reported_activation_executed: Option<bool>,
    activation_messages: Vec<EditActivationDiagnosticOutput>,
}

/// `edit activate` with two or more `--object`s.
pub async fn edit_group_activate(
    explicit_profile: Option<&str>,
    args: &EditActivateArgs,
) -> Result<GroupActivationOutput, Reported> {
    let mut objects = Vec::with_capacity(args.objects.len());
    for spec in &args.objects {
        let (object_type, name) = parse_object_spec(spec)?;
        match AdtObjectFamily::parse(&object_type)? {
            AdtObjectFamily::Source(object_type) => objects.push((object_type, name)),
            AdtObjectFamily::Metadata(_) => return Err(GroupTypeError(spec.clone()).into()),
        }
    }
    let (profile_name, profile, mut client) = connect(explicit_profile).await?;
    let journal = if args.no_journal {
        None
    } else {
        Some(Journal::open(&profile_name, &profile)?)
    };
    let request = GroupActivationRequest {
        objects,
        transport: args.transport.clone(),
    };
    let result = activate_adt_sources_together(
        &mut client,
        &profile.edit_policy(),
        &request,
        journal.as_ref(),
    )
    .await?;
    Ok(map_group_activation_result(profile_name, result))
}

fn map_group_activation_result(
    profile: String,
    result: GroupActivationResult,
) -> GroupActivationOutput {
    GroupActivationOutput {
        ok: true,
        profile,
        status: "activated_verified",
        activated: true,
        verified: true,
        transport: result.transport,
        journal_group: result.group,
        objects: result
            .members
            .into_iter()
            .map(|member| GroupMemberOutput {
                object_type: member.identity.object_type.as_str(),
                name: member.identity.name,
                object_uri: member.identity.object_uri,
                status: member.outcome.as_str(),
                activated: member.outcome == GroupOutcome::Activated,
                verified: member.outcome == GroupOutcome::Activated,
                active_sha256_after: member
                    .active_after
                    .filter(|_| member.identity.object_type != EditableAdtObjectType::Class)
                    .map(|active| active.sha256),
                published: member
                    .published
                    .into_iter()
                    .map(PublishedIncludeOutput::from)
                    .collect(),
                journal_entry_incomplete: member.journal_entry_incomplete,
                activation_messages: member.messages.into_iter().map(diagnostic).collect(),
            })
            .collect(),
        nothing_to_activate: result
            .nothing_to_activate
            .into_iter()
            .map(|identity| identity.name)
            .collect(),
        sap_reported_activation_executed: result.sap_reported_activation_executed,
        activation_messages: result
            .general_messages
            .into_iter()
            .map(diagnostic)
            .collect(),
    }
}

fn diagnostic(message: AdtActivationMessage) -> EditActivationDiagnosticOutput {
    EditActivationDiagnosticOutput {
        severity: message.severity.as_str().to_owned(),
        text: message.text,
        uri: message.href,
        include: None,
        line: message.line,
        column: None,
        object_description: message.object_description,
    }
}

pub fn print_group_activate(result: &GroupActivationOutput, output: OutputFormat) {
    if matches!(output, OutputFormat::Json) {
        print_json(result);
        return;
    }
    let mut text = String::new();
    let _ = writeln!(
        text,
        "Activated {} object(s) together:",
        result.objects.len()
    );
    for object in &result.objects {
        let state = if object.activated && object.verified {
            "activated and verified"
        } else {
            object.status
        };
        let _ = writeln!(text, "  {} {}: {state}", object.object_type, object.name);
    }
    if !result.nothing_to_activate.is_empty() {
        let _ = writeln!(
            text,
            "Nothing staged, left out: {}",
            result.nothing_to_activate.join(", ")
        );
    }
    for message in result
        .objects
        .iter()
        .flat_map(|object| &object.activation_messages)
        .chain(&result.activation_messages)
    {
        let _ = writeln!(text, "{}: {}", message.severity, message.text);
    }
    out!("{text}");
}

pub fn print_edit_object_activate(result: &EditActivationOutput, output: OutputFormat) {
    if matches!(output, OutputFormat::Json) {
        print_json(result);
        return;
    }
    out!(
        "profile: {}\n{}",
        result.profile,
        render_activation_readable(&result.activation)
    );
}

fn map_source_activation_result(result: AdtSourceActivationResult) -> ActivationOutput {
    let whole = (result.identity.object_type != EditableAdtObjectType::Class)
        .then_some((result.inactive, result.active));
    ActivationOutput {
        status: "activated_verified".to_owned(),
        activated: true,
        verified: true,
        object: result.identity.into(),
        transport: result.transport,
        active_sha256_after: whole.as_ref().map(|(_, active)| active.sha256.clone()),
        active_bytes_after: whole.as_ref().map(|(_, active)| active.bytes),
        journal_entry_incomplete: result.journal_entry_incomplete,
        source_details: Some(SourceActivationDetails {
            precheck_clean: result.precheck.clean,
            precheck_errors: result.precheck.errors,
            precheck_warnings: result.precheck.warnings,
            precheck_infos: result.precheck.infos,
            precheck_messages: result
                .precheck
                .messages
                .into_iter()
                .map(map_precheck_message)
                .collect(),
            inactive_sha256_before: whole.as_ref().map(|(inactive, _)| inactive.sha256.clone()),
            inactive_bytes_before: whole.as_ref().map(|(inactive, _)| inactive.bytes),
            active_matches_inactive: true,
            inactive_version_exists_after: false,
            published: result
                .published
                .into_iter()
                .map(PublishedIncludeOutput::from)
                .collect(),
            staged_by_others: result.staged_by_others.map(|staged| {
                staged
                    .into_iter()
                    .map(|staged| StagedIncludeOutput {
                        include: staged.include.as_str(),
                        user: staged.author,
                    })
                    .collect()
            }),
        }),
        sap_reported_activation_executed: result.sap_reported_activation_executed,
        activation_response_parsed: result.activation_response_parsed,
        activation_messages: result
            .activation_messages
            .into_iter()
            .map(map_activation_message)
            .collect(),
    }
}

fn map_metadata_activation_result(result: MetadataObjectActivationResult) -> ActivationOutput {
    ActivationOutput {
        status: "activated_verified".to_owned(),
        activated: true,
        verified: true,
        object: result.identity.into(),
        transport: result.transport,
        active_sha256_after: Some(source_sha256(&result.active_xml)),
        active_bytes_after: Some(result.active_xml.len()),
        journal_entry_incomplete: result.journal_entry_incomplete,
        // No source to pre-check and no inactive snapshot to compare against.
        source_details: None,
        sap_reported_activation_executed: result.sap_reported_activation_executed,
        activation_response_parsed: result.activation_response_parsed,
        activation_messages: result
            .activation_messages
            .into_iter()
            .map(map_activation_message)
            .collect(),
    }
}

fn map_precheck_message(message: AdtSourceCheckMessage) -> EditActivationDiagnosticOutput {
    EditActivationDiagnosticOutput {
        severity: message.severity.as_str().to_owned(),
        include: message
            .include
            .map(fractal::sap::class_include::ClassInclude::as_str),
        uri: message.uri,
        line: message.line,
        column: message.column,
        text: message.text,
        object_description: None,
    }
}

fn map_activation_message(message: AdtActivationMessage) -> EditActivationDiagnosticOutput {
    EditActivationDiagnosticOutput {
        severity: message.severity.as_str().to_owned(),
        text: message.text,
        uri: None,
        include: None,
        line: message.line,
        column: None,
        object_description: message.object_description,
    }
}

pub(super) fn render_activation_readable(result: &ActivationOutput) -> String {
    let mut output = String::new();
    if let Some(entry) = &result.journal_entry_incomplete {
        let _ = writeln!(
            output,
            "warning: the object is activated, but journal entry {entry} could not be completed"
        );
    }
    let _ = writeln!(
        output,
        "object: {} {}",
        result.object.object_type, result.object.name
    );
    let _ = writeln!(output, "status: activated and verified");
    if let Some(transport) = &result.transport {
        let _ = writeln!(output, "transport: {transport}");
    }
    if let Some(details) = &result.source_details {
        let _ = writeln!(
            output,
            "precheck: {} error(s), {} warning(s), {} info message(s)",
            details.precheck_errors, details.precheck_warnings, details.precheck_infos
        );
        if let Some(before) = &details.inactive_sha256_before {
            let _ = writeln!(output, "inactive SHA-256 before: {before}");
        }
    }
    if let Some(after) = &result.active_sha256_after {
        let _ = writeln!(output, "active SHA-256 after: {after}");
    }
    if let Some(details) = &result.source_details {
        let _ = writeln!(output, "active source matches inactive source: true");
        let _ = writeln!(output, "inactive version exists after: false");
        for published in &details.published {
            let _ = writeln!(
                output,
                "published {}: SHA-256 {}",
                published.include, published.active_sha256_after
            );
        }
        if let Some(staged) = details.staged_by_others.as_ref().filter(|s| !s.is_empty()) {
            let names: Vec<String> = staged
                .iter()
                .map(|staged| {
                    staged.user.as_ref().map_or_else(
                        || staged.include.to_owned(),
                        |user| format!("{} ({user})", staged.include),
                    )
                })
                .collect();
            let _ = writeln!(
                output,
                "still staged by others, not activated: {}",
                names.join(", ")
            );
        }
    }
    let reported = result
        .sap_reported_activation_executed
        .map_or(
            "not reported",
            |executed| if executed { "true" } else { "false" },
        );
    let _ = writeln!(output, "SAP reported activation executed: {reported}");
    let _ = writeln!(
        output,
        "activation response parsed: {}",
        result.activation_response_parsed
    );
    if result.sap_reported_activation_executed == Some(false) {
        output.push_str(
            "note: SAP reported activationExecuted=false, but the object was read back as active.\n",
        );
    }
    if let Some(details) = &result.source_details
        && !details.precheck_messages.is_empty()
    {
        output.push_str("precheck messages:\n");
        render_diagnostics(&mut output, &details.precheck_messages);
    }
    if !result.activation_messages.is_empty() {
        output.push_str("activation messages:\n");
        render_diagnostics(&mut output, &result.activation_messages);
    }
    output
}

fn render_diagnostics(output: &mut String, messages: &[EditActivationDiagnosticOutput]) {
    for message in messages {
        let position = match (message.include, message.line) {
            (Some(include), Some(line)) => Some(format!("{include} line {line}")),
            (Some(include), None) => Some(include.to_owned()),
            (None, Some(line)) => Some(format!("line {line}")),
            (None, None) => None,
        };
        let location = match (&message.object_description, position) {
            (Some(object), Some(position)) => format!(" {object}, {position}"),
            (Some(object), None) => format!(" {object}"),
            (None, Some(position)) => format!(" {position}"),
            (None, None) => String::new(),
        };
        let _ = writeln!(output, "- {}{location}: {}", message.severity, message.text);
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser;
    use fractal::sap::adt_version::AdtVersion;

    use super::*;
    use crate::cli::{Cli, Command, EditCommand};
    use fractal::sap::{
        activation_request::AdtActivationMessage,
        adt_message_severity::AdtMessageSeverity,
        editable_source::{AdtSourceSnapshot, EditableAdtObjectType, EditableAdtSourceIdentity},
        source_activation::AdtSourceActivationResult,
        source_check::AdtSourceCheckResult,
    };

    #[test]
    fn parses_activation_arguments() {
        let cli = Cli::try_parse_from([
            "fractal",
            "edit",
            "activate",
            "--type",
            "CLAS",
            "--name",
            "ZCL_SAMPLE",
            "--transport",
            "AB1K900575",
        ])
        .unwrap();
        let Command::Edit {
            command: EditCommand::Activate(args),
        } = cli.command
        else {
            panic!("expected edit activate command");
        };

        assert_eq!(args.object_type.as_deref(), Some("CLAS"));
        assert_eq!(args.name.as_deref(), Some("ZCL_SAMPLE"));
        assert_eq!(args.transport.as_deref(), Some("AB1K900575"));
    }

    fn activate_args(argv: &[&str]) -> Result<EditActivateArgs, clap::Error> {
        let mut full = vec!["fractal", "edit", "activate"];
        full.extend_from_slice(argv);
        let Command::Edit {
            command: EditCommand::Activate(args),
        } = Cli::try_parse_from(full)?.command
        else {
            panic!("expected edit activate command");
        };
        Ok(args)
    }

    #[test]
    fn several_objects_are_named_one_flag_each() {
        let args = activate_args(&[
            "--object",
            "DDLS:ZSAMPLE_PARENT",
            "--object",
            "DDLS:/ACME/CHILD",
        ])
        .unwrap();
        assert_eq!(args.objects, ["DDLS:ZSAMPLE_PARENT", "DDLS:/ACME/CHILD"]);
    }

    #[test]
    fn the_two_ways_of_naming_objects_do_not_mix() {
        assert!(activate_args(&["--type", "DDLS", "--name", "ZA", "--object", "DDLS:ZB"]).is_err());
        assert!(activate_args(&[]).is_err(), "something must be named");
        assert!(
            activate_args(&["--type", "DDLS"]).is_err(),
            "a type needs a name"
        );
    }

    #[test]
    fn a_group_reports_activated_and_verified_as_a_single_activation_does() {
        let member = |name: &str| fractal::sap::group_activation::GroupMember {
            identity: EditableAdtSourceIdentity {
                object_type: EditableAdtObjectType::Class,
                name: name.to_owned(),
                object_uri: format!("/sap/bc/adt/oo/classes/{}", name.to_lowercase()),
                source_uri: format!("/sap/bc/adt/oo/classes/{}/source/main", name.to_lowercase()),
                include: None,
            },
            outcome: GroupOutcome::Activated,
            active_after: Some(AdtSourceSnapshot::from_parts(
                String::new(),
                "main".to_owned(),
                0,
            )),
            published: vec![fractal::sap::source_activation::PublishedInclude {
                include: fractal::sap::class_include::ClassInclude::Testclasses,
                inactive: AdtSourceSnapshot::from_parts(String::new(), "tests".to_owned(), 0),
                active: AdtSourceSnapshot::from_parts(String::new(), "tests".to_owned(), 0),
            }],
            messages: Vec::new(),
            journal_entry_incomplete: None,
        };
        let output = map_group_activation_result(
            "development".to_owned(),
            GroupActivationResult {
                group: None,
                transport: None,
                members: vec![member("ZCL_SAMPLE_A"), member("ZCL_SAMPLE_B")],
                nothing_to_activate: Vec::new(),
                sap_reported_activation_executed: Some(true),
                general_messages: Vec::new(),
            },
        );

        let json = serde_json::to_value(&output).unwrap();
        assert_eq!(json["status"], "activated_verified");
        assert_eq!(json["activated"], true);
        assert_eq!(json["verified"], true);
        for object in json["objects"].as_array().unwrap() {
            assert_eq!(object["status"], "activated_verified");
            assert_eq!(object["activated"], true);
            assert_eq!(object["verified"], true);
            assert!(object.get("active_sha256_after").is_none());
            assert_eq!(object["published"][0]["include"], "testclasses");
            assert_eq!(object["published"][0]["active_sha256_after"], "tests");
        }
    }

    #[test]
    fn a_failed_activation_after_a_write_keeps_its_code_and_says_the_write_is_saved() {
        let error = SavedInactive {
            object_type: "CLAS".to_owned(),
            name: "ZCL_SAMPLE".to_owned(),
            stored_sha256: "abc123".to_owned(),
            cause: GroupTypeError("DTEL:ZSAMPLE".to_owned()).into(),
        };
        let reported = Reported::from(error);

        assert_eq!(reported.code(), "edit_activation_group_type_unsupported");
        assert!(
            reported
                .message()
                .starts_with("CLAS ZCL_SAMPLE was saved, but not activated:")
        );
        let hint = reported.hint().unwrap();
        assert!(
            hint.starts_with("The write is saved inactive (stored SHA-256 abc123)"),
            "{hint}"
        );
        assert!(
            hint.contains("Activate it on its own"),
            "the cause's hint is kept: {hint}"
        );
        assert_eq!(
            reported.suggested_command().as_deref(),
            Some("fractal edit activate --type CLAS --name ZCL_SAMPLE")
        );
    }

    #[test]
    fn a_dry_run_cannot_also_activate() {
        for argv in [
            [
                "edit",
                "patch",
                "--type",
                "PROG",
                "--name",
                "ZSAMPLE",
                "--find",
                "a",
                "--replace",
                "b",
            ]
            .as_slice(),
            [
                "edit",
                "set",
                "--type",
                "PROG",
                "--name",
                "ZSAMPLE",
                "--source-file",
                "x.abap",
            ]
            .as_slice(),
        ] {
            let mut full = vec!["fractal"];
            full.extend_from_slice(argv);
            assert!(Cli::try_parse_from(full.iter().chain(&["--activate"])).is_ok());
            assert!(
                Cli::try_parse_from(full.iter().chain(&["--activate", "--dry-run"])).is_err(),
                "{argv:?}"
            );
        }
    }

    #[test]
    fn maps_and_renders_verified_activation() {
        let output = map_source_activation_result(AdtSourceActivationResult {
            journal_entry_incomplete: None,
            identity: EditableAdtSourceIdentity {
                object_type: EditableAdtObjectType::Class,
                name: "ZCL_SAMPLE".to_owned(),
                object_uri: "/sap/bc/adt/oo/classes/zcl_sample".to_owned(),
                source_uri: "/sap/bc/adt/oo/classes/zcl_sample/source/main".to_owned(),
                include: Some(fractal::sap::class_include::ClassInclude::Main),
            },
            transport: Some("AB1K900575".to_owned()),
            precheck: AdtSourceCheckResult {
                identity: EditableAdtSourceIdentity {
                    object_type: EditableAdtObjectType::Class,
                    name: "ZCL_SAMPLE".to_owned(),
                    object_uri: "/sap/bc/adt/oo/classes/zcl_sample".to_owned(),
                    source_uri: "/sap/bc/adt/oo/classes/zcl_sample/source/main".to_owned(),
                    include: Some(fractal::sap::class_include::ClassInclude::Main),
                },
                requested_version: AdtVersion::Inactive,
                check_executed: true,
                inactive_version_exists: Some(true),
                clean: true,
                errors: 0,
                warnings: 1,
                infos: 0,
                messages: vec![AdtSourceCheckMessage {
                    severity: AdtMessageSeverity::Warning,
                    text: "Obsolete statement".to_owned(),
                    uri: None,
                    include: None,
                    line: Some(8),
                    column: None,
                }],
            },
            inactive: AdtSourceSnapshot::from_parts(
                "CLASS zcl_sample DEFINITION.\nENDCLASS.\n".to_owned(),
                "same".to_owned(),
                100,
            ),
            active: AdtSourceSnapshot::from_parts(
                "CLASS zcl_sample DEFINITION.\nENDCLASS.\n".to_owned(),
                "same".to_owned(),
                100,
            ),
            sap_reported_activation_executed: Some(true),
            activation_response_parsed: true,
            activation_messages: vec![AdtActivationMessage {
                severity: AdtMessageSeverity::Info,
                text: "Activation completed".to_owned(),
                line: None,
                object_description: Some("Class ZCL_SAMPLE".to_owned()),
                href: None,
            }],
            published: vec![fractal::sap::source_activation::PublishedInclude {
                include: fractal::sap::class_include::ClassInclude::Implementations,
                inactive: AdtSourceSnapshot::from_parts("x".to_owned(), "e1a8".to_owned(), 1),
                active: AdtSourceSnapshot::from_parts("x".to_owned(), "e1a8".to_owned(), 1),
            }],
            staged_by_others: Some(vec![fractal::sap::staged_work::StagedInclude {
                include: fractal::sap::class_include::ClassInclude::Main,
                author: Some("COLLEAGUE".to_owned()),
            }]),
        });

        let json = serde_json::to_value(&output).unwrap();
        assert_eq!(json["status"], "activated_verified");
        assert_eq!(json["activated"], true);
        assert_eq!(json["verified"], true);
        assert_eq!(json["precheck_warnings"], 1);
        assert_eq!(json["sap_reported_activation_executed"], true);
        assert_eq!(json["published"][0]["include"], "implementations");
        assert_eq!(json["published"][0]["active_sha256_after"], "e1a8");
        // A class's top-level hash would be its main include's, whichever was written.
        assert!(json.get("active_sha256_after").is_none());
        assert!(json.get("inactive_sha256_before").is_none());
        assert_eq!(json["staged_by_others"][0]["user"], "COLLEAGUE");
        let readable = render_activation_readable(&output);
        assert!(readable.contains("status: activated and verified"));
        assert!(readable.contains("warning line 8: Obsolete statement"));
        assert!(readable.contains("info Class ZCL_SAMPLE: Activation completed"));
        assert!(readable.contains("published implementations: SHA-256 e1a8"));
        assert!(!readable.contains("active SHA-256 after"));
        assert!(readable.contains("still staged by others, not activated: main (COLLEAGUE)"));
    }
}
