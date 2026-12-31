use std::fmt::Write as _;

use serde::Serialize;

use super::{
    connect, edit_lock_warning::still_locked_warning,
    edit_object_identity::EditObjectIdentityOutput,
};
use crate::{
    cli::EditObjectCreateArgs,
    output::{OutputFormat, print_json},
    reported::Reported,
};
use fractal::reportable_error::{Report, ReportableError};
use fractal::sap::{
    editable_source::EditableAdtObjectType,
    function_group_lifecycle::{
        GroupCreated, GroupCreation, PartCreation, create_function_group, create_function_part,
    },
    metadata_object::{
        MetadataObjectCreationRequest, ServiceBindingSpec, ServiceBindingType,
        create_metadata_object,
    },
    object_creation::{AdtObjectCreationRequest, AdtObjectCreationResult, create_adt_object},
    object_family::AdtObjectFamily,
    repository_kind::RepositoryKind,
};
use fractal::suggested_command::{self, writes};

// Same reasoning as the other edit outputs: `created`, `activated`, and
// `wrote_source` are separately meaningful in the emitted JSON, and saying
// "created but neither written nor activated" is the point of this command.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Serialize)]
pub struct EditObjectCreateOutput {
    ok: bool,
    profile: String,
    status: String,
    created: bool,
    /// False except for a function group, which SAP creates active.
    activated: bool,
    /// Always false: source is written separately by `fractal edit set`.
    wrote_source: bool,
    #[serde(flatten)]
    object: EditObjectIdentityOutput,
    package: String,
    description: String,
    transport: Option<String>,
    next_step: String,
    /// The function group whose main program was activated so that it lists
    /// a new include. The include itself is still inactive.
    #[serde(skip_serializing_if = "Option::is_none")]
    main_program_activated: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    warning: Option<String>,
}

/// # Errors
///
/// Returns [`Reported`] when the type is unknown, validation fails, or SAP
/// rejects the creation request.
pub async fn edit_object_create(
    explicit_profile: Option<&str>,
    args: &EditObjectCreateArgs,
) -> Result<EditObjectCreateOutput, Reported> {
    // Resolved before connecting: an unknown type is not worth a round trip,
    // and the two families validate their names differently.
    if RepositoryKind::parse(&args.object_type).is_ok_and(|kind| kind == RepositoryKind::Fugr) {
        let package = args
            .package
            .clone()
            .ok_or(CreateArgumentsError::GroupOfGroup)?;
        let (profile_name, profile, mut client) = connect(explicit_profile).await?;
        let created = create_function_group(
            &mut client,
            &profile.edit_policy(),
            &GroupCreation {
                name: args.name.clone(),
                package,
                description: args.description.clone(),
                transport: args.transport.clone(),
            },
        )
        .await?;
        return Ok(map_group_creation(profile_name, created));
    }
    let object_type = AdtObjectFamily::parse(&args.object_type)?;
    let function_part = matches!(
        object_type,
        AdtObjectFamily::Source(
            EditableAdtObjectType::FunctionModule | EditableAdtObjectType::Include
        )
    );
    if args.group.is_some() && !function_part {
        return Err(CreateArgumentsError::GroupNotTaken.into());
    }
    let (profile_name, profile, mut client) = connect(explicit_profile).await?;

    let result = match object_type {
        AdtObjectFamily::Source(object_type) if function_part => {
            let created = create_function_part(
                &mut client,
                &profile.edit_policy(),
                &PartCreation {
                    object_type,
                    name: args.name.clone(),
                    group: args.group.clone(),
                    package: args.package.clone(),
                    description: args.description.clone(),
                    transport: args.transport.clone(),
                },
            )
            .await?;
            let mut output = map_object_creation_result(profile_name, created.result);
            output.main_program_activated = created.main_program_activated;
            return Ok(output);
        }
        AdtObjectFamily::Source(object_type) => {
            let package = package(args)?;
            create_adt_object(
                &mut client,
                &profile.edit_policy(),
                &AdtObjectCreationRequest {
                    object_type,
                    name: args.name.clone(),
                    package,
                    description: args.description.clone(),
                    transport: args.transport.clone(),
                },
            )
            .await?
        }
        AdtObjectFamily::Metadata(object_type) => {
            let binding = binding_spec(args)?;
            let package = package(args)?;
            create_metadata_object(
                &mut client,
                &profile.edit_policy(),
                &MetadataObjectCreationRequest {
                    object_type,
                    name: args.name.clone(),
                    package,
                    description: args.description.clone(),
                    transport: args.transport.clone(),
                    binding,
                },
            )
            .await?
        }
    };
    Ok(map_object_creation_result(profile_name, result))
}

