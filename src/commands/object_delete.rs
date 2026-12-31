use std::fmt::Write as _;

use serde::Serialize;

use fractal::journal::recorder::Journal;

use super::{
    connect,
    dry_run::{ToWrite, announce},
    edit_object_identity::EditObjectIdentityOutput,
    staged_edit_policy,
};
use crate::{
    cli::ObjectDeleteArgs,
    output::{OutputFormat, print_json},
    reported::Reported,
};
use fractal::sap::{
    class_include::ClassInclude,
    editable_source::EditableAdtObjectType,
    function_group_lifecycle::{delete_function_group, delete_function_part},
    metadata_object::{delete_metadata_object, preview_metadata_object_deletion},
    object_deletion::{
        AdtObjectDeletionPreview, AdtObjectDeletionRequest, AdtObjectDeletionResult,
        DeletionGuards, delete_adt_object, preview_adt_object_deletion,
    },
    object_family::AdtObjectFamily,
    repository_kind::RepositoryKind,
};

// As with the other edit outputs, the flags are the JSON contract: `dry_run`,
// `deleted`, and `forced` each answer a different question a caller must be
// able to ask without parsing prose.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Serialize)]
pub struct EditObjectDeleteOutput {
    ok: bool,
    profile: String,
    status: String,
    dry_run: bool,
    deleted: bool,
    forced: bool,
    #[serde(flatten)]
    object: EditObjectIdentityOutput,
    transport: Option<String>,
    /// Objects SAP reports as genuine references. Non-empty on a completed
    /// delete only when `--force` overrode the refusal.
    direct_usages: Vec<String>,
    /// Another user's unactivated work that a delete would destroy. Reported
    /// by a dry run.
    #[serde(skip_serializing_if = "Option::is_none")]
    staged_by_another: Option<StagedByAnotherOutput>,
    /// The object is gone and this journal entry could not be completed, so it
    /// is stuck at `pending`. It still holds the content, which is what a
    /// restore needs.
    #[serde(skip_serializing_if = "Option::is_none")]
    journal_entry_incomplete: Option<String>,
    /// The function group whose main program was activated so that it no
    /// longer lists a deleted include.
    #[serde(skip_serializing_if = "Option::is_none")]
    main_program_activated: Option<String>,
    /// Present when the object is gone but its lock could not be released.
    #[serde(skip_serializing_if = "Option::is_none")]
    warning: Option<String>,
}

#[derive(Debug, Serialize)]
struct StagedByAnotherOutput {
    author: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    include: Option<&'static str>,
}

/// The delete landed but SAP still holds the name.
pub fn name_still_locked_warning(still_locked: bool) -> Option<String> {
    still_locked.then(|| {
        "The object is deleted, but releasing its lock failed, so SAP still holds the name: recreating it is refused as \"currently editing\" until the session times out. Clear the lock in SM12 to reuse the name sooner; do not repeat the delete."
            .to_owned()
    })
}

/// # Errors
///
/// Returns [`Reported`] when the type is unknown, validation fails, the object
/// is still referenced, or SAP rejects or fails to complete the delete.
pub async fn object_delete(
    explicit_profile: Option<&str>,
    args: &ObjectDeleteArgs,
) -> Result<EditObjectDeleteOutput, Reported> {
    if RepositoryKind::parse(&args.object_type).is_ok_and(|kind| kind == RepositoryKind::Fugr) {
        return function_group_delete(explicit_profile, args).await;
    }
    let object_type = AdtObjectFamily::parse(&args.object_type)?;
    let (profile_name, profile, mut client) = connect(explicit_profile).await?;
    let policy = &profile.edit_policy();
    let guards = DeletionGuards {
        force: args.force,
        staged_edits: staged_edit_policy(args.delete_staged, &profile.username),
    };
    // A dry run destroys nothing, so it records nothing.
    let journal = if args.no_journal || args.dry_run {
        None
    } else {
        Some(Journal::open(&profile_name, &profile)?)
    };

    match object_type {
        AdtObjectFamily::Source(object_type) => {
            let request = AdtObjectDeletionRequest {
                object_type,
                name: args.name.clone(),
                transport: args.transport.clone(),
                force: guards.force,
                staged_edits: guards.staged_edits,
            };
            if args.dry_run {
                let preview = preview_adt_object_deletion(&mut client, policy, &request).await?;
                return Ok(map_deletion_preview(profile_name, preview));
            }
            if matches!(
                object_type,
                EditableAdtObjectType::FunctionModule | EditableAdtObjectType::Include
            ) {
                let deleted =
                    delete_function_part(&mut client, policy, &request, journal.as_ref()).await?;
                let mut output = map_deletion_result(profile_name, deleted.result);
                output.main_program_activated = deleted.main_program_activated;
                return Ok(output);
            }
            let result = delete_adt_object(&mut client, policy, &request, journal.as_ref()).await?;
            Ok(map_deletion_result(profile_name, result))
        }
        AdtObjectFamily::Metadata(object_type) => {
            if args.dry_run {
                let preview = preview_metadata_object_deletion(
                    &mut client,
                    policy,
                    object_type,
                    &args.name,
                    args.transport.as_deref(),
                    &guards,
                )
                .await?;
                return Ok(map_deletion_preview(profile_name, preview));
            }
            let result = delete_metadata_object(
                &mut client,
                policy,
                object_type,
                &args.name,
                args.transport.as_deref(),
                &guards,
                journal.as_ref(),
            )
            .await?;
            Ok(map_deletion_result(profile_name, result))
        }
    }
}

