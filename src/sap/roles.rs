//! Roles and users, read from the tables PFCG and SU01 keep them in: `AGR_*`
//! for roles, `USR02` for users. ADT has no service for either. Read-only.

use std::collections::BTreeMap;

use thiserror::Error;

use super::{
    client::SapClient,
    query_rows::{Rows, in_list, literal},
    table::{QueryOptions, QueryResult, TableError, run_query},
};
use crate::reportable_error::{Report, ReportableError};

/// Each statement reads at most this many rows.
const MAX_ROWS: usize = 5_000;

#[derive(Debug, Error)]
pub enum RoleError {
    #[error("no role is named {0}")]
    RoleNotFound(String),
    #[error("no user is named {0}")]
    UserNotFound(String),
    #[error("'{0}' is not FIELD=VALUE")]
    InvalidCondition(String),
    #[error("'{0}' is not a name")]
    InvalidName(String),
    #[error("could not read the role tables: {0}")]
    Query(#[from] TableError),
}

impl ReportableError for RoleError {
    fn report(&self) -> Report {
        match self {
            Self::RoleNotFound(_) => {
                Report::new("role_not_found").with_hint("Check the name, or find roles with `fractal role find`.")
            }
            Self::UserNotFound(_) => Report::new("user_not_found").with_hint("Check the user name."),
            Self::InvalidCondition(_) => Report::new("invalid_field_condition")
                .with_hint("Write each --field as the field, `=`, and the value: --field ACTVT=03."),
            Self::InvalidName(_) => Report::new("invalid_name")
                .with_hint("Use letters, digits, `_`, `/`, `$`, and `*` as a wildcard where a pattern is allowed."),
            Self::Query(error) => error.report(),
        }
    }
}

/// One field's values in one authorization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldValues {
    pub field: String,
    /// Each value as PFCG shows it: `03`, `*`, `Z*`, or a range `A..C`. An
    /// org-level placeholder is replaced with the role's values for it.
    pub values: Vec<String>,
    /// The org level the values came from, such as `$BUKRS`.
    pub org_level: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Authorization {
    pub object: String,
    pub auth: String,
    pub fields: Vec<FieldValues>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Assignment {
    /// The user, or the role when listing a user's roles.
    pub name: String,
    /// `YYYY-MM-DD`; absent when SAP stores none.
    pub valid_from: Option<String>,
    pub valid_to: Option<String>,
    pub active: bool,
    /// The assignment comes from a composite role the user holds.
    pub through_composite: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleDetail {
    pub name: String,
    pub description: Option<String>,
    pub derived_from: Option<String>,
    /// For a composite role, the roles it holds.
    pub member_roles: Vec<String>,
    /// The composite roles holding this one.
    pub in_composites: Vec<String>,
    pub users: Vec<Assignment>,
    pub authorizations: Vec<Authorization>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundRole {
    pub name: String,
    pub description: Option<String>,
    /// Users who hold the role today.
    pub active_users: u64,
    /// The authorizations that allow every value asked for.
    pub authorizations: Vec<Authorization>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserDetail {
    pub name: String,
    pub user_type: String,
    pub user_group: Option<String>,
    /// Empty when the user is not locked.
    pub locks: Vec<String>,
    pub valid_from: Option<String>,
    pub valid_to: Option<String>,
    /// `YYYY-MM-DD HH:MM:SS`, the system's time.
    pub last_logon: Option<String>,
    pub roles: Vec<Assignment>,
}

/// One condition of a role search: the authorization must allow `value` in
/// `field`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldCondition {
    pub field: String,
    pub value: String,
}

impl FieldCondition {
    /// Reads `FIELD=VALUE`.
    ///
    /// # Errors
    ///
    /// Returns [`RoleError::InvalidCondition`] without a `=` or a field name.
    pub fn parse(spec: &str) -> Result<Self, RoleError> {
        match spec.split_once('=') {
            Some((field, value)) if !field.trim().is_empty() => Ok(Self {
                field: field.trim().to_ascii_uppercase(),
                value: value.trim().to_owned(),
            }),
            _ => Err(RoleError::InvalidCondition(spec.to_owned())),
        }
    }
}

/// One role, as PFCG shows it.
///
/// # Errors
///
/// Returns [`RoleError::RoleNotFound`] for a role that does not exist, or the
/// read's error.
pub async fn show_role(
    sap: &mut SapClient,
    name: &str,
    today: &str,
) -> Result<RoleDetail, RoleError> {
    let name = checked_name(name, false)?;
    let quoted = literal(&name);
    let defined = query(
        sap,
        &format!("SELECT agr_name, parent_agr FROM agr_define WHERE agr_name = '{quoted}'"),
    )
    .await?;
    let Some(definition) = Rows::new(&defined)
        .each()
        .next()
        .map(|row| row.optional("PARENT_AGR"))
    else {
        return Err(RoleError::RoleNotFound(name));
    };
    let descriptions = descriptions(sap, std::slice::from_ref(&name)).await?;
    let members = query(
        sap,
        &format!("SELECT child_agr FROM agr_agrs WHERE agr_name = '{quoted}' ORDER BY child_agr"),
    )
    .await?;
    let parents = query(
        sap,
        &format!("SELECT agr_name FROM agr_agrs WHERE child_agr = '{quoted}' ORDER BY agr_name"),
    )
    .await?;
    let users = query(
        sap,
        &format!(
            "SELECT uname, from_dat, to_dat, col_flag FROM agr_users WHERE agr_name = '{quoted}' ORDER BY uname"
        ),
    )
    .await?;
    let values = query(
        sap,
        &format!(
            "SELECT object, auth, field, low, high FROM agr_1251 \
             WHERE agr_name = '{quoted}' AND deleted <> 'X' ORDER BY object, auth, counter"
        ),
    )
    .await?;
    let org_levels = org_levels(sap, std::slice::from_ref(&name)).await?;
    Ok(RoleDetail {
        description: descriptions.get(&name).cloned(),
        derived_from: definition,
        member_roles: column(&members, "CHILD_AGR"),
        in_composites: column(&parents, "AGR_NAME"),
        users: assignments(&users, "UNAME", today),
        authorizations: authorizations(&values, &name, &org_levels),
        name,
    })
}

/// The roles whose authorization for `object` allows every condition, all in
/// the same authorization.
///
/// A value is allowed by `*`, by a prefix pattern such as `Z*`, by a range
/// that holds it, by itself, or by an org-level placeholder whose values do.
///
/// # Errors
///
/// Returns [`RoleError`] for a malformed name or a failed read.
pub async fn find_roles(
    sap: &mut SapClient,
    object: &str,
    conditions: &[FieldCondition],
    role_pattern: Option<&str>,
    today: &str,
) -> Result<(Vec<FoundRole>, bool), RoleError> {
    let object = checked_name(object, false)?;
    let mut filters = vec![
        format!("object = '{}'", literal(&object)),
        "deleted <> 'X'".to_owned(),
    ];
    if let Some(pattern) = role_pattern {
        filters.push(format!(
            "agr_name LIKE '{}'",
            like_pattern(&checked_name(pattern, true)?)
        ));
    }
    if !conditions.is_empty() {
        filters.push(format!(
            "( {} )",
            conditions
                .iter()
                .map(|condition| format!(
                    "( field = '{}' AND ( low = '{}' OR low = '*' OR low LIKE '%*' OR low LIKE '$%' OR high <> '' ) )",
                    literal(&condition.field),
                    literal(&condition.value)
                ))
                .collect::<Vec<_>>()
                .join(" OR ")
        ));
    }
    let candidates = query(
        sap,
        &format!(
            "SELECT agr_name, auth, field, low, high FROM agr_1251 WHERE {} ORDER BY agr_name, auth",
            filters.join(" AND ")
        ),
    )
    .await?;
    let truncated = candidates.more_rows;
    let roles = unique(&column(&candidates, "AGR_NAME"));
    if roles.is_empty() {
        return Ok((Vec::new(), truncated));
    }
    let org_levels = org_levels(sap, &roles).await?;
    let matching = matching_authorizations(&candidates, &roles, conditions, &org_levels);
    let matched_roles = unique(
        &matching
            .iter()
            .map(|(role, _)| role.clone())
            .collect::<Vec<_>>(),
    );
    if matched_roles.is_empty() {
        return Ok((Vec::new(), truncated));
    }
    let values = query(
        sap,
        &format!(
            "SELECT agr_name, object, auth, field, low, high FROM agr_1251 \
             WHERE object = '{}' AND deleted <> 'X' AND agr_name IN ({}) ORDER BY agr_name, auth, counter",
            literal(&object),
            in_list(&matched_roles)
        ),
    )
    .await?;
    let users = query(
        sap,
        &format!(
            "SELECT agr_name, COUNT(*) AS users FROM agr_users \
             WHERE agr_name IN ({}) AND from_dat <= '{today}' AND to_dat >= '{today}' GROUP BY agr_name",
            in_list(&matched_roles)
        ),
    )
    .await?;
    let user_counts = Rows::new(&users)
        .each()
        .map(|row| (row.get("AGR_NAME"), row.get("USERS").parse().unwrap_or(0)))
        .collect::<BTreeMap<String, u64>>();
    let descriptions = descriptions(sap, &matched_roles).await?;
    let found = matched_roles
        .iter()
        .map(|role| FoundRole {
            description: descriptions.get(role).cloned(),
            active_users: user_counts.get(role).copied().unwrap_or(0),
            authorizations: authorizations(&values, role, &org_levels)
                .into_iter()
                .filter(|authorization| {
                    matching
                        .iter()
                        .any(|(name, auth)| name == role && *auth == authorization.auth)
                })
                .collect(),
            name: role.clone(),
        })
        .collect();
    Ok((found, truncated))
}

/// Each (role, authorization) in which every condition is allowed.
fn matching_authorizations(
    candidates: &QueryResult,
    roles: &[String],
    conditions: &[FieldCondition],
    org_levels: &OrgLevels,
) -> Vec<(String, String)> {
    let mut matching: Vec<(String, String)> = Vec::new();
    let candidate_rows = Rows::new(candidates);
    for role in roles {
        let auths = unique(
            &candidate_rows
                .each()
                .filter(|row| row.get("AGR_NAME") == *role)
                .map(|row| row.get("AUTH"))
                .collect::<Vec<_>>(),
        );
        for auth in auths {
            let allows_all = conditions.iter().all(|condition| {
                candidate_rows.each().any(|row| {
                    row.get("AGR_NAME") == *role
                        && row.get("AUTH") == auth
                        && row.get("FIELD") == condition.field
                        && expand(role, &row.get("LOW"), &row.get("HIGH"), org_levels)
                            .iter()
                            .any(|(low, high)| allows(low, high, &condition.value))
                })
            });
            if allows_all {
                matching.push((role.clone(), auth));
            }
        }
    }
    matching
}

/// One user: type, locks, validity, last logon, and roles.
///
/// # Errors
///
/// Returns [`RoleError::UserNotFound`] for a user that does not exist, or the
/// read's error.
pub async fn show_user(
    sap: &mut SapClient,
    name: &str,
    today: &str,
) -> Result<UserDetail, RoleError> {
    let name = checked_name(name, false)?;
    let quoted = literal(&name);
    // Named columns only: the row also holds the password hashes.
    let master = query(
        sap,
        &format!(
            "SELECT bname, ustyp, class, uflag, gltgv, gltgb, trdat, ltime FROM usr02 WHERE bname = '{quoted}'"
        ),
    )
    .await?;
    let master_rows = Rows::new(&master);
    let Some(row) = master_rows.each().next() else {
        return Err(RoleError::UserNotFound(name));
    };
    let roles = query(
        sap,
        &format!(
            "SELECT agr_name, from_dat, to_dat, col_flag FROM agr_users WHERE uname = '{quoted}' ORDER BY agr_name"
        ),
    )
    .await?;
    Ok(UserDetail {
        user_type: user_type(&row.get("USTYP")),
        user_group: row.optional("CLASS"),
        locks: locks(row.get("UFLAG").parse().unwrap_or(0)),
        valid_from: date(&row.get("GLTGV")),
        valid_to: date(&row.get("GLTGB")),
        last_logon: date(&row.get("TRDAT")).map(|day| {
            let time = row.get("LTIME");
            match (time.get(0..2), time.get(2..4), time.get(4..6)) {
                (Some(hour), Some(minute), Some(second)) => {
                    format!("{day} {hour}:{minute}:{second}")
                }
                _ => day,
            }
        }),
        roles: assignments(&roles, "AGR_NAME", today),
        name,
    })
}

async fn query(sap: &mut SapClient, statement: &str) -> Result<QueryResult, RoleError> {
    Ok(run_query(
        sap,
        statement,
        &QueryOptions {
            offset: 0,
            limit: MAX_ROWS,
        },
    )
    .await?)
}

/// Each role's short text, English first, else any language.
async fn descriptions(
    sap: &mut SapClient,
    roles: &[String],
) -> Result<BTreeMap<String, String>, RoleError> {
    let texts = query(
        sap,
        &format!(
            "SELECT agr_name, spras, text FROM agr_texts WHERE agr_name IN ({}) AND line = '00000'",
            in_list(roles)
        ),
    )
    .await?;
    let mut descriptions: BTreeMap<String, (bool, String)> = BTreeMap::new();
    for row in Rows::new(&texts).each() {
        let Some(text) = row.optional("TEXT") else {
            continue;
        };
        let english = row.get("SPRAS") == "E";
        let entry = descriptions
            .entry(row.get("AGR_NAME"))
            .or_insert_with(|| (english, text.clone()));
        if english && !entry.0 {
            *entry = (true, text);
        }
    }
    Ok(descriptions
        .into_iter()
        .map(|(role, (_, text))| (role, text))
        .collect())
}

/// Each role's org-level values: role, then placeholder, then ranges.
type OrgLevels = BTreeMap<(String, String), Vec<(String, String)>>;

async fn org_levels(sap: &mut SapClient, roles: &[String]) -> Result<OrgLevels, RoleError> {
    let result = query(
        sap,
        &format!(
            "SELECT agr_name, varbl, low, high FROM agr_1252 WHERE agr_name IN ({}) ORDER BY agr_name, counter",
            in_list(roles)
        ),
    )
    .await?;
    let mut levels = OrgLevels::new();
    for row in Rows::new(&result).each() {
        levels
            .entry((row.get("AGR_NAME"), row.get("VARBL")))
            .or_default()
            .push((row.get("LOW"), row.get("HIGH")));
    }
    Ok(levels)
}

/// A value's ranges, with an org-level placeholder replaced by the role's
/// values for it.
fn expand(role: &str, low: &str, high: &str, org_levels: &OrgLevels) -> Vec<(String, String)> {
    if low.starts_with('$')
        && high.is_empty()
        && let Some(values) = org_levels.get(&(role.to_owned(), low.to_owned()))
    {
        return values.clone();
    }
    vec![(low.to_owned(), high.to_owned())]
}

/// Whether one value or range allows `value`, as an authorization check does.
fn allows(low: &str, high: &str, value: &str) -> bool {
    if !high.is_empty() {
        return low <= value && value <= high;
    }
    low.strip_suffix('*')
        .map_or_else(|| low == value, |prefix| value.starts_with(prefix))
}

fn authorizations(result: &QueryResult, role: &str, org_levels: &OrgLevels) -> Vec<Authorization> {
    let mut authorizations: Vec<Authorization> = Vec::new();
    for row in Rows::new(result).each() {
        if row.optional("AGR_NAME").is_some_and(|name| name != role) {
            continue;
        }
        let (object, auth, field) = (row.get("OBJECT"), row.get("AUTH"), row.get("FIELD"));
        let low = row.get("LOW");
        let high = row.get("HIGH");
        let org_level = (low.starts_with('$') && high.is_empty()).then(|| low.clone());
        let values = expand(role, &low, &high, org_levels)
            .into_iter()
            .map(|(low, high)| {
                if high.is_empty() {
                    low
                } else {
                    format!("{low}..{high}")
                }
            });
        let index = authorizations
            .iter()
            .position(|known| known.object == object && known.auth == auth)
            .unwrap_or_else(|| {
                authorizations.push(Authorization {
                    object,
                    auth,
                    fields: Vec::new(),
                });
                authorizations.len() - 1
            });
        let fields = &mut authorizations[index].fields;
        match fields.iter_mut().find(|known| known.field == field) {
            Some(known) => {
                known.values.extend(values);
                if known.org_level.is_none() {
                    known.org_level = org_level;
                }
            }
            None => fields.push(FieldValues {
                field,
                values: values.collect(),
                org_level,
            }),
        }
    }
    authorizations
}

fn assignments(result: &QueryResult, name_column: &str, today: &str) -> Vec<Assignment> {
    Rows::new(result)
        .each()
        .map(|row| {
            let from = row.get("FROM_DAT");
            let to = row.get("TO_DAT");
            Assignment {
                name: row.get(name_column),
                active: (from.is_empty() || from.as_str() <= today)
                    && (to.is_empty() || to.as_str() >= today),
                valid_from: date(&from),
                valid_to: date(&to),
                through_composite: row.get("COL_FLAG") == "X",
            }
        })
        .collect()
}

fn column(result: &QueryResult, name: &str) -> Vec<String> {
    Rows::new(result).each().map(|row| row.get(name)).collect()
}

fn unique(values: &[String]) -> Vec<String> {
    let mut unique: Vec<String> = Vec::new();
    for value in values {
        if !unique.contains(value) {
            unique.push(value.clone());
        }
    }
    unique
}

/// A role, object or user name; with `pattern`, `*` is allowed too.
fn checked_name(name: &str, pattern: bool) -> Result<String, RoleError> {
    let name = name.trim().to_ascii_uppercase();
    let valid = !name.is_empty()
        && name.chars().all(|c| {
            c.is_ascii_alphanumeric()
                || matches!(c, '_' | '/' | '$' | '-' | '.')
                || (pattern && c == '*')
        });
    if valid {
        Ok(name)
    } else {
        Err(RoleError::InvalidName(name))
    }
}

fn like_pattern(pattern: &str) -> String {
    literal(pattern).replace('*', "%")
}

/// `YYYYMMDD` as `YYYY-MM-DD`; `None` for SAP's empty date.
fn date(value: &str) -> Option<String> {
    if value.len() != 8 || value == "00000000" || value.chars().any(|c| !c.is_ascii_digit()) {
        return None;
    }
    Some(format!(
        "{}-{}-{}",
        &value[0..4],
        &value[4..6],
        &value[6..8]
    ))
}

fn user_type(code: &str) -> String {
    match code {
        "A" => "dialog",
        "B" => "system",
        "C" => "communication",
        "L" => "reference",
        "S" => "service",
        other => other,
    }
    .to_owned()
}

/// What `UFLAG`'s bits say locked the user.
fn locks(flag: u32) -> Vec<String> {
    [
        (32, "locked by an administrator"),
        (64, "locked globally (central user administration)"),
        (128, "locked after too many failed logons"),
    ]
    .iter()
    .filter(|(bit, _)| flag & bit != 0)
    .map(|(_, reason)| (*reason).to_owned())
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_value_is_allowed_as_an_authorization_check_allows_it() {
        assert!(allows("*", "", "03"));
        assert!(allows("Z*", "", "ZSAMPLE"));
        assert!(!allows("Z*", "", "YSAMPLE"));
        assert!(allows("01", "03", "02"));
        assert!(!allows("01", "03", "04"));
        assert!(allows("03", "", "03"));
        assert!(!allows("03", "", "02"));
    }

    #[test]
    fn an_org_level_is_replaced_by_the_roles_values() {
        let mut levels = OrgLevels::new();
        levels.insert(
            ("ZROLE".to_owned(), "$BUKRS".to_owned()),
            vec![
                ("1000".to_owned(), String::new()),
                ("2000".to_owned(), "2999".to_owned()),
            ],
        );
        assert_eq!(
            expand("ZROLE", "$BUKRS", "", &levels),
            vec![
                ("1000".to_owned(), String::new()),
                ("2000".to_owned(), "2999".to_owned())
            ]
        );
        assert_eq!(
            expand("OTHER", "$BUKRS", "", &levels),
            vec![("$BUKRS".to_owned(), String::new())]
        );
    }

    #[test]
    fn a_condition_needs_a_field_and_an_equals_sign() {
        assert_eq!(
            FieldCondition::parse("actvt=03").unwrap(),
            FieldCondition {
                field: "ACTVT".to_owned(),
                value: "03".to_owned()
            }
        );
        assert!(FieldCondition::parse("ACTVT").is_err());
        assert!(FieldCondition::parse("=03").is_err());
    }

    #[test]
    fn lock_bits_name_their_reasons() {
        assert!(locks(0).is_empty());
        assert_eq!(locks(128), vec!["locked after too many failed logons"]);
        assert_eq!(locks(32 + 128).len(), 2);
    }

    #[test]
    fn sap_dates_read_as_dates() {
        assert_eq!(date("20261227").as_deref(), Some("2026-12-27"));
        assert_eq!(date("00000000"), None);
        assert_eq!(date(""), None);
    }

    #[test]
    fn names_refuse_what_would_break_a_statement() {
        assert!(checked_name("Z_ROLE'X", false).is_err());
        assert!(checked_name("Z*", false).is_err());
        assert_eq!(checked_name("z*", true).unwrap(), "Z*");
    }
}
