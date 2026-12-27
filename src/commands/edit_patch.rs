use std::fmt::Write as _;

use serde::Serialize;

use super::{
    dry_run::{ToWrite, announce},
    edit_activate::{ActivationOutput, Written, activate_written, render_activation_readable},
    edit_lock_warning::still_locked_warning,
    edit_object_identity::EditObjectIdentityOutput,
};
use crate::{
    cli::EditSourcePatchArgs,
    commands::{connect, staged_edit_policy},
    output::{OutputFormat, print_json},
    reported::Reported,
};
use fractal::reportable_error::{Report, ReportableError};
use fractal::sap::{
    editable_source::EditableAdtObjectType,
    source_patch::{
        AdtSourcePatchPreview, AdtSourcePatchRequest, AdtSourcePatchWriteResult,
        patch_adt_source_atomically, preview_adt_source_patch,
    },
};
use fractal::source_change::{PatchChange, same_source};

// The flags are the agent-facing JSON contract: `dry_run`, `wrote_source`, and
// `activated` are separately meaningful because a caller must be able to tell a
// preview from a save from an activation without parsing prose. Collapsing them
// into a state enum would change the emitted schema.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Serialize)]
pub struct EditSourcePatchOutput {
    ok: bool,
    profile: String,
    status: String,
    dry_run: bool,
    wrote_source: bool,
    activated: bool,
    #[serde(flatten)]
    object: EditObjectIdentityOutput,
    transport: Option<String>,
    replacements: usize,
    original_bytes: usize,
    proposed_bytes: usize,
    stored_bytes: Option<usize>,
    original_sha256: String,
    proposed_sha256: String,
    stored_sha256: Option<String>,
    sap_changed_submitted_source: Option<bool>,
    /// Present when the change landed but its lock could not be released.
    #[serde(skip_serializing_if = "Option::is_none")]
    warning: Option<String>,
    /// With `--activate`: the activation that followed the write.
    #[serde(skip_serializing_if = "Option::is_none")]
    activation: Option<ActivationOutput>,
}

pub async fn edit_source_patch(
    explicit_profile: Option<&str>,
    args: &EditSourcePatchArgs,
) -> Result<EditSourcePatchOutput, Reported> {
    let object_type = EditableAdtObjectType::parse(&args.object_type)?;
    let changes = changes(args)?;
    let (profile_name, profile, mut client) = connect(explicit_profile).await?;
    let request = AdtSourcePatchRequest {
        object_type,
        name: args.name.clone(),
        changes,
        expected_sha256: args.expected_sha256.clone(),
        transport: args.transport.clone(),
        staged_edits: staged_edit_policy(args.force, &profile.username),
        include: args.include.map(Into::into),
    };

    if args.dry_run {
        let preview = preview_adt_source_patch(&client, &profile.edit_policy(), &request).await?;
        return Ok(map_patch_preview(profile_name, preview));
    }

    let result = patch_adt_source_atomically(&mut client, &profile.edit_policy(), &request).await?;
    let mut output = map_applied_patch(profile_name, result);
    if args.activate {
        let written = Written {
            object_type: &args.object_type,
            name: &args.name,
            transport: &args.transport,
            stored_sha256: output.stored_sha256.as_deref().unwrap_or_default(),
        };
        let activation = activate_written(&mut client, &output.profile, &profile, written).await?;
        output.status.clone_from(&activation.status);
        output.activated = true;
        output.activation = Some(activation);
    }
    Ok(output)
}

/// `--find` and `--replace` paired in order.
fn changes(args: &EditSourcePatchArgs) -> Result<Vec<PatchChange>, PairsMismatched> {
    if args.find.len() != args.replace.len() {
        return Err(PairsMismatched {
            finds: args.find.len(),
            replaces: args.replace.len(),
        });
    }
    Ok(args
        .find
        .iter()
        .zip(&args.replace)
        .map(|(find, replace)| PatchChange {
            find: find.clone(),
            replace: replace.clone(),
        })
        .collect())
}

/// A patch with a different number of finds and replacements.
#[derive(Debug, thiserror::Error)]
#[error("{finds} --find but {replaces} --replace")]
pub struct PairsMismatched {
    finds: usize,
    replaces: usize,
}

impl ReportableError for PairsMismatched {
    fn report(&self) -> Report {
        Report::new("patch_pairs_mismatched")
            .with_hint("Give one --replace for each --find; they pair up in order.")
    }
}

pub fn print_edit_source_patch(result: &EditSourcePatchOutput, output: OutputFormat) {
    announce(result.dry_run, ToWrite::DropDryRun);
    if matches!(output, OutputFormat::Json) {
        print_json(result);
        return;
    }

    out!("{}", render_edit_source_patch_readable(result));
}

fn map_patch_preview(profile: String, preview: AdtSourcePatchPreview) -> EditSourcePatchOutput {
    EditSourcePatchOutput {
        ok: true,
        profile,
        status: "dry_run".to_owned(),
        dry_run: true,
        wrote_source: false,
        activated: false,
        object: preview.identity.into(),
        transport: preview.transport,
        replacements: preview.replacements,
        original_bytes: preview.original.bytes,
        proposed_bytes: preview.proposed.bytes,
        stored_bytes: None,
        original_sha256: preview.original.sha256,
        proposed_sha256: preview.proposed.sha256,
        stored_sha256: None,
        sap_changed_submitted_source: None,
        // A dry run never locks, so there is no lock to leave behind.
        warning: None,
        activation: None,
    }
}

