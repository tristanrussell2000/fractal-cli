use std::fmt::Write as _;

use serde::Serialize;

use super::{
    connect, connect_as,
    dry_run::{ToWrite, announce},
    edit_set::resolve_replacement_source,
};
use crate::{
    cli::{BindingCallArgs, BindingGetArgs, BindingPublishArgs, BindingShowArgs, CallMethodArg},
    output::{OutputFormat, print_json},
    reported::Reported,
};
use fractal::sap::service_binding::{
    BindingService, CallMethod, IfMatch, PublishOperation, PublishRequest, PublishResult,
    PublishStatus, SapPublishMessage, ServiceCall, ServiceDetails, call_service, get_from_service,
    publish_service_binding, resolve_service, show_service_binding,
};

#[derive(Debug, Serialize)]
pub struct EntitySetOutput {
    name: String,
    is_root: bool,
}

#[derive(Debug, Serialize)]
pub struct ServiceOutput {
    service_name: String,
    service_version: String,
    service_definition: String,
    published: bool,
    service_url: Option<String>,
    annotation_url: Option<String>,
    entity_sets: Vec<EntitySetOutput>,
}

impl ServiceOutput {
    fn new(service: BindingService, details: ServiceDetails) -> Self {
        Self {
            service_name: service.service_name,
            service_version: service.service_version,
            service_definition: service.service_definition,
            published: details.published,
            service_url: details.service_url,
            annotation_url: details.annotation_url,
            entity_sets: details
                .entity_sets
                .into_iter()
                .map(|set| EntitySetOutput {
                    name: set.name,
                    is_root: set.is_root,
                })
                .collect(),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct BindingShowOutput {
    ok: bool,
    profile: String,
    name: String,
    object_uri: String,
    odata_version: &'static str,
    /// The binding document's own flag. It can disagree with the registration
    /// reported per service, which is the one that holds.
    binding_published_flag: Option<bool>,
    services: Vec<ServiceOutput>,
}

pub async fn binding_show(
    explicit_profile: Option<&str>,
    args: &BindingShowArgs,
) -> Result<BindingShowOutput, Reported> {
    let (profile_name, _profile, client) = connect(explicit_profile).await?;
    let result = show_service_binding(&client, &args.name).await?;

    Ok(BindingShowOutput {
        ok: true,
        profile: profile_name,
        name: result.name,
        object_uri: result.object_uri,
        odata_version: result.protocol.as_str(),
        binding_published_flag: result.binding_published_flag,
        services: result
            .services
            .into_iter()
            .map(|state| ServiceOutput::new(state.service, state.details))
            .collect(),
    })
}

pub fn print_binding_show(result: &BindingShowOutput, output: OutputFormat) {
    if matches!(output, OutputFormat::Json) {
        print_json(result);
        return;
    }

    let mut text = format!("{} (OData {})\n", result.name, result.odata_version);
    for service in &result.services {
        write_service(&mut text, service);
    }
    let registered = result.services.iter().any(|service| service.published);
    if let Some(flag) = result.binding_published_flag
        && flag != registered
    {
        let _ = writeln!(
            text,
            "\nNote: the binding's own flag says published={flag}, which disagrees with the registration above."
        );
    }
    out!("{text}");
}

fn write_service(text: &mut String, service: &ServiceOutput) {
    let _ = writeln!(
        text,
        "  {} {} from {}: {}",
        service.service_name,
        service.service_version,
        service.service_definition,
        if service.published {
            "published"
        } else {
            "not published"
        }
    );
    if let Some(url) = &service.service_url {
        let _ = writeln!(text, "    url: {url}");
    }
    if !service.entity_sets.is_empty() {
        let sets: Vec<String> = service
            .entity_sets
            .iter()
            .map(|set| {
                if set.is_root {
                    format!("{} (root)", set.name)
                } else {
                    set.name.clone()
                }
            })
            .collect();
        let _ = writeln!(text, "    entity sets: {}", sets.join(", "));
    }
}

#[derive(Debug, Serialize)]
pub struct SapMessageOutput {
    severity: String,
    short_text: String,
    long_text: Option<String>,
}

impl From<SapPublishMessage> for SapMessageOutput {
    fn from(message: SapPublishMessage) -> Self {
        Self {
            severity: message.severity,
            short_text: message.short_text,
            long_text: message.long_text,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct BindingPublishOutput {
    ok: bool,
    profile: String,
    operation: &'static str,
    /// `published_verified` / `unpublished_verified`, `already_published` /
    /// `already_unpublished`, or `dry_run`.
    status: String,
    /// Whether anything was sent to SAP.
    sent: bool,
    dry_run: bool,
    name: String,
    object_uri: String,
    odata_version: &'static str,
    request_path: String,
    sap_message: Option<SapMessageOutput>,
    service: ServiceOutput,
}

pub async fn binding_publish(
    explicit_profile: Option<&str>,
    args: &BindingPublishArgs,
    operation: PublishOperation,
) -> Result<BindingPublishOutput, Reported> {
    let (profile_name, profile, mut client) = connect(explicit_profile).await?;
    let request = PublishRequest {
        operation,
        name: args.name.clone(),
        service_version: args.service_version.clone(),
        dry_run: args.dry_run,
    };
    let result = publish_service_binding(&mut client, &profile.edit_policy(), &request).await?;
    Ok(map_publish_result(profile_name, result))
}

fn map_publish_result(profile: String, result: PublishResult) -> BindingPublishOutput {
    let state = match result.operation {
        PublishOperation::Publish => "published",
        PublishOperation::Unpublish => "unpublished",
    };
    let status = match result.status {
        PublishStatus::Verified => format!("{state}_verified"),
        PublishStatus::AlreadyDone => format!("already_{state}"),
        PublishStatus::WouldSend => "dry_run".to_owned(),
    };
    BindingPublishOutput {
        ok: true,
        profile,
        operation: result.operation.as_str(),
        status,
        sent: result.status == PublishStatus::Verified,
        dry_run: result.status == PublishStatus::WouldSend,
        name: result.name,
        object_uri: result.object_uri,
        odata_version: result.protocol.as_str(),
        request_path: result.request_path,
        sap_message: result.sap_message.map(Into::into),
        service: ServiceOutput::new(result.service, result.details_after),
    }
}

pub fn print_binding_publish(result: &BindingPublishOutput, output: OutputFormat) {
    announce(result.dry_run, ToWrite::DropDryRun);
    if matches!(output, OutputFormat::Json) {
        print_json(result);
        return;
    }

    let mut text = match result.status.as_str() {
        "dry_run" => format!(
            "Dry run: would {} {} via POST {}\n",
            result.operation, result.name, result.request_path
        ),
        status if status.starts_with("already_") => format!(
            "{} is {}; nothing was sent.\n",
            result.name,
            status.trim_start_matches("already_")
        ),
        _ => format!(
            "{} {} (OData {}), confirmed by reading it back.\n",
            result.name,
            if result.operation == "publish" {
                "published"
            } else {
                "unpublished"
            },
            result.odata_version
        ),
    };
    if let Some(message) = &result.sap_message {
        let _ = writeln!(text, "SAP: {}", message.short_text);
    }
    write_service(&mut text, &result.service);
    out!("{text}");
}

#[derive(Debug, Serialize)]
pub struct BindingGetOutput {
    ok: bool,
    profile: String,
    /// The profile whose user the request went out as, with `--as`.
    #[serde(skip_serializing_if = "Option::is_none")]
    as_profile: Option<String>,
    name: String,
    odata_version: &'static str,
    service_version: String,
    /// The path that was read: the registered service root plus the caller's.
    url: String,
    status: u16,
    content_type: Option<String>,
    /// Parsed when the service answered JSON; the text as sent otherwise
    /// (`$metadata`, Atom).
    body: serde_json::Value,
    #[serde(skip)]
    raw_body: String,
}

/// A JSON body parsed, anything else as its text.
fn body_value(content_type: Option<&str>, body: &str) -> serde_json::Value {
    if content_type.is_some_and(|content_type| content_type.contains("json")) {
        serde_json::from_str(body).unwrap_or_else(|_| serde_json::Value::String(body.to_owned()))
    } else {
        serde_json::Value::String(body.to_owned())
    }
}

pub async fn binding_get(
    explicit_profile: Option<&str>,
    args: &BindingGetArgs,
) -> Result<BindingGetOutput, Reported> {
    let (profile_name, profile, client) = connect(explicit_profile).await?;
    let target = resolve_service(&client, &args.name, args.service_version.as_deref()).await?;
    let result = match &args.as_profile {
        Some(other) => {
            let caller = connect_as(other, &profile).await?;
            get_from_service(&caller, &target, &args.path).await?
        }
        None => get_from_service(&client, &target, &args.path).await?,
    };
    Ok(BindingGetOutput {
        ok: true,
        profile: profile_name,
        as_profile: args.as_profile.clone(),
        name: target.name,
        odata_version: target.protocol.as_str(),
        service_version: target.service.service_version,
        url: result.url,
        status: result.status,
        body: body_value(result.content_type.as_deref(), &result.body),
        content_type: result.content_type,
        raw_body: result.body,
    })
}

#[derive(Debug, Serialize)]
pub struct BindingCallOutput {
    ok: bool,
    profile: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    as_profile: Option<String>,
    name: String,
    odata_version: &'static str,
    service_version: String,
    method: &'static str,
    url: String,
    /// The If-Match sent: the ETag read before the write, or --if-match.
    #[serde(skip_serializing_if = "Option::is_none")]
    if_match: Option<String>,
    status: u16,
    content_type: Option<String>,
    /// The entity's ETag after the write, for the next one.
    #[serde(skip_serializing_if = "Option::is_none")]
    etag: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    location: Option<String>,
    /// The service's `sap-messages`: messages the write succeeded with.
    #[serde(skip_serializing_if = "Option::is_none")]
    sap_messages: Option<serde_json::Value>,
    body: serde_json::Value,
    #[serde(skip)]
    raw_body: String,
}

pub async fn binding_call(
    explicit_profile: Option<&str>,
    args: &BindingCallArgs,
) -> Result<BindingCallOutput, Reported> {
    let body = match (&args.body, &args.body_file) {
        (Some(body), _) => Some(body.clone()),
        (None, Some(file)) => {
            let stdin = std::io::stdin();
            let mut stdin = stdin.lock();
            Some(resolve_replacement_source(file, &mut stdin)?)
        }
        (None, None) => None,
    };
    let method = match args.method {
        CallMethodArg::Post => CallMethod::Post,
        CallMethodArg::Put => CallMethod::Put,
        CallMethodArg::Patch => CallMethod::Patch,
        CallMethodArg::Merge => CallMethod::Merge,
        CallMethodArg::Delete => CallMethod::Delete,
    };
    let (profile_name, profile, mut client) = connect(explicit_profile).await?;
    let target = resolve_service(&client, &args.name, args.service_version.as_deref()).await?;
    let call = ServiceCall {
        method,
        path: &args.path,
        body: body.as_deref(),
        content_type: &args.content_type,
        if_match: args.if_match.clone().map_or(IfMatch::Read, IfMatch::Value),
    };
    let result = match &args.as_profile {
        Some(other) => {
            let mut caller = connect_as(other, &profile).await?;
            call_service(&mut caller, &target, &call).await?
        }
        None => call_service(&mut client, &target, &call).await?,
    };
    let response = result.response;
    Ok(BindingCallOutput {
        ok: true,
        profile: profile_name,
        as_profile: args.as_profile.clone(),
        name: target.name,
        odata_version: target.protocol.as_str(),
        service_version: target.service.service_version,
        method: method.as_str(),
        url: result.url,
        if_match: result.if_match,
        status: response.status,
        etag: response.etag,
        location: response.location,
        sap_messages: response
            .sap_messages
            .map(|messages| body_value(Some("json"), &messages)),
        body: body_value(response.content_type.as_deref(), &response.body),
        content_type: response.content_type,
        raw_body: response.body,
    })
}

pub fn print_binding_call(result: &BindingCallOutput, output: OutputFormat) {
    if matches!(output, OutputFormat::Json) {
        print_json(result);
        return;
    }
    let mut text = format!("{} {} -> {}\n", result.method, result.url, result.status);
    if let Some(etag) = &result.etag {
        let _ = writeln!(text, "etag: {etag}");
    }
    if let Some(location) = &result.location {
        let _ = writeln!(text, "location: {location}");
    }
    if let Some(messages) = &result.sap_messages {
        let _ = writeln!(text, "sap-messages: {messages}");
    }
    if !result.raw_body.is_empty() {
        let _ = writeln!(text, "{}", result.raw_body);
    }
    out!("{text}");
}

pub fn print_binding_get(result: &BindingGetOutput, output: OutputFormat) {
    if matches!(output, OutputFormat::Json) {
        print_json(result);
        return;
    }
    outln!("{}", result.raw_body);
}