/// `fractal delete --type FUGR`: a function group, once only its generated
/// includes are left.
async fn function_group_delete(
    explicit_profile: Option<&str>,
    args: &ObjectDeleteArgs,
) -> Result<EditObjectDeleteOutput, Reported> {
    let (profile_name, profile, mut client) = connect(explicit_profile).await?;
    let result = delete_function_group(
        &mut client,
        &profile.edit_policy(),
        &args.name,
        args.transport.as_deref(),
        args.dry_run,
    )
    .await?;
    Ok(EditObjectDeleteOutput {
        ok: true,
        profile: profile_name,
        status: if result.deleted {
            "deleted_verified"
        } else {
            "dry_run_would_delete"
        }
        .to_owned(),
        dry_run: args.dry_run,
        deleted: result.deleted,
        forced: false,
        object: EditObjectIdentityOutput {
            object_type: "FUGR".to_owned(),
            name: result.name,
            object_uri: result.object_uri,
            source_uri: None,
            include: None,
        },
        transport: result.transport,
        direct_usages: Vec::new(),
        staged_by_another: None,
        journal_entry_incomplete: None,
        main_program_activated: None,
        warning: name_still_locked_warning(result.name_still_locked),
    })
}

pub fn print_object_delete(result: &EditObjectDeleteOutput, output: OutputFormat) {
    announce(result.dry_run, ToWrite::DropDryRun);
    if matches!(output, OutputFormat::Json) {
        print_json(result);
        return;
    }
    out!("{}", render_object_delete_readable(result));
}

fn map_deletion_preview(
    profile: String,
    preview: AdtObjectDeletionPreview,
) -> EditObjectDeleteOutput {
    EditObjectDeleteOutput {
        ok: true,
        profile,
        status: if preview.would_delete {
            "dry_run_would_delete".to_owned()
        } else {
            "dry_run_would_refuse".to_owned()
        },
        dry_run: true,
        deleted: false,
        forced: false,
        object: preview.identity.into(),
        transport: preview.transport,
        direct_usages: preview.direct_usages,
        staged_by_another: preview.staged_by_another.map(|work| StagedByAnotherOutput {
            author: work.author,
            include: work.include.map(ClassInclude::as_str),
        }),
        // A dry run records nothing, so it has nothing left incomplete.
        journal_entry_incomplete: None,
        main_program_activated: None,
        warning: None,
    }
}

fn map_deletion_result(profile: String, result: AdtObjectDeletionResult) -> EditObjectDeleteOutput {
    EditObjectDeleteOutput {
        ok: true,
        profile,
        status: "deleted_verified".to_owned(),
        dry_run: false,
        deleted: true,
        forced: result.forced,
        object: result.identity.into(),
        transport: result.transport,
        direct_usages: result.direct_usages,
        staged_by_another: None,
        journal_entry_incomplete: result.journal_entry_incomplete,
        main_program_activated: None,
        warning: name_still_locked_warning(result.name_still_locked),
    }
}