fn map_applied_patch(profile: String, result: AdtSourcePatchWriteResult) -> EditSourcePatchOutput {
    let sap_changed_submitted_source = !same_source(&result.proposed.source, &result.stored.source);
    EditSourcePatchOutput {
        ok: true,
        profile,
        status: "stored_inactive".to_owned(),
        dry_run: false,
        wrote_source: true,
        activated: false,
        object: result.identity.into(),
        transport: result.transport,
        replacements: result.replacements,
        original_bytes: result.original.bytes,
        proposed_bytes: result.proposed.bytes,
        stored_bytes: Some(result.stored.bytes),
        original_sha256: result.original.sha256,
        proposed_sha256: result.proposed.sha256,
        stored_sha256: Some(result.stored.sha256),
        sap_changed_submitted_source: Some(sap_changed_submitted_source),
        warning: still_locked_warning(result.still_locked),
        activation: None,
    }
}

fn render_edit_source_patch_readable(result: &EditSourcePatchOutput) -> String {
    let mut output = String::new();
    let _ = writeln!(output, "profile: {}", result.profile);
    let _ = writeln!(
        output,
        "object: {} {}",
        result.object.object_type, result.object.name
    );
    let _ = writeln!(
        output,
        "transport: {}",
        result.transport.as_deref().unwrap_or("none")
    );
    if result.dry_run {
        let _ = writeln!(
            output,
            "status: dry run; no lock acquired and no source written"
        );
    } else if result.activated {
        let _ = writeln!(output, "status: stored, then activated");
    } else {
        let _ = writeln!(output, "status: stored as inactive source; not activated");
    }
    let _ = writeln!(output, "replacements: {}", result.replacements);
    let _ = writeln!(output, "original bytes: {}", result.original_bytes);
    let _ = writeln!(output, "proposed bytes: {}", result.proposed_bytes);
    if let Some(stored_bytes) = result.stored_bytes {
        let _ = writeln!(output, "stored bytes: {stored_bytes}");
    }
    let _ = writeln!(output, "original sha256: {}", result.original_sha256);
    let _ = writeln!(output, "proposed sha256: {}", result.proposed_sha256);
    if let Some(stored_sha256) = &result.stored_sha256 {
        let _ = writeln!(output, "stored sha256: {stored_sha256}");
    }
    if let Some(changed) = result.sap_changed_submitted_source {
        let _ = writeln!(
            output,
            "SAP changed submitted source: {}",
            if changed { "yes" } else { "no" }
        );
    }
    if result.dry_run {
        output.push_str(
            "note: a real patch re-reads and validates the source again while holding an ADT lock.\n",
        );
    }
    if let Some(warning) = &result.warning {
        let _ = writeln!(output, "warning: {warning}");
    }
    if let Some(activation) = &result.activation {
        let _ = write!(output, "\n{}", render_activation_readable(activation));
    }
    output
}

#[cfg(test)]
mod tests {
    use clap::{CommandFactory, Parser};

    use super::*;
    use crate::cli::{Cli, Command, EditCommand};
    use fractal::sap::editable_source::{AdtSourceSnapshot, EditableAdtSourceIdentity};
    use fractal::source_change::source_sha256;

    fn patch_args(cli: Cli) -> EditSourcePatchArgs {
        let Command::Edit {
            command: EditCommand::Patch(args),
        } = cli.command
        else {
            panic!("expected edit patch command");
        };
        args
    }

    #[test]
    fn finds_and_replaces_pair_up_in_order_and_must_match_in_number() {
        let parse = |extra: &[&str]| {
            let mut argv = vec![
                "fractal", "edit", "patch", "--type", "PROG", "--name", "ZSAMPLE",
            ];
            argv.extend_from_slice(extra);
            patch_args(Cli::try_parse_from(argv).unwrap())
        };
        let args = parse(&[
            "--find",
            "a",
            "--replace",
            "b",
            "--find",
            "c",
            "--replace",
            "d",
        ]);
        let pairs = changes(&args).unwrap();
        assert_eq!(
            (pairs[1].find.as_str(), pairs[1].replace.as_str()),
            ("c", "d")
        );

        let error = changes(&parse(&["--find", "a", "--find", "c", "--replace", "d"])).unwrap_err();
        assert_eq!(error.code(), "patch_pairs_mismatched");
    }

