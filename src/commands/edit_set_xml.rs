use std::fmt::Write as _;

use serde::Serialize;

use super::{
    connect,
    edit_activate::{ActivationOutput, Written, activate_written, render_activation_readable},
    edit_lock_warning::still_locked_warning,
    edit_object_identity::EditObjectIdentityOutput,
    edit_set::resolve_replacement_source,
    staged_edit_policy,
};
use crate::{
    cli::EditXmlSetArgs,
    output::{OutputFormat, print_json},
    reported::Reported,
};
use fractal::sap::metadata_object::{
    MetadataAdtObjectType, MetadataObjectWriteRequest, write_metadata_object,
};
use fractal::source_change::source_sha256;

#[derive(Debug, Serialize)]
pub struct EditXmlSetOutput {
    ok: bool,
    profile: String,
    status: String,
    #[serde(flatten)]
    object: EditObjectIdentityOutput,
    #[serde(skip_serializing_if = "Option::is_none")]
    transport: Option<String>,
    /// Whether the stored document actually differs from the one before.
    changed: bool,
    stored_bytes: usize,
    /// SHA-256 of what SAP holds now: the value to pass as
    /// `--expected-sha256` on the next write to this object.
    stored_sha256: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    warning: Option<String>,
    /// With `--activate`: the activation that followed the write.
    #[serde(skip_serializing_if = "Option::is_none")]
    activation: Option<ActivationOutput>,
}

/// # Errors
///
/// Returns [`Reported`] when the type is not a metadata type, the document
/// cannot be read, or SAP rejects the write or the read-back.
pub async fn edit_xml_set(
    explicit_profile: Option<&str>,
    args: &EditXmlSetArgs,
) -> Result<EditXmlSetOutput, Reported> {
    // Only this family is XML-edited; a source-based type would silently
    // replace an object's metadata rather than its code.
    let object_type = MetadataAdtObjectType::parse(&args.object_type)?;
    let xml = {
        let stdin = std::io::stdin();
        let mut stdin = stdin.lock();
        resolve_replacement_source(&args.xml_file, &mut stdin)?
    };
    let (profile_name, profile, mut client) = connect(explicit_profile).await?;

    let result = write_metadata_object(
        &mut client,
        &profile.edit_policy(),
        &MetadataObjectWriteRequest {
            object_type,
            name: &args.name,
            xml: &xml,
            transport: args.transport.as_deref(),
            expected_sha256: args.expected_sha256.as_deref(),
            staged_edits: &staged_edit_policy(args.force, &profile.username),
        },
    )
    .await?;

    // A write SAP accepted that changed nothing is reported, not hidden: it is
    // the shape a silent no-op takes, and the caller would otherwise believe
    // their edit landed.
    // Both caveats can apply at once, so they are joined rather than one
    // silently hiding the other.
    let warning = [
        still_locked_warning(result.still_locked),
        (!result.changed).then(|| {
            "SAP accepted the write but the stored document is unchanged. Check that the XML you sent differs from what was there, and that the fields you set are ones SAP stores."
                .to_owned()
        }),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();
    let warning = (!warning.is_empty()).then(|| warning.join(" "));

    let mut output = EditXmlSetOutput {
        ok: true,
        profile: profile_name,
        status: if result.changed {
            "written".to_owned()
        } else {
            "unchanged".to_owned()
        },
        object: result.identity.into(),
        transport: result.transport,
        changed: result.changed,
        stored_bytes: result.stored_xml.len(),
        stored_sha256: source_sha256(&result.stored_xml),
        warning,
        activation: None,
    };
    if args.activate {
        let written = Written {
            object_type: &args.object_type,
            name: &args.name,
            transport: &args.transport,
            stored_sha256: &output.stored_sha256,
        };
        let activation = activate_written(&mut client, &output.profile, &profile, written).await?;
        output.status.clone_from(&activation.status);
        output.activation = Some(activation);
    }
    Ok(output)
}

pub fn print_edit_xml_set(result: &EditXmlSetOutput, output: OutputFormat) {
    if matches!(output, OutputFormat::Json) {
        print_json(result);
        return;
    }
    let mut readable = String::new();
    let _ = writeln!(readable, "profile: {}", result.profile);
    let _ = writeln!(
        readable,
        "object: {} {}",
        result.object.object_type, result.object.name
    );
    if let Some(transport) = &result.transport {
        let _ = writeln!(readable, "transport: {transport}");
    }
    if result.activation.is_some() {
        let _ = writeln!(readable, "status: written, then activated");
    } else {
        let _ = writeln!(readable, "status: {}", result.status);
    }
    let _ = writeln!(readable, "stored bytes: {}", result.stored_bytes);
    let _ = writeln!(readable, "stored sha256: {}", result.stored_sha256);
    if let Some(warning) = &result.warning {
        let _ = writeln!(readable, "warning: {warning}");
    }
    if let Some(activation) = &result.activation {
        let _ = write!(readable, "\n{}", render_activation_readable(activation));
    }
    out!("{readable}");
}