fn render_object_delete_readable(result: &EditObjectDeleteOutput) -> String {
    let mut output = String::new();
    if let Some(warning) = &result.warning {
        let _ = writeln!(output, "warning: {warning}");
    }
    if let Some(entry) = &result.journal_entry_incomplete {
        let _ = writeln!(
            output,
            "warning: the object is deleted, but journal entry {entry} could not be completed"
        );
    }
    let _ = writeln!(output, "profile: {}", result.profile);
    let _ = writeln!(
        output,
        "object: {} {}",
        result.object.object_type, result.object.name
    );
    if let Some(transport) = &result.transport {
        let _ = writeln!(output, "transport: {transport}");
    }
    if result.dry_run {
        let _ = writeln!(
            output,
            "status: dry run, nothing deleted; a real delete would {}",
            if result.status == "dry_run_would_delete" {
                "proceed"
            } else {
                "be refused"
            }
        );
    } else {
        let _ = writeln!(output, "status: deleted and verified gone");
        if let Some(group) = &result.main_program_activated {
            let _ = writeln!(
                output,
                "group: {group}'s main program activated, so it no longer includes it"
            );
        }
        if result.forced {
            let _ = writeln!(output, "forced: references were overridden");
        }
    }
    if let Some(staged) = &result.staged_by_another {
        let _ = writeln!(
            output,
            "unactivated work by {}{}: a delete destroys it",
            staged.author,
            staged
                .include
                .map_or_else(String::new, |include| format!(" in the {include} include"))
        );
    }
    if result.direct_usages.is_empty() {
        let _ = writeln!(output, "referenced by: nothing");
    } else {
        let _ = writeln!(output, "referenced by:");
        for usage in &result.direct_usages {
            let _ = writeln!(output, "- {usage}");
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;
    use crate::cli::{Cli, Command};
    use fractal::sap::{
        adt_object_identity::AdtObjectIdentity,
        editable_source::{EditableAdtObjectType, EditableAdtSourceIdentity},
    };

    fn delete_args(cli: Cli) -> ObjectDeleteArgs {
        let Command::Delete(args) = cli.command else {
            panic!("expected delete command");
        };
        args
    }

    fn identity() -> AdtObjectIdentity {
        EditableAdtSourceIdentity {
            object_type: EditableAdtObjectType::Program,
            name: "ZSAMPLE".to_owned(),
            object_uri: "/sap/bc/adt/programs/programs/zsample".to_owned(),
            source_uri: "/sap/bc/adt/programs/programs/zsample/source/main".to_owned(),
            include: None,
        }
        .into()
    }

    #[test]
    fn defaults_to_a_guarded_non_dry_delete() {
        let args = delete_args(
            Cli::try_parse_from(["fractal", "delete", "--type", "PROG", "--name", "ZSAMPLE"])
                .unwrap(),
        );

        assert!(!args.force);
        assert!(!args.dry_run);
        assert_eq!(args.transport, None);
    }

    #[test]
    fn parses_force_and_dry_run() {
        let args = delete_args(
            Cli::try_parse_from([
                "fractal",
                "delete",
                "--type",
                "CLAS",
                "--name",
                "ZCL_X",
                "--force",
                "--dry-run",
                "--transport",
                "AB1K900575",
            ])
            .unwrap(),
        );

        assert!(args.force);
        assert!(args.dry_run);
        assert_eq!(args.transport.as_deref(), Some("AB1K900575"));
    }

    #[test]
    fn a_dry_run_never_claims_the_object_was_deleted() {
        let output = map_deletion_preview(
            "development".to_owned(),
            AdtObjectDeletionPreview {
                identity: identity(),
                transport: None,
                direct_usages: vec!["ZCL_CALLER".to_owned()],
                staged_by_another: None,
                would_delete: false,
            },
        );

        let json = serde_json::to_value(&output).unwrap();
        assert_eq!(json["status"], "dry_run_would_refuse");
        assert_eq!(json["dry_run"], true);
        assert_eq!(json["deleted"], false);
        assert_eq!(json["direct_usages"][0], "ZCL_CALLER");

        let readable = render_object_delete_readable(&output);
        assert!(readable.contains("a real delete would be refused"));
        assert!(readable.contains("- ZCL_CALLER"));
    }

    #[test]
    fn a_completed_delete_reports_verified_and_whether_it_was_forced() {
        let output = map_deletion_result(
            "development".to_owned(),
            AdtObjectDeletionResult {
                journal_entry_incomplete: None,
                identity: identity(),
                transport: Some("AB1K900575".to_owned()),
                direct_usages: vec!["ZCL_CALLER".to_owned()],
                forced: true,
                name_still_locked: false,
            },
        );

        let json = serde_json::to_value(&output).unwrap();
        assert_eq!(json["status"], "deleted_verified");
        assert_eq!(json["deleted"], true);
        assert_eq!(json["forced"], true);

        let readable = render_object_delete_readable(&output);
        assert!(readable.contains("status: deleted and verified gone"));
        assert!(readable.contains("forced: references were overridden"));
    }
}
