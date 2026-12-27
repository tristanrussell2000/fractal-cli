use std::fmt::Write as _;

use serde::Serialize;

use super::connect;
use crate::{
    cli::{
        CreateRequestTypeArg, RequestStatusArg, RequestTypeArg, TransportCreateArgs,
        TransportFindArgs, TransportListArgs, TransportShowArgs,
    },
    output::{OutputFormat, print_json},
    reported::Reported,
};
use fractal::sap::{
    transport::{
        CreatedTransportRequest, TransportObject, TransportRequestDetail, TransportTarget,
        create_transport_request, show_transport_request,
    },
    transport_search::{
        FoundRequest, RequestSearch, RequestType, StatusFilter, TableKey, read_table_keys,
        search_requests,
    },
};
use fractal::suggested_command::{self, writes};

#[derive(Debug, Serialize)]
pub struct TransportTaskOutput {
    number: String,
    #[serde(rename = "type")]
    task_type: String,
    status: String,
    owner: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct FoundObjectOutput {
    /// The request or task the entry is recorded in.
    recorded_in: String,
    program_id: String,
    object_type: String,
    name: String,
}

#[derive(Debug, Serialize)]
pub struct TransportRequestOutput {
    number: String,
    #[serde(rename = "type")]
    request_type: String,
    status: String,
    owner: String,
    changed_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    /// Absent for a local request, which can never be released onward.
    #[serde(skip_serializing_if = "Option::is_none")]
    target: Option<String>,
    tasks: Vec<TransportTaskOutput>,
    /// The entries that matched `--object`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    objects: Vec<FoundObjectOutput>,
}

#[derive(Debug, Serialize)]
pub struct TransportListOutput {
    ok: bool,
    profile: String,
    returned: usize,
    /// More requests match than `--limit` allowed.
    more: bool,
    requests: Vec<TransportRequestOutput>,
}

const fn request_type(arg: RequestTypeArg) -> RequestType {
    match arg {
        RequestTypeArg::Workbench => RequestType::Workbench,
        RequestTypeArg::Customizing => RequestType::Customizing,
        RequestTypeArg::Copies => RequestType::Copies,
    }
}

const fn status_filter(arg: RequestStatusArg) -> StatusFilter {
    match arg {
        RequestStatusArg::Modifiable => StatusFilter::Modifiable,
        RequestStatusArg::Released => StatusFilter::Released,
        RequestStatusArg::Any => StatusFilter::Any,
    }
}

/// # Errors
///
/// Returns [`Reported`] when the profile cannot be opened or the transport
/// tables cannot be read.
pub async fn transport_list(
    explicit_profile: Option<&str>,
    args: &TransportListArgs,
) -> Result<TransportListOutput, Reported> {
    let (profile_name, profile, mut client) = connect(explicit_profile).await?;
    let search = RequestSearch {
        owner: Some(args.user.clone().unwrap_or(profile.username)),
        object: None,
        text: None,
        request_type: args.request_type.map(request_type),
        status: status_filter(args.status),
        limit: args.limit,
    };
    let result = search_requests(&mut client, &search).await?;
    Ok(map_requests(profile_name, result.requests, result.more))
}

/// # Errors
///
/// Returns [`Reported`] for a malformed `--object`, or when the profile cannot
/// be opened or the transport tables cannot be read.
pub async fn transport_find(
    explicit_profile: Option<&str>,
    args: &TransportFindArgs,
) -> Result<TransportListOutput, Reported> {
    let (profile_name, _profile, mut client) = connect(explicit_profile).await?;
    let search = RequestSearch {
        owner: args.user.clone(),
        object: args.object.clone(),
        text: args.text.clone(),
        request_type: args.request_type.map(request_type),
        status: status_filter(args.status),
        limit: args.limit,
    };
    let result = search_requests(&mut client, &search).await?;
    Ok(map_requests(profile_name, result.requests, result.more))
}

fn map_requests(profile: String, requests: Vec<FoundRequest>, more: bool) -> TransportListOutput {
    TransportListOutput {
        ok: true,
        profile,
        returned: requests.len(),
        more,
        requests: requests.into_iter().map(map_request).collect(),
    }
}

#[derive(Debug, Serialize)]
pub struct TransportCreateOutput {
    ok: bool,
    profile: String,
    status: String,
    number: String,
    description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    package: Option<String>,
    /// The system this request transports to; absent means local.
    #[serde(skip_serializing_if = "Option::is_none")]
    target: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    warning: Option<String>,
    next_step: String,
}

/// # Errors
///
/// Returns [`Reported`] when the description is blank or SAP rejects the
/// creation request.
pub async fn transport_create(
    explicit_profile: Option<&str>,
    args: &TransportCreateArgs,
) -> Result<TransportCreateOutput, Reported> {
    let (profile_name, profile, mut client) = connect(explicit_profile).await?;
    // The new request is found by listing the profile user's own requests, so
    // creation is scoped to whoever is logged in.
    let owner = profile.username.to_uppercase();
    let request_type = match args.request_type {
        CreateRequestTypeArg::Workbench => RequestType::Workbench,
        CreateRequestTypeArg::Customizing => RequestType::Customizing,
    };
    let created = create_transport_request(
        &mut client,
        request_type,
        &args.description,
        args.package.as_deref(),
        &owner,
    )
    .await?;
    Ok(map_created_request(profile_name, created))
}

pub fn print_transport_create(result: &TransportCreateOutput, output: OutputFormat) {
    if matches!(output, OutputFormat::Json) {
        print_json(result);
        return;
    }
    let mut readable = String::new();
    let _ = writeln!(readable, "profile: {}", result.profile);
    let _ = writeln!(readable, "created: {}", result.number);
    let _ = writeln!(readable, "description: {}", result.description);
    if let Some(package) = &result.package {
        let _ = writeln!(readable, "package: {package}");
    }
    let _ = writeln!(
        readable,
        "target: {}",
        result.target.as_deref().unwrap_or("(none)")
    );
    if let Some(warning) = &result.warning {
        let _ = writeln!(readable, "warning: {warning}");
    }
    let _ = writeln!(readable, "next: {}", result.next_step);
    out!("{readable}");
}

fn map_created_request(profile: String, created: CreatedTransportRequest) -> TransportCreateOutput {
    // Nothing in this CLI records into a customizing request, so its next
    // step is to look at it.
    let next_step = match created.request_type {
        RequestType::Customizing => suggested_command::transport_show(&created.number),
        RequestType::Workbench | RequestType::Copies => {
            format!("{} ...", writes::edit_create_in_request(&created.number))
        }
    };
    // A local request is reported, not refused: it already exists, and it can
    // still hold objects. What it cannot do is ever be released, and nothing
    // else in the workflow would say so until the release failed.
    let warning = match (&created.target, created.request_type) {
        (TransportTarget::System(_), _) => None,
        (TransportTarget::Local, RequestType::Customizing) => Some(
            "SAP filed this request as local: it has no transport target and can never be released. \
             A customizing request takes its target from the client's transport settings."
                .to_owned(),
        ),
        (TransportTarget::Local, _) => Some(format!(
            "SAP filed this request as local: it has no transport target and can never be released. \
             It derives the target from the package's transport layer, so {} has a layer that does \
             not route on this system. Use a package whose layer does if this request needs to move.",
            created.package.as_deref().unwrap_or("that package")
        )),
        // Not the same claim: the request was created but never seen, so
        // whether it has a target is unknown rather than known to be absent.
        (TransportTarget::Unknown, _) => Some(format!(
            "The request was created but did not appear in your modifiable requests, so whether it \
             has a transport target is unknown. Run `{}` to check before putting objects into it.",
            suggested_command::transport_list()
        )),
    };
    TransportCreateOutput {
        ok: true,
        profile,
        status: "created".to_owned(),
        number: created.number,
        description: created.description,
        package: created.package,
        target: created.target.system().map(str::to_owned),
        warning,
        next_step,
    }
}

#[derive(Debug, Serialize)]
pub struct TransportObjectOutput {
    #[serde(skip_serializing_if = "Option::is_none")]
    program_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    object_type: Option<String>,
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    workbench_type: Option<String>,
    /// With `--keys`, the table rows a customizing entry carries.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    keys: Vec<TableKeyOutput>,
}

#[derive(Debug, Serialize)]
pub struct TableKeyOutput {
    table: String,
    /// The key fields as SAP stores them, client first, each at its width.
    key: String,
}

#[derive(Debug, Serialize)]
pub struct TransportTaskDetailOutput {
    number: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    owner: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    task_type: Option<String>,
    objects: Vec<TransportObjectOutput>,
}

#[derive(Debug, Serialize)]
pub struct TransportShowOutput {
    ok: bool,
    profile: String,
    number: String,
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    request_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    changed_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    source_client: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    owner: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    target: Option<String>,
    total_objects: usize,
    objects: Vec<TransportObjectOutput>,
    tasks: Vec<TransportTaskDetailOutput>,
    /// Set when SAP answered with a different request than the one asked for.
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<String>,
}

/// # Errors
///
/// Returns [`Reported`] when the profile cannot be opened, the number is blank
/// or unknown, or SAP's response cannot be read.
pub async fn transport_show(
    explicit_profile: Option<&str>,
    args: &TransportShowArgs,
) -> Result<TransportShowOutput, Reported> {
    let (profile_name, _profile, mut client) = connect(explicit_profile).await?;
    let detail = show_transport_request(&client, &args.number).await?;
    let keys = if args.keys {
        read_table_keys(&mut client, &detail.number).await?
    } else {
        Vec::new()
    };
    Ok(map_request_detail(
        profile_name,
        &args.number,
        detail,
        &keys,
    ))
}

fn map_request_detail(
    profile: String,
    requested: &str,
    detail: TransportRequestDetail,
    keys: &[TableKey],
) -> TransportShowOutput {
    // SAP resolves a task number to its parent silently, so the number in the
    // answer is not always the number that was asked for. Saying so is the
    // difference between "this is your request" and "this is the request your
    // task belongs to".
    let requested = requested.trim().to_uppercase();
    let note = (requested != detail.number).then(|| {
        format!(
            "{requested} is a task; SAP answered with its parent request {}.",
            detail.number
        )
    });
    TransportShowOutput {
        ok: true,
        profile,
        number: detail.number,
        request_type: detail.request_type,
        changed_at: detail.changed_at,
        source_client: detail.source_client,
        description: detail.description,
        owner: detail.owner,
        status: detail.status_text.or(detail.status),
        target: detail.target,
        total_objects: detail.objects.len(),
        objects: detail
            .objects
            .into_iter()
            .map(|object| {
                let mut output = map_object(object);
                output.keys = keys
                    .iter()
                    .filter(|key| {
                        output.object_type.as_deref() == Some(key.object_type.as_str())
                            && output.name == key.object_name
                    })
                    .map(|key| TableKeyOutput {
                        table: key.table.clone(),
                        key: key.key.clone(),
                    })
                    .collect();
                output
            })
            .collect(),
        tasks: detail
            .tasks
            .into_iter()
            .map(|task| TransportTaskDetailOutput {
                number: task.number,
                description: task.description,
                owner: task.owner,
                status: task.status_text.or(task.status),
                task_type: task.task_type,
                objects: task.objects.into_iter().map(map_object).collect(),
            })
            .collect(),
        note,
    }
}

fn map_object(object: TransportObject) -> TransportObjectOutput {
    TransportObjectOutput {
        program_id: object.program_id,
        object_type: object.object_type,
        name: object.name,
        workbench_type: object.workbench_type,
        keys: Vec::new(),
    }
}

pub fn print_transport_show(result: &TransportShowOutput, output: OutputFormat) {
    if matches!(output, OutputFormat::Json) {
        print_json(result);
        return;
    }
    out!("{}", render_transport_show_readable(result));
}

fn render_transport_show_readable(result: &TransportShowOutput) -> String {
    let mut output = String::new();
    let _ = writeln!(output, "profile: {}", result.profile);
    if let Some(note) = &result.note {
        let _ = writeln!(output, "note: {note}");
    }
    let _ = writeln!(
        output,
        "{} {}",
        result.number,
        result.description.as_deref().unwrap_or("(no description)")
    );
    let _ = writeln!(
        output,
        "type: {}   changed: {}",
        result.request_type.as_deref().unwrap_or("(unknown)"),
        result.changed_at.as_deref().unwrap_or("(unknown)")
    );
    let _ = writeln!(
        output,
        "owner: {}   status: {}   target: {}",
        result.owner.as_deref().unwrap_or("(unknown)"),
        result.status.as_deref().unwrap_or("(unknown)"),
        // No target means local: it can hold objects but never be released.
        result.target.as_deref().unwrap_or("(none - local request)")
    );
    let _ = writeln!(output, "{} object(s)", result.total_objects);
    for object in &result.objects {
        let _ = writeln!(
            output,
            "- {} {}",
            object.object_type.as_deref().unwrap_or("?"),
            object.name
        );
        for key in &object.keys {
            let _ = writeln!(output, "    {} {}", key.table, key.key);
        }
    }
    for task in &result.tasks {
        let _ = writeln!(
            output,
            "  task {} {} ({} object(s))",
            task.number,
            task.description.as_deref().unwrap_or(""),
            task.objects.len()
        );
    }
    output
}

pub fn print_transport_list(result: &TransportListOutput, output: OutputFormat) {
    if matches!(output, OutputFormat::Json) {
        print_json(result);
        return;
    }
    out!("{}", render_transport_list_readable(result));
}

fn map_request(request: FoundRequest) -> TransportRequestOutput {
    TransportRequestOutput {
        number: request.number,
        request_type: request.request_type,
        status: request.status,
        owner: request.owner,
        changed_at: request.changed_at,
        description: request.description,
        target: request.target,
        tasks: request
            .tasks
            .into_iter()
            .map(|task| TransportTaskOutput {
                number: task.number,
                task_type: task.task_type,
                status: task.status,
                owner: task.owner,
                description: task.description,
            })
            .collect(),
        objects: request
            .objects
            .into_iter()
            .map(|object| FoundObjectOutput {
                recorded_in: object.recorded_in,
                program_id: object.program_id,
                object_type: object.object_type,
                name: object.name,
            })
            .collect(),
    }
}

fn render_transport_list_readable(result: &TransportListOutput) -> String {
    let mut output = String::new();
    let _ = writeln!(output, "profile: {}", result.profile);
    let _ = writeln!(
        output,
        "{} request(s){}",
        result.returned,
        if result.more {
            ", more match: raise --limit"
        } else {
            ""
        }
    );
    for request in &result.requests {
        let _ = writeln!(
            output,
            "- {} {}",
            request.number,
            request.description.as_deref().unwrap_or("(no description)")
        );
        let _ = writeln!(
            output,
            "    {} {} {} {} target: {}",
            request.request_type,
            request.status,
            request.owner,
            request.changed_at,
            request.target.as_deref().unwrap_or("(none - local)")
        );
        for task in &request.tasks {
            let _ = writeln!(
                output,
                "    task {} {} {}",
                task.number,
                task.owner,
                task.description.as_deref().unwrap_or("")
            );
        }
        for object in &request.objects {
            let _ = writeln!(
                output,
                "    {} {} {} in {}",
                object.program_id, object.object_type, object.name, object.recorded_in
            );
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;
    use crate::cli::{Cli, Command, TransportCommand};
    use fractal::sap::transport_search::FoundTask;

    fn list_args(cli: Cli) -> TransportListArgs {
        let Command::Transport {
            command: TransportCommand::List(args),
        } = cli.command
        else {
            panic!("expected transport list command");
        };
        args
    }

    #[test]
    fn defaults_to_the_profiles_own_modifiable_requests_of_every_type() {
        let args = list_args(Cli::try_parse_from(["fractal", "transport", "list"]).unwrap());

        assert_eq!(args.user, None);
        assert_eq!(args.status, RequestStatusArg::Modifiable);
        assert_eq!(args.request_type, None);
    }

    #[test]
    fn parses_an_explicit_user_type_and_status() {
        let args = list_args(
            Cli::try_parse_from([
                "fractal",
                "transport",
                "list",
                "--user",
                "OTHERDEV",
                "--type",
                "customizing",
                "--status",
                "released",
            ])
            .unwrap(),
        );

        assert_eq!(args.user.as_deref(), Some("OTHERDEV"));
        assert_eq!(args.request_type, Some(RequestTypeArg::Customizing));
        assert_eq!(args.status, RequestStatusArg::Released);
    }

    #[test]
    fn find_needs_something_to_find_by() {
        assert!(Cli::try_parse_from(["fractal", "transport", "find"]).is_err());
        let cli =
            Cli::try_parse_from(["fractal", "transport", "find", "--text", "/ui5/RA/*"]).unwrap();
        let Command::Transport {
            command: TransportCommand::Find(args),
        } = cli.command
        else {
            panic!("expected transport find command");
        };
        assert_eq!(args.status, RequestStatusArg::Any);
    }

    fn sample_request() -> FoundRequest {
        FoundRequest {
            number: "AB1K900001".to_owned(),
            request_type: "workbench".to_owned(),
            status: "modifiable".to_owned(),
            owner: "DEVELOPER".to_owned(),
            changed_at: "2026-12-27 10:15:00".to_owned(),
            description: Some("Sample request".to_owned()),
            target: Some("QA1".to_owned()),
            tasks: vec![FoundTask {
                number: "AB1K900002".to_owned(),
                task_type: "development".to_owned(),
                status: "modifiable".to_owned(),
                owner: "DEVELOPER".to_owned(),
                description: Some("Sample task".to_owned()),
            }],
            objects: Vec::new(),
        }
    }

    #[test]
    fn maps_requests_and_tasks_into_stable_json() {
        let output = map_requests("development".to_owned(), vec![sample_request()], false);

        let json = serde_json::to_value(&output).unwrap();
        assert_eq!(json["returned"], 1);
        assert_eq!(json["requests"][0]["number"], "AB1K900001");
        assert_eq!(json["requests"][0]["type"], "workbench");
        assert_eq!(json["requests"][0]["tasks"][0]["type"], "development");
        assert!(json["requests"][0].get("objects").is_none());
    }

    #[test]
    fn readable_output_lists_each_request_with_its_tasks() {
        let mut local = sample_request();
        local.number = "AB1K900003".to_owned();
        local.description = None;
        local.target = None;
        let output = map_requests(
            "development".to_owned(),
            vec![sample_request(), local],
            true,
        );

        let readable = render_transport_list_readable(&output);
        assert!(readable.contains("2 request(s), more match: raise --limit"));
        assert!(readable.contains("- AB1K900001 Sample request"));
        assert!(
            readable.contains("workbench modifiable DEVELOPER 2026-12-27 10:15:00 target: QA1")
        );
        assert!(readable.contains("    task AB1K900002 DEVELOPER Sample task"));
        assert!(readable.contains("- AB1K900003 (no description)"));
        assert!(readable.contains("target: (none - local)"));
    }

    fn created(target: TransportTarget) -> TransportCreateOutput {
        map_created_request(
            "development".to_owned(),
            CreatedTransportRequest {
                number: "AB1K900005".to_owned(),
                request_type: RequestType::Workbench,
                description: "Widen the event log key".to_owned(),
                package: Some("ZDEMO".to_owned()),
                target,
            },
        )
    }

    #[test]
    fn warns_that_a_request_without_a_target_can_never_be_released() {
        // The request exists and can hold objects, so this is a warning rather
        // than a failure — but nothing else in the workflow would mention it
        // until the release failed.
        let output = created(TransportTarget::Local);

        let warning = output.warning.clone().unwrap();
        assert!(warning.contains("can never be released"));
        // Naming the package points at the cause: its transport layer.
        assert!(warning.contains("ZDEMO"));
        assert!(warning.contains("transport layer"));
    }

    #[test]
    fn an_unseen_request_is_not_reported_as_local() {
        // Both states have no target to print, but only one of them justifies
        // blaming the package's transport layer. Saying "local" about a
        // request that merely did not appear is a confident wrong answer.
        let output = created(TransportTarget::Unknown);

        assert_eq!(output.target, None);
        let warning = output.warning.clone().unwrap();
        assert!(warning.contains("unknown"));
        assert!(!warning.contains("can never be released"));
        assert!(!warning.contains("transport layer"));
    }

    #[test]
    fn a_customizing_request_points_at_itself_not_at_edit_create() {
        let output = map_created_request(
            "development".to_owned(),
            CreatedTransportRequest {
                number: "AB1K900005".to_owned(),
                request_type: RequestType::Customizing,
                description: "Rates".to_owned(),
                package: None,
                target: TransportTarget::Local,
            },
        );

        assert_eq!(output.next_step, "fractal transport show AB1K900005");
        let warning = output.warning.unwrap();
        assert!(warning.contains("client's transport settings"));
        assert!(!warning.contains("package"));
    }

    #[test]
    fn a_request_with_a_target_carries_no_warning() {
        let output = created(TransportTarget::System("QA1".to_owned()));

        assert_eq!(output.target.as_deref(), Some("QA1"));
        assert!(output.warning.is_none());
    }

    fn detail(number: &str) -> TransportRequestDetail {
        TransportRequestDetail {
            number: number.to_owned(),
            request_type: Some("customizing".to_owned()),
            changed_at: Some("2026-12-27 10:15:00".to_owned()),
            source_client: Some("100".to_owned()),
            description: Some("Widen the event log key".to_owned()),
            owner: Some("DEVELOPER".to_owned()),
            status: Some("D".to_owned()),
            status_text: Some("Modifiable".to_owned()),
            target: Some("QA1".to_owned()),
            objects: vec![TransportObject {
                program_id: Some("R3TR".to_owned()),
                object_type: Some("PROG".to_owned()),
                name: "ZEXAMPLE_REPORT".to_owned(),
                workbench_type: Some("PROG/P".to_owned()),
            }],
            tasks: Vec::new(),
        }
    }

    #[test]
    fn parses_the_request_number_as_a_positional_argument() {
        let cli = Cli::try_parse_from(["fractal", "transport", "show", "AB1K900001"]).unwrap();
        let Command::Transport {
            command: TransportCommand::Show(args),
        } = cli.command
        else {
            panic!("expected transport show command");
        };

        assert_eq!(args.number, "AB1K900001");
    }

    #[test]
    fn says_so_when_a_task_number_resolved_to_its_parent() {
        // SAP substitutes the parent silently, so without this the output
        // simply shows a different number than the one that was asked for.
        let output = map_request_detail(
            "development".to_owned(),
            "ab1k900002",
            detail("AB1K900001"),
            &[],
        );

        let note = output.note.clone().unwrap();
        assert!(note.contains("AB1K900002"));
        assert!(note.contains("is a task"));
        assert!(note.contains("AB1K900001"));
    }

    #[test]
    fn asking_for_the_request_itself_carries_no_note() {
        let output = map_request_detail(
            "development".to_owned(),
            "  ab1k900001 ",
            detail("AB1K900001"),
            &[],
        );

        assert_eq!(output.note, None);
        assert_eq!(output.total_objects, 1);
        assert_eq!(output.status.as_deref(), Some("Modifiable"));
    }

    #[test]
    fn renders_a_request_with_its_objects() {
        let readable = render_transport_show_readable(&map_request_detail(
            "development".to_owned(),
            "AB1K900001",
            detail("AB1K900001"),
            &[],
        ));

        assert!(readable.contains("AB1K900001 Widen the event log key"));
        assert!(readable.contains("target: QA1"));
        assert!(readable.contains("1 object(s)"));
        assert!(readable.contains("- PROG ZEXAMPLE_REPORT"));
        assert!(readable.contains("type: customizing   changed: 2026-12-27 10:15:00"));
    }

    #[test]
    fn table_keys_sit_under_the_entry_they_belong_to() {
        let mut request = detail("AB1K900001");
        request.objects.push(TransportObject {
            program_id: Some("R3TR".to_owned()),
            object_type: Some("TABU".to_owned()),
            name: "ZSAMPLE_T".to_owned(),
            workbench_type: None,
        });
        let keys = [TableKey {
            recorded_in: "AB1K900002".to_owned(),
            object_type: "TABU".to_owned(),
            object_name: "ZSAMPLE_T".to_owned(),
            table: "ZSAMPLE_T".to_owned(),
            key: "100A".to_owned(),
        }];

        let output = map_request_detail("development".to_owned(), "AB1K900001", request, &keys);

        assert!(output.objects[0].keys.is_empty());
        assert_eq!(output.objects[1].keys[0].key, "100A");
        let readable = render_transport_show_readable(&output);
        assert!(
            readable.contains("- TABU ZSAMPLE_T\n    ZSAMPLE_T 100A"),
            "{readable}"
        );
    }

    #[test]
    fn a_local_request_is_named_as_such_when_rendered() {
        let mut local = detail("AB1K900001");
        local.target = None;

        let readable = render_transport_show_readable(&map_request_detail(
            "development".to_owned(),
            "AB1K900001",
            local,
            &[],
        ));

        assert!(readable.contains("target: (none - local request)"));
    }
}