    #[test]
    fn parses_patch_arguments_with_an_optional_hash_and_dry_run() {
        let args = patch_args(
            Cli::try_parse_from([
                "fractal",
                "edit",
                "patch",
                "--type",
                "prog",
                "--name",
                "ZSAMPLE",
                "--find",
                "WRITE 'before'.",
                "--replace",
                "WRITE 'after'.",
                "--expected-sha256",
                &"a".repeat(64),
                "--transport",
                "ab1k900575",
                "--dry-run",
            ])
            .unwrap(),
        );

        assert_eq!(args.object_type, "prog");
        assert_eq!(args.name, "ZSAMPLE");
        assert_eq!(args.find, ["WRITE 'before'."]);
        assert_eq!(args.replace, ["WRITE 'after'."]);
        assert_eq!(args.expected_sha256, Some("a".repeat(64)));
        assert_eq!(args.transport.as_deref(), Some("ab1k900575"));
        assert!(args.dry_run);
    }

    #[test]
    fn patch_defaults_to_a_real_write_without_an_expected_hash() {
        let args = patch_args(
            Cli::try_parse_from([
                "fractal",
                "edit",
                "patch",
                "--type",
                "PROG",
                "--name",
                "ZSAMPLE",
                "--find",
                "before",
                "--replace",
                "after",
            ])
            .unwrap(),
        );

        assert_eq!(args.expected_sha256, None);
        assert_eq!(args.transport, None);
        assert!(!args.dry_run);
    }

    #[test]
    fn patch_help_says_saving_leaves_it_inactive_unless_told_to_activate() {
        let mut command = Cli::command();
        let edit = command
            .find_subcommand_mut("edit")
            .expect("edit subcommand exists");
        let patch = edit
            .find_subcommand_mut("patch")
            .expect("patch subcommand exists");
        let help = patch.render_long_help().to_string();

        assert!(help.contains("save it inactive; `--activate` activates it too"));
    }

    #[test]
    fn maps_a_dry_run_without_claiming_that_source_was_stored() {
        let original = "REPORT zsample.\nWRITE 'before'.\n";
        let proposed = "REPORT zsample.\nWRITE 'after'.\n";
        let output = map_patch_preview(
            "development".to_owned(),
            AdtSourcePatchPreview {
                identity: EditableAdtSourceIdentity {
                    object_type: EditableAdtObjectType::Program,
                    name: "ZSAMPLE".to_owned(),
                    object_uri: "/sap/bc/adt/programs/programs/zsample".to_owned(),
                    source_uri: "/sap/bc/adt/programs/programs/zsample/source/main".to_owned(),
                    include: None,
                },
                transport: Some("AB1K900575".to_owned()),
                original: AdtSourceSnapshot::from_parts(
                    original.to_owned(),
                    source_sha256(original),
                    original.len(),
                ),
                proposed: AdtSourceSnapshot::from_parts(
                    proposed.to_owned(),
                    source_sha256(proposed),
                    proposed.len(),
                ),
                replacements: 1,
            },
        );

        let json = serde_json::to_value(&output).unwrap();
        assert_eq!(json["status"], "dry_run");
        assert_eq!(json["wrote_source"], false);
        assert_eq!(json["activated"], false);
        assert_eq!(json["transport"], "AB1K900575");
        assert_eq!(json["stored_sha256"], serde_json::Value::Null);
        assert_eq!(
            json["sap_changed_submitted_source"],
            serde_json::Value::Null
        );
        assert!(render_edit_source_patch_readable(&output).contains("no source written"));
    }

    #[test]
    fn applied_output_detects_only_that_sap_changed_the_submitted_source() {
        let original = "REPORT zsample.\nWRITE 'before'.\n";
        let proposed = "REPORT zsample.\nWRITE 'after'.\n";
        let stored = "REPORT ZSAMPLE.\nWRITE 'after'.\n";
        let output = map_applied_patch(
            "development".to_owned(),
            AdtSourcePatchWriteResult {
                identity: EditableAdtSourceIdentity {
                    object_type: EditableAdtObjectType::Program,
                    name: "ZSAMPLE".to_owned(),
                    object_uri: "/sap/bc/adt/programs/programs/zsample".to_owned(),
                    source_uri: "/sap/bc/adt/programs/programs/zsample/source/main".to_owned(),
                    include: None,
                },
                transport: Some("AB1K900575".to_owned()),
                original: AdtSourceSnapshot::from_parts(
                    original.to_owned(),
                    source_sha256(original),
                    original.len(),
                ),
                proposed: AdtSourceSnapshot::from_parts(
                    proposed.to_owned(),
                    source_sha256(proposed),
                    proposed.len(),
                ),
                stored: AdtSourceSnapshot::from_parts(
                    stored.to_owned(),
                    source_sha256(stored),
                    stored.len(),
                ),
                replacements: 1,
                still_locked: false,
            },
        );

        let json = serde_json::to_value(&output).unwrap();
        assert_eq!(json["status"], "stored_inactive");
        assert_eq!(json["wrote_source"], true);
        assert_eq!(json["activated"], false);
        assert_eq!(json["transport"], "AB1K900575");
        assert_eq!(json["sap_changed_submitted_source"], true);
        for echo in ["find", "replace", "proposed_source", "stored_source"] {
            assert!(json.get(echo).is_none(), "{echo}");
        }
        let readable = render_edit_source_patch_readable(&output);
        assert!(readable.contains("stored as inactive source; not activated"));
        assert!(readable.contains("SAP changed submitted source: yes"));
    }
}