fn package(args: &EditObjectCreateArgs) -> Result<String, Reported> {
    args.package
        .clone()
        .ok_or_else(|| CreateArgumentsError::GroupNotTaken.into())
}

/// `--group` given where it does not apply.
#[derive(Debug, thiserror::Error)]
enum CreateArgumentsError {
    #[error("only a function module or an include is created in a function group")]
    GroupNotTaken,
    #[error("a function group is created in a package, not in a group")]
    GroupOfGroup,
}

impl ReportableError for CreateArgumentsError {
    fn report(&self) -> Report {
        match self {
            Self::GroupNotTaken => Report::new("group_not_taken")
                .with_hint("Pass --package instead of --group: only FUNC and INCL are created in a function group."),
            Self::GroupOfGroup => Report::new("group_not_taken")
                .with_hint("Pass --package: a function group is created in a package."),
        }
    }
}

fn map_group_creation(profile: String, created: GroupCreated) -> EditObjectCreateOutput {
    EditObjectCreateOutput {
        ok: true,
        profile,
        status: "created_active".to_owned(),
        created: true,
        activated: true,
        wrote_source: false,
        next_step: writes::edit_create_in_group(
            "FUNC",
            None,
            &created.name,
            None,
            created.transport.is_some(),
        ),
        object: EditObjectIdentityOutput {
            object_type: "FUGR".to_owned(),
            name: created.name,
            object_uri: created.object_uri,
            source_uri: None,
            include: None,
        },
        package: created.package,
        description: created.description,
        transport: created.transport,
        main_program_activated: None,
        warning: None,
    }
}

/// Reads the two arguments only a service binding uses.
///
/// Both or neither: a binding needs the pair, and any other type accepts
/// neither, so a half-supplied pair is refused here rather than producing a
/// payload SAP would reject with an unexplained 500.
fn binding_spec(args: &EditObjectCreateArgs) -> Result<Option<ServiceBindingSpec>, Reported> {
    match (
        args.service_definition.as_deref(),
        args.binding_type.as_deref(),
    ) {
        (None, None) => Ok(None),
        (Some(service_definition), Some(binding_type)) => Ok(Some(ServiceBindingSpec {
            service_definition: service_definition.to_owned(),
            binding_type: ServiceBindingType::parse(binding_type)?,
        })),
        (Some(_), None) => Err(IncompleteBindingError::MissingBindingType.into()),
        (None, Some(_)) => Err(IncompleteBindingError::MissingServiceDefinition.into()),
    }
}

/// One of the binding arguments was given without the other.
#[derive(Debug, thiserror::Error)]
enum IncompleteBindingError {
    #[error("--service-definition needs --binding-type as well")]
    MissingBindingType,
    #[error("--binding-type needs --service-definition as well")]
    MissingServiceDefinition,
}

impl ReportableError for IncompleteBindingError {
    fn report(&self) -> Report {
        Report::new("incomplete_binding_arguments").with_hint("A service binding needs both: which service definition to expose, and over which protocol.")
    }
}

pub fn print_edit_object_create(result: &EditObjectCreateOutput, output: OutputFormat) {
    if matches!(output, OutputFormat::Json) {
        print_json(result);
        return;
    }
    out!("{}", render_object_create_readable(result));
}

fn map_object_creation_result(
    profile: String,
    result: AdtObjectCreationResult,
) -> EditObjectCreateOutput {
    // An object with no source cannot be filled by `edit set`; its XML is the
    // object, so the next step is to read that XML and see what needs filling.
    let next_step = result.identity.source_uri.as_ref().map_or_else(
        || suggested_command::object_xml(&result.identity.object_uri),
        |_| {
            writes::edit_set(
                result.identity.object_type.as_str(),
                &result.identity.name,
                None,
            )
        },
    );
    EditObjectCreateOutput {
        ok: true,
        profile,
        status: "created_inactive".to_owned(),
        created: true,
        activated: false,
        wrote_source: false,
        object: result.identity.into(),
        package: result.package,
        description: result.description,
        transport: result.transport,
        next_step,
        main_program_activated: None,
        warning: still_locked_warning(result.still_locked),
    }
}

