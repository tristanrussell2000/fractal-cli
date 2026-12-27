use std::fmt::Write as _;

use serde::Serialize;

use super::connect;
use crate::{
    cli::{RoleFindArgs, RoleShowArgs, UserShowArgs},
    output::{OutputFormat, print_json},
    reported::Reported,
};
use fractal::sap::roles::{
    Assignment, Authorization, FieldCondition, FoundRole, RoleDetail, UserDetail, find_roles,
    show_role, show_user,
};

#[derive(Debug, Serialize)]
pub struct FieldOutput {
    field: String,
    values: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    org_level: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct AuthorizationOutput {
    object: String,
    auth: String,
    fields: Vec<FieldOutput>,
}

#[derive(Debug, Serialize)]
pub struct AssignmentOutput {
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    valid_from: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    valid_to: Option<String>,
    active: bool,
    through_composite: bool,
}

#[derive(Debug, Serialize)]
pub struct RoleShowOutput {
    ok: bool,
    profile: String,
    role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    derived_from: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    member_roles: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    in_composites: Vec<String>,
    users: Vec<AssignmentOutput>,
    authorizations: Vec<AuthorizationOutput>,
}

#[derive(Debug, Serialize)]
pub struct FoundRoleOutput {
    role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    active_users: u64,
    authorizations: Vec<AuthorizationOutput>,
}

#[derive(Debug, Serialize)]
pub struct RoleFindOutput {
    ok: bool,
    profile: String,
    object: String,
    returned: usize,
    /// SAP held more candidate values than one read returns; narrow with
    /// `--role` or another `--field`.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    truncated: bool,
    roles: Vec<FoundRoleOutput>,
}

#[derive(Debug, Serialize)]
pub struct UserShowOutput {
    ok: bool,
    profile: String,
    user: String,
    #[serde(rename = "type")]
    user_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    user_group: Option<String>,
    locked: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    locks: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    valid_from: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    valid_to: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_logon: Option<String>,
    roles: Vec<AssignmentOutput>,
}

/// Today's date as SAP stores dates, in UTC.
fn today() -> String {
    let date = time::OffsetDateTime::now_utc().date();
    format!(
        "{:04}{:02}{:02}",
        date.year(),
        u8::from(date.month()),
        date.day()
    )
}

/// # Errors
///
/// Returns [`Reported`] for an unknown role or a failed read.
pub async fn role_show(
    explicit_profile: Option<&str>,
    args: &RoleShowArgs,
) -> Result<RoleShowOutput, Reported> {
    let (profile_name, _profile, mut client) = connect(explicit_profile).await?;
    let role = show_role(&mut client, &args.name, &today()).await?;
    Ok(map_role(profile_name, role))
}

/// # Errors
///
/// Returns [`Reported`] for a malformed `--field` or name, or a failed read.
pub async fn role_find(
    explicit_profile: Option<&str>,
    args: &RoleFindArgs,
) -> Result<RoleFindOutput, Reported> {
    let conditions = args
        .fields
        .iter()
        .map(|spec| FieldCondition::parse(spec))
        .collect::<Result<Vec<_>, _>>()?;
    let (profile_name, _profile, mut client) = connect(explicit_profile).await?;
    let (roles, truncated) = find_roles(
        &mut client,
        &args.object,
        &conditions,
        args.role.as_deref(),
        &today(),
    )
    .await?;
    Ok(RoleFindOutput {
        ok: true,
        profile: profile_name,
        object: args.object.trim().to_ascii_uppercase(),
        returned: roles.len(),
        truncated,
        roles: roles.into_iter().map(map_found).collect(),
    })
}

/// # Errors
///
/// Returns [`Reported`] for an unknown user or a failed read.
pub async fn user_show(
    explicit_profile: Option<&str>,
    args: &UserShowArgs,
) -> Result<UserShowOutput, Reported> {
    let (profile_name, _profile, mut client) = connect(explicit_profile).await?;
    let user = show_user(&mut client, &args.name, &today()).await?;
    Ok(map_user(profile_name, user))
}

fn map_role(profile: String, role: RoleDetail) -> RoleShowOutput {
    RoleShowOutput {
        ok: true,
        profile,
        role: role.name,
        description: role.description,
        derived_from: role.derived_from,
        member_roles: role.member_roles,
        in_composites: role.in_composites,
        users: role.users.into_iter().map(map_assignment).collect(),
        authorizations: role
            .authorizations
            .into_iter()
            .map(map_authorization)
            .collect(),
    }
}

fn map_found(role: FoundRole) -> FoundRoleOutput {
    FoundRoleOutput {
        role: role.name,
        description: role.description,
        active_users: role.active_users,
        authorizations: role
            .authorizations
            .into_iter()
            .map(map_authorization)
            .collect(),
    }
}

fn map_user(profile: String, user: UserDetail) -> UserShowOutput {
    UserShowOutput {
        ok: true,
        profile,
        user: user.name,
        user_type: user.user_type,
        user_group: user.user_group,
        locked: !user.locks.is_empty(),
        locks: user.locks,
        valid_from: user.valid_from,
        valid_to: user.valid_to,
        last_logon: user.last_logon,
        roles: user.roles.into_iter().map(map_assignment).collect(),
    }
}

fn map_assignment(assignment: Assignment) -> AssignmentOutput {
    AssignmentOutput {
        name: assignment.name,
        valid_from: assignment.valid_from,
        valid_to: assignment.valid_to,
        active: assignment.active,
        through_composite: assignment.through_composite,
    }
}

fn map_authorization(authorization: Authorization) -> AuthorizationOutput {
    AuthorizationOutput {
        object: authorization.object,
        auth: authorization.auth,
        fields: authorization
            .fields
            .into_iter()
            .map(|field| FieldOutput {
                field: field.field,
                values: field.values,
                org_level: field.org_level,
            })
            .collect(),
    }
}

fn render_authorizations(
    output: &mut String,
    authorizations: &[AuthorizationOutput],
    indent: &str,
) {
    let mut object = "";
    for authorization in authorizations {
        if authorization.object != object {
            object = &authorization.object;
            let _ = writeln!(output, "{indent}{object}");
        }
        let _ = writeln!(output, "{indent}  {}", authorization.auth);
        for field in &authorization.fields {
            let origin = field
                .org_level
                .as_deref()
                .map_or_else(String::new, |level| format!(" (from {level})"));
            let _ = writeln!(
                output,
                "{indent}    {} {}{origin}",
                field.field,
                field.values.join(", ")
            );
        }
    }
}

fn render_assignment(assignment: &AssignmentOutput) -> String {
    let dates = match (&assignment.valid_from, &assignment.valid_to) {
        (None, None) => String::new(),
        (from, to) => format!(
            " {}..{}",
            from.as_deref().unwrap_or(""),
            to.as_deref().unwrap_or("")
        ),
    };
    let mut notes = Vec::new();
    if !assignment.active {
        notes.push("not active today");
    }
    if assignment.through_composite {
        notes.push("through a composite role");
    }
    let notes = if notes.is_empty() {
        String::new()
    } else {
        format!(" ({})", notes.join(", "))
    };
    format!("{}{dates}{notes}", assignment.name)
}

fn render_role_show(result: &RoleShowOutput) -> String {
    let mut output = String::new();
    let _ = writeln!(output, "profile: {}", result.profile);
    let _ = writeln!(
        output,
        "{} {}",
        result.role,
        result.description.as_deref().unwrap_or("(no description)")
    );
    if let Some(parent) = &result.derived_from {
        let _ = writeln!(output, "derived from: {parent}");
    }
    if !result.member_roles.is_empty() {
        let _ = writeln!(output, "composite of: {}", result.member_roles.join(", "));
    }
    if !result.in_composites.is_empty() {
        let _ = writeln!(output, "in composites: {}", result.in_composites.join(", "));
    }
    let _ = writeln!(output, "{} user(s)", result.users.len());
    for user in &result.users {
        let _ = writeln!(output, "  {}", render_assignment(user));
    }
    let _ = writeln!(output, "{} authorization(s)", result.authorizations.len());
    render_authorizations(&mut output, &result.authorizations, "  ");
    output
}

fn render_role_find(result: &RoleFindOutput) -> String {
    let mut output = String::new();
    let _ = writeln!(output, "profile: {}", result.profile);
    let _ = writeln!(
        output,
        "{} role(s) grant {}{}",
        result.returned,
        result.object,
        if result.truncated {
            ", from a partial read: narrow with --role or another --field"
        } else {
            ""
        }
    );
    for role in &result.roles {
        let _ = writeln!(
            output,
            "- {} {} ({} active user(s))",
            role.role,
            role.description.as_deref().unwrap_or("(no description)"),
            role.active_users
        );
        render_authorizations(&mut output, &role.authorizations, "    ");
    }
    output
}

fn render_user_show(result: &UserShowOutput) -> String {
    let mut output = String::new();
    let _ = writeln!(output, "profile: {}", result.profile);
    let _ = writeln!(output, "{} ({} user)", result.user, result.user_type);
    if let Some(group) = &result.user_group {
        let _ = writeln!(output, "group: {group}");
    }
    let _ = writeln!(
        output,
        "locked: {}",
        if result.locks.is_empty() {
            "no".to_owned()
        } else {
            result.locks.join("; ")
        }
    );
    if result.valid_from.is_some() || result.valid_to.is_some() {
        let _ = writeln!(
            output,
            "valid: {}..{}",
            result.valid_from.as_deref().unwrap_or(""),
            result.valid_to.as_deref().unwrap_or("")
        );
    }
    let _ = writeln!(
        output,
        "last logon: {}",
        result.last_logon.as_deref().unwrap_or("never")
    );
    let _ = writeln!(output, "{} role(s)", result.roles.len());
    for role in &result.roles {
        let _ = writeln!(output, "  {}", render_assignment(role));
    }
    output
}

pub fn print_role_show(result: &RoleShowOutput, output: OutputFormat) {
    if matches!(output, OutputFormat::Json) {
        print_json(result);
        return;
    }
    out!("{}", render_role_show(result));
}

pub fn print_role_find(result: &RoleFindOutput, output: OutputFormat) {
    if matches!(output, OutputFormat::Json) {
        print_json(result);
        return;
    }
    out!("{}", render_role_find(result));
}

pub fn print_user_show(result: &UserShowOutput, output: OutputFormat) {
    if matches!(output, OutputFormat::Json) {
        print_json(result);
        return;
    }
    out!("{}", render_user_show(result));
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;
    use crate::cli::{Cli, Command, RoleCommand};

    #[test]
    fn find_takes_repeated_fields_and_a_role_pattern() {
        let cli = Cli::try_parse_from([
            "fractal",
            "role",
            "find",
            "--object",
            "S_TABU_NAM",
            "--field",
            "ACTVT=03",
            "--field",
            "TABLE=ZSAMPLE_T",
            "--role",
            "Z*",
        ])
        .unwrap();
        let Command::Role {
            command: RoleCommand::Find(args),
        } = cli.command
        else {
            panic!("expected role find");
        };
        assert_eq!(args.fields, vec!["ACTVT=03", "TABLE=ZSAMPLE_T"]);
        assert_eq!(args.role.as_deref(), Some("Z*"));
    }

    #[test]
    fn an_assignment_says_when_it_is_not_in_force_and_where_it_comes_from() {
        let rendered = render_assignment(&AssignmentOutput {
            name: "ZSAMPLE_ROLE".to_owned(),
            valid_from: Some("2026-01-01".to_owned()),
            valid_to: Some("2026-06-30".to_owned()),
            active: false,
            through_composite: true,
        });
        assert_eq!(
            rendered,
            "ZSAMPLE_ROLE 2026-01-01..2026-06-30 (not active today, through a composite role)"
        );
    }

    #[test]
    fn authorizations_render_grouped_by_object() {
        let mut output = String::new();
        render_authorizations(
            &mut output,
            &[
                AuthorizationOutput {
                    object: "S_TABU_NAM".to_owned(),
                    auth: "T-SAMPLE00".to_owned(),
                    fields: vec![
                        FieldOutput {
                            field: "ACTVT".to_owned(),
                            values: vec!["03".to_owned()],
                            org_level: None,
                        },
                        FieldOutput {
                            field: "BUKRS".to_owned(),
                            values: vec!["1000".to_owned()],
                            org_level: Some("$BUKRS".to_owned()),
                        },
                    ],
                },
                AuthorizationOutput {
                    object: "S_TABU_NAM".to_owned(),
                    auth: "T-SAMPLE01".to_owned(),
                    fields: Vec::new(),
                },
            ],
            "",
        );
        assert_eq!(
            output,
            "S_TABU_NAM\n  T-SAMPLE00\n    ACTVT 03\n    BUKRS 1000 (from $BUKRS)\n  T-SAMPLE01\n"
        );
    }

    #[test]
    fn a_user_without_locks_reads_as_unlocked() {
        let readable = render_user_show(&map_user(
            "development".to_owned(),
            UserDetail {
                name: "DEVELOPER".to_owned(),
                user_type: "dialog".to_owned(),
                user_group: None,
                locks: Vec::new(),
                valid_from: None,
                valid_to: None,
                last_logon: None,
                roles: Vec::new(),
            },
        ));
        assert!(readable.contains("DEVELOPER (dialog user)"));
        assert!(readable.contains("locked: no"));
        assert!(readable.contains("last logon: never"));
    }
}
