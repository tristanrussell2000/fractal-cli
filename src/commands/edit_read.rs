use std::fmt::Write as _;

use serde::Serialize;

use super::edit_object_identity::EditObjectIdentityOutput;
use crate::{
    cli::EditSourceReadArgs,
    commands::connect,
    output::{OutputFormat, print_json, print_raw},
    reported::Reported,
};
use fractal::sap::class_include::{ClassInclude, behavior_pool_note};
use fractal::sap::editable_source::{
    AdtSourceReadResult, EditableAdtObjectType, read_adt_include_source_for_edit,
    read_adt_source_for_edit,
};
use fractal::suggested_command;

#[derive(Debug, Serialize)]
pub struct EditSourceReadOutput {
    ok: bool,
    profile: String,
    #[serde(flatten)]
    object: EditObjectIdentityOutput,
    requested_version: String,
    bytes: usize,
    sha256: String,
    /// Something about this source an agent would not expect.
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<String>,
    source: String,
}

pub async fn edit_source_read(
    explicit_profile: Option<&str>,
    args: &EditSourceReadArgs,
) -> Result<EditSourceReadOutput, Reported> {
    let object_type = EditableAdtObjectType::parse(&args.object_type)?;
    let version = args.version.into();
    let (profile_name, _profile, client) = connect(explicit_profile).await?;
    let result = match args.include {
        Some(include) => {
            read_adt_include_source_for_edit(
                &client,
                object_type,
                &args.name,
                include.into(),
                version,
            )
            .await?
        }
        None => read_adt_source_for_edit(&client, object_type, &args.name, version).await?,
    };

    Ok(map_edit_source_read_result(profile_name, result))
}

pub fn print_edit_source_read(result: &EditSourceReadOutput, output: OutputFormat) {
    if matches!(output, OutputFormat::Json) {
        print_json(result);
        return;
    }

    if matches!(output, OutputFormat::Raw) {
        print_raw(&result.source, result.note.as_deref());
        return;
    }

    out!("{}", render_edit_source_readable(result));
}

fn map_edit_source_read_result(
    profile: String,
    result: AdtSourceReadResult,
) -> EditSourceReadOutput {
    let note = behavior_pool_note(
        result.identity.include,
        &result.snapshot.source,
        &suggested_command::edit_read(
            result.identity.object_type.as_str(),
            &result.identity.name,
            Some(ClassInclude::Implementations.as_str()),
            result.requested_version.as_str(),
        ),
    );
    EditSourceReadOutput {
        ok: true,
        profile,
        object: result.identity.into(),
        requested_version: result.requested_version.as_str().to_owned(),
        bytes: result.snapshot.bytes,
        sha256: result.snapshot.sha256,
        note,
        source: result.snapshot.source,
    }
}

fn render_edit_source_readable(result: &EditSourceReadOutput) -> String {
    let mut output = String::new();
    let _ = writeln!(output, "profile: {}", result.profile);
    let _ = writeln!(
        output,
        "object: {} {}",
        result.object.object_type, result.object.name
    );
    if let Some(include) = &result.object.include {
        let _ = writeln!(output, "include: {include}");
    }
    let _ = writeln!(output, "requested version: {}", result.requested_version);
    let _ = writeln!(output, "object uri: {}", result.object.object_uri);
    // `edit read` only ever handles source-based objects, so this is always
    // present here; the field is optional for the sake of the ones that have
    // no source at all.
    let _ = writeln!(
        output,
        "source uri: {}",
        result.object.source_uri.as_deref().unwrap_or_default()
    );
    let _ = writeln!(output, "bytes: {}", result.bytes);
    let _ = writeln!(output, "sha256: {}", result.sha256);
    if let Some(note) = &result.note {
        let _ = writeln!(output, "note: {note}");
    }
    output.push_str("\nsource:\n");
    output.push_str(&result.source);
    output
}

#[cfg(test)]
mod tests {
    use clap::Parser;
    use fractal::sap::adt_version::AdtVersion;

    use super::*;
    use crate::cli::{Cli, Command, EditCommand, VersionArg};
    use fractal::sap::editable_source::{AdtSourceSnapshot, EditableAdtSourceIdentity};
    use fractal::source_change::LineEnding;

    fn read_args(cli: Cli) -> EditSourceReadArgs {
        let Command::Edit {
            command: EditCommand::Read(args),
        } = cli.command
        else {
            panic!("expected edit read command");
        };
        args
    }

    #[test]
    fn parses_edit_read_with_inactive_as_the_default_version() {
        let args = read_args(
            Cli::try_parse_from([
                "fractal",
                "edit",
                "read",
                "--type",
                "clas",
                "--name",
                "ZCL_EXAMPLE",
            ])
            .unwrap(),
        );

        assert_eq!(args.object_type, "clas");
        assert_eq!(args.name, "ZCL_EXAMPLE");
        assert_eq!(args.version, VersionArg::Inactive);
    }

    #[test]
    fn parses_an_explicit_inactive_version() {
        let args = read_args(
            Cli::try_parse_from([
                "fractal",
                "edit",
                "read",
                "--type",
                "DDLS",
                "--name",
                "/ACME/EXAMPLE",
                "--version",
                "inactive",
            ])
            .unwrap(),
        );

        assert_eq!(args.version, VersionArg::Inactive);
    }

    #[test]
    fn parses_a_class_include() {
        let args = read_args(
            Cli::try_parse_from([
                "fractal",
                "edit",
                "read",
                "--type",
                "CLAS",
                "--name",
                "ZCL_EXAMPLE",
                "--include",
                "implementations",
            ])
            .unwrap(),
        );

        assert_eq!(
            args.include,
            Some(crate::cli::ClassIncludeArg::Implementations)
        );
    }

    #[test]
    fn rejects_an_unknown_source_version_during_cli_parsing() {
        assert!(
            Cli::try_parse_from([
                "fractal",
                "edit",
                "read",
                "--type",
                "CLAS",
                "--name",
                "ZCL_EXAMPLE",
                "--version",
                "latest",
            ])
            .is_err()
        );
    }

    #[test]
    fn maps_json_fields_and_preserves_source_in_readable_output() {
        let source = "CLASS zcl_example DEFINITION.\nENDCLASS.";
        let result = map_edit_source_read_result(
            "development".to_owned(),
            AdtSourceReadResult {
                identity: EditableAdtSourceIdentity {
                    object_type: EditableAdtObjectType::Class,
                    name: "ZCL_EXAMPLE".to_owned(),
                    object_uri: "/sap/bc/adt/oo/classes/zcl_example".to_owned(),
                    source_uri: "/sap/bc/adt/oo/classes/zcl_example/source/main".to_owned(),
                    include: Some(fractal::sap::class_include::ClassInclude::Main),
                },
                requested_version: AdtVersion::Active,
                line_ending: LineEnding::Lf,
                snapshot: AdtSourceSnapshot::from_parts(
                    source.to_owned(),
                    "a".repeat(64),
                    source.len(),
                ),
            },
        );

        let json = serde_json::to_value(&result).unwrap();
        assert_eq!(json["object_type"], "CLAS");
        assert_eq!(json["requested_version"], "active");
        assert_eq!(json["bytes"], source.len());
        assert_eq!(json["sha256"], "a".repeat(64));
        assert_eq!(json["source"], source);

        let rendered = render_edit_source_readable(&result);
        assert!(rendered.contains("object: CLAS ZCL_EXAMPLE"));
        assert!(rendered.contains("requested version: active"));
        assert!(rendered.contains("sha256: "));
        assert!(rendered.ends_with(source));
        assert!(json.get("note").is_none());
    }
}