fn render_object_create_readable(result: &EditObjectCreateOutput) -> String {
    let mut output = String::new();
    let _ = writeln!(output, "profile: {}", result.profile);
    let _ = writeln!(
        output,
        "object: {} {}",
        result.object.object_type, result.object.name
    );
    let _ = writeln!(output, "package: {}", result.package);
    let _ = writeln!(output, "description: {}", result.description);
    if let Some(transport) = &result.transport {
        let _ = writeln!(output, "transport: {transport}");
    }
    if result.activated {
        let _ = writeln!(output, "status: created, active");
    } else {
        let _ = writeln!(output, "status: created, inactive, no source written");
    }
    if let Some(group) = &result.main_program_activated {
        let _ = writeln!(
            output,
            "group: {group}'s main program activated, so it includes the new include"
        );
    }
    if let Some(warning) = &result.warning {
        let _ = writeln!(output, "warning: {warning}");
    }
    let _ = writeln!(output, "next: {}", result.next_step);
    output
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;
    use crate::cli::{Cli, Command, EditCommand};
    use fractal::sap::editable_source::{EditableAdtObjectType, EditableAdtSourceIdentity};

    fn create_args(cli: Cli) -> EditObjectCreateArgs {
        let Command::Edit {
            command: EditCommand::Create(args),
        } = cli.command
        else {
            panic!("expected edit create command");
        };
        args
    }

    #[test]
    fn parses_the_create_arguments() {
        let args = create_args(
            Cli::try_parse_from([
                "fractal",
                "edit",
                "create",
                "--type",
                "PROG",
                "--name",
                "ZSAMPLE",
                "--package",
                "ZPKG",
                "--description",
                "Sample report",
                "--transport",
                "AB1K900575",
            ])
            .unwrap(),
        );

        assert_eq!(args.object_type, "PROG");
        assert_eq!(args.name, "ZSAMPLE");
        assert_eq!(args.package.as_deref(), Some("ZPKG"));
        assert_eq!(args.description, "Sample report");
        assert_eq!(args.transport.as_deref(), Some("AB1K900575"));
    }

    #[test]
    fn requires_a_package_and_a_description() {
        for missing in [
            vec![
                "fractal",
                "edit",
                "create",
                "--type",
                "PROG",
                "--name",
                "ZSAMPLE",
                "--package",
                "ZPKG",
            ],
            vec![
                "fractal",
                "edit",
                "create",
                "--type",
                "PROG",
                "--name",
                "ZSAMPLE",
                "--description",
                "Sample report",
            ],
        ] {
            assert!(Cli::try_parse_from(missing).is_err());
        }
    }

    #[test]
    fn transport_is_optional_for_a_local_object() {
        let args = create_args(
            Cli::try_parse_from([
                "fractal",
                "edit",
                "create",
                "--type",
                "PROG",
                "--name",
                "ZSAMPLE",
                "--package",
                "$TMP",
                "--description",
                "Scratch report",
            ])
            .unwrap(),
        );

        assert_eq!(args.package.as_deref(), Some("$TMP"));
        assert_eq!(args.transport, None);
    }

    #[test]
    fn output_states_that_nothing_was_written_or_activated() {
        let output = map_object_creation_result(
            "development".to_owned(),
            AdtObjectCreationResult {
                identity: EditableAdtSourceIdentity {
                    object_type: EditableAdtObjectType::Program,
                    name: "ZSAMPLE".to_owned(),
                    object_uri: "/sap/bc/adt/programs/programs/zsample".to_owned(),
                    source_uri: "/sap/bc/adt/programs/programs/zsample/source/main".to_owned(),
                    include: None,
                }
                .into(),
                package: "ZPKG".to_owned(),
                description: "Sample report".to_owned(),
                transport: Some("AB1K900575".to_owned()),
                still_locked: false,
            },
        );

        let json = serde_json::to_value(&output).unwrap();
        assert_eq!(json["status"], "created_inactive");
        assert_eq!(json["created"], true);
        assert_eq!(json["activated"], false);
        assert_eq!(json["wrote_source"], false);
        assert_eq!(json["object_type"], "PROG");
        assert_eq!(json["package"], "ZPKG");
        assert_eq!(
            json["next_step"],
            "fractal edit set --type PROG --name ZSAMPLE --source-file <path>"
        );

        let readable = render_object_create_readable(&output);
        assert!(readable.contains("status: created, inactive, no source written"));
        assert!(readable.contains("next: fractal edit set"));
    }
}
