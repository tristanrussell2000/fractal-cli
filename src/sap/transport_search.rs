//! Change requests found in the transport tables: `E070` for requests and
//! tasks, `E07T` for their texts, `E071` for the objects they hold.
//!
//! The organizer's own listing answers nothing for released requests, and ADT
//! has no search by object or text, so every request search reads the tables.

use std::collections::BTreeMap;

use thiserror::Error;

use super::{
    client::SapClient,
    object_address::{ObjectSpecError, parse_object_spec},
    repository_kind::RepositoryKind,
    table::{QueryOptions, QueryResult, TableError, run_query},
};
use crate::reportable_error::{Report, ReportableError};

/// Each statement reads at most this many rows; the request query is capped
/// by the caller's limit instead.
const DETAIL_ROWS: usize = 5_000;

/// The kinds of request a developer creates. Tasks have their own kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestType {
    Workbench,
    Customizing,
    Copies,
}

impl RequestType {
    const ALL: [Self; 3] = [Self::Workbench, Self::Customizing, Self::Copies];

    /// SAP's `TRFUNCTION` code.
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::Workbench => "K",
            Self::Customizing => "W",
            Self::Copies => "T",
        }
    }
}

/// Which requests, by where they are in their life.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusFilter {
    Modifiable,
    Released,
    Any,
}

impl StatusFilter {
    /// SAP's `TRSTATUS` codes: `L` is a protected request, still open; `O` a
    /// release that has started, `N` one released with import protection.
    const fn codes(self) -> &'static [&'static str] {
        match self {
            Self::Modifiable => &["D", "L"],
            Self::Released => &["O", "R", "N"],
            Self::Any => &[],
        }
    }
}

/// What to look for. Every filter that is set must hold.
#[derive(Debug, Clone)]
pub struct RequestSearch {
    /// Owner of the request or of one of its tasks.
    pub owner: Option<String>,
    /// `TYPE:NAME` or a name, `*` as a wildcard.
    pub object: Option<String>,
    /// A substring of the request's text, or a pattern with `*`.
    pub text: Option<String>,
    pub request_type: Option<RequestType>,
    pub status: StatusFilter,
    pub limit: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundRequest {
    pub number: String,
    pub request_type: String,
    pub status: String,
    pub owner: String,
    /// `YYYY-MM-DD HH:MM:SS`, the system's time.
    pub changed_at: String,
    pub description: Option<String>,
    /// `None` for a local request, which can never be released onward.
    pub target: Option<String>,
    pub tasks: Vec<FoundTask>,
    /// The entries that matched the object filter, empty without one.
    pub objects: Vec<FoundObject>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundTask {
    pub number: String,
    pub task_type: String,
    pub status: String,
    pub owner: String,
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundObject {
    /// The request or task the entry is recorded in.
    pub recorded_in: String,
    pub program_id: String,
    pub object_type: String,
    pub name: String,
}

/// One table row a customizing entry carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableKey {
    pub recorded_in: String,
    /// The entry the key belongs to: `TABU` and a table, or a view's `VDAT`.
    pub object_type: String,
    pub object_name: String,
    pub table: String,
    /// The key fields as SAP stores them, client first, each at its width.
    pub key: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestSearchResult {
    pub requests: Vec<FoundRequest>,
    /// More requests match than the limit allowed.
    pub more: bool,
}

#[derive(Debug, Error)]
pub enum TransportSearchError {
    #[error(transparent)]
    Spec(#[from] ObjectSpecError),
    #[error("'{0}' is not an object name")]
    InvalidName(String),
    #[error("'{0}' is not an object type")]
    InvalidType(String),
    #[error("could not read the transport tables: {0}")]
    Query(#[from] TableError),
}

impl ReportableError for TransportSearchError {
    fn report(&self) -> Report {
        match self {
            Self::Spec(error) => error.report(),
            Self::InvalidName(_) => Report::new("invalid_object_name").with_hint(
                "Use letters, digits, `_`, a `/NAMESPACE/` prefix, and `*` as a wildcard.",
            ),
            Self::InvalidType(_) => Report::new("invalid_transport_object_type").with_hint(
                "Use a type such as CLAS or DDLS, or the transport's own code such as TABU.",
            ),
            Self::Query(error) => error.report(),
        }
    }
}

/// The requests that match, newest first, each with its tasks.
///
/// # Errors
///
/// Returns [`TransportSearchError`] for a malformed object filter or a failed
/// read.
pub async fn search_requests(
    sap: &mut SapClient,
    search: &RequestSearch,
) -> Result<RequestSearchResult, TransportSearchError> {
    let object = search.object.as_deref().map(object_condition).transpose()?;
    let result = run_query(
        sap,
        &requests_query(search, object.as_deref()),
        &QueryOptions {
            offset: 0,
            limit: search.limit,
        },
    )
    .await?;
    let more = result.more_rows;
    let mut requests = read_requests(&result);
    if requests.is_empty() {
        return Ok(RequestSearchResult { requests, more });
    }
    let numbers = requests
        .iter()
        .map(|request| request.number.clone())
        .collect::<Vec<_>>();
    let tasks = run_query(sap, &tasks_query(&numbers), &detail_options()).await?;
    attach_tasks(&mut requests, &tasks);
    if let Some(object) = &object {
        let objects = run_query(sap, &objects_query(&numbers, object), &detail_options()).await?;
        attach_objects(&mut requests, &objects);
    }
    Ok(RequestSearchResult { requests, more })
}

/// The table keys recorded in a request and its tasks.
///
/// # Errors
///
/// Returns [`TransportSearchError::Query`] when the read fails.
pub async fn read_table_keys(
    sap: &mut SapClient,
    request: &str,
) -> Result<Vec<TableKey>, TransportSearchError> {
    let request = literal(request);
    let result = run_query(
        sap,
        &format!(
            "SELECT trkorr, mastertype, mastername, objname, tabkey FROM e071k \
             WHERE trkorr = '{request}' OR trkorr IN ( SELECT trkorr FROM e070 WHERE strkorr = '{request}' ) \
             ORDER BY trkorr, as4pos"
        ),
        &detail_options(),
    )
    .await?;
    let rows = Rows::new(&result);
    Ok(rows
        .each()
        .map(|row| TableKey {
            recorded_in: row.get("TRKORR"),
            object_type: row.get("MASTERTYPE"),
            object_name: row.get("MASTERNAME"),
            table: row.get("OBJNAME"),
            key: row.raw("TABKEY").trim_end().to_owned(),
        })
        .collect())
}

const fn detail_options() -> QueryOptions {
    QueryOptions {
        offset: 0,
        limit: DETAIL_ROWS,
    }
}

fn requests_query(search: &RequestSearch, object: Option<&str>) -> String {
    let types = search
        .request_type
        .map_or_else(|| RequestType::ALL.to_vec(), |kind| vec![kind])
        .iter()
        .map(|kind| kind.code())
        .collect::<Vec<_>>();
    let mut conditions = vec![
        "h~strkorr = ''".to_owned(),
        format!("h~trfunction IN ({})", in_list(&types)),
    ];
    let statuses = search.status.codes();
    if !statuses.is_empty() {
        conditions.push(format!("h~trstatus IN ({})", in_list(statuses)));
    }
    if let Some(owner) = &search.owner {
        let owner = literal(&owner.trim().to_ascii_uppercase());
        conditions.push(format!(
            "( h~as4user = '{owner}' OR h~trkorr IN ( SELECT strkorr FROM e070 WHERE as4user = '{owner}' ) )"
        ));
    }
    if let Some(text) = &search.text {
        conditions.push(format!(
            "h~trkorr IN ( SELECT trkorr FROM e07t WHERE UPPER( as4text ) LIKE '{}' ESCAPE '#' )",
            text_pattern(text)
        ));
    }
    if let Some(object) = object {
        conditions.push(format!(
            "( h~trkorr IN ( SELECT trkorr FROM e071 AS e WHERE {object} ) \
             OR h~trkorr IN ( SELECT strkorr FROM e070 WHERE trkorr IN ( SELECT trkorr FROM e071 AS e WHERE {object} ) ) )"
        ));
    }
    format!(
        "SELECT h~trkorr, h~trfunction, h~trstatus, h~tarsystem, h~as4user, h~as4date, h~as4time, t~as4text \
         FROM e070 AS h LEFT OUTER JOIN e07t AS t ON t~trkorr = h~trkorr \
         WHERE {} ORDER BY h~as4date DESCENDING, h~as4time DESCENDING, h~trkorr DESCENDING",
        conditions.join(" AND ")
    )
}

fn tasks_query(requests: &[String]) -> String {
    format!(
        "SELECT h~trkorr, h~strkorr, h~trfunction, h~trstatus, h~as4user, t~as4text \
         FROM e070 AS h LEFT OUTER JOIN e07t AS t ON t~trkorr = h~trkorr \
         WHERE h~strkorr IN ({}) ORDER BY h~trkorr",
        in_list(requests)
    )
}

fn objects_query(requests: &[String], object: &str) -> String {
    let requests = in_list(requests);
    format!(
        "SELECT e~trkorr, h~strkorr, e~pgmid, e~object, e~obj_name \
         FROM e071 AS e INNER JOIN e070 AS h ON h~trkorr = e~trkorr \
         WHERE ( e~trkorr IN ({requests}) OR h~strkorr IN ({requests}) ) AND {object} \
         ORDER BY e~trkorr, e~as4pos"
    )
}

/// The `E071` condition for an object filter, on the alias `e`.
///
/// A whole object is one `R3TR` entry, but a change to part of one is
/// recorded under `LIMU`: a method as the class name padded to 30 characters
/// and the method's, a class include as the class name and `=` padding. An
/// exact name matches those too. A type narrows the `R3TR` entries only.
fn object_condition(spec: &str) -> Result<String, TransportSearchError> {
    let (object_type, name) = if spec.contains(':') {
        let (object_type, name) = parse_object_spec(spec)?;
        (Some(object_type), name)
    } else {
        (None, spec.trim().to_owned())
    };
    let name = name.to_ascii_uppercase();
    let valid_name = !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '/' | '*' | '$'));
    if !valid_name {
        return Err(TransportSearchError::InvalidName(name));
    }
    let name_condition = if name.contains('*') {
        format!(
            "e~obj_name LIKE '{}' ESCAPE '#'",
            like_escape(&name).replace('*', "%")
        )
    } else {
        let escaped = like_escape(&name);
        format!(
            "( e~obj_name = '{name}' OR e~obj_name LIKE '{escaped} %' ESCAPE '#' \
             OR e~obj_name LIKE '{escaped}=%' ESCAPE '#' )"
        )
    };
    let Some(object_type) = object_type else {
        return Ok(name_condition);
    };
    let type_condition = match transport_object_type(&object_type)? {
        // A function module is only ever part of its group.
        TransportType::Part(code) => format!("e~pgmid = 'LIMU' AND e~object = '{code}'"),
        TransportType::Whole(code) => format!("( e~pgmid <> 'R3TR' OR e~object = '{code}' )"),
    };
    Ok(format!("{name_condition} AND {type_condition}"))
}

enum TransportType {
    Whole(String),
    Part(&'static str),
}

/// The `E071` object code for a type: a repository type by its transport
/// name, or the transport's own code (`TABU`, `SICF`) as given.
fn transport_object_type(value: &str) -> Result<TransportType, TransportSearchError> {
    let value = value.trim().to_ascii_uppercase();
    match RepositoryKind::parse(&value) {
        Ok(RepositoryKind::Func) => Ok(TransportType::Part("FUNC")),
        // A structure is a TABL to the transport system.
        Ok(RepositoryKind::Stru) => Ok(TransportType::Whole("TABL".to_owned())),
        Ok(RepositoryKind::Other) | Err(_) => {
            if (1..=4).contains(&value.len()) && value.chars().all(|c| c.is_ascii_alphanumeric()) {
                Ok(TransportType::Whole(value))
            } else {
                Err(TransportSearchError::InvalidType(value))
            }
        }
        Ok(kind) => Ok(TransportType::Whole(kind.as_str().to_owned())),
    }
}

fn text_pattern(text: &str) -> String {
    let pattern = like_escape(&text.trim().to_uppercase()).replace('*', "%");
    if text.contains('*') {
        pattern
    } else {
        format!("%{pattern}%")
    }
}

/// `_` and `%` are wildcards in `LIKE`, and `#` is the escape this module
/// declares.
fn like_escape(value: &str) -> String {
    literal(value)
        .replace('#', "##")
        .replace('_', "#_")
        .replace('%', "#%")
}

fn literal(value: &str) -> String {
    value.replace('\'', "''")
}

fn in_list<S: AsRef<str>>(values: &[S]) -> String {
    values
        .iter()
        .map(|value| format!("'{}'", literal(value.as_ref())))
        .collect::<Vec<_>>()
        .join(", ")
}

struct Rows<'a> {
    result: &'a QueryResult,
    columns: BTreeMap<String, usize>,
}

impl<'a> Rows<'a> {
    fn new(result: &'a QueryResult) -> Self {
        let columns = result
            .columns
            .iter()
            .enumerate()
            .map(|(index, column)| (column.name.to_ascii_uppercase(), index))
            .collect();
        Self { result, columns }
    }

    fn each(&self) -> impl Iterator<Item = Row<'_>> {
        self.result
            .rows
            .iter()
            .map(|cells| Row { rows: self, cells })
    }
}

struct Row<'a> {
    rows: &'a Rows<'a>,
    cells: &'a [String],
}

impl Row<'_> {
    fn raw(&self, column: &str) -> &str {
        self.rows
            .columns
            .get(column)
            .and_then(|index| self.cells.get(*index))
            .map_or("", String::as_str)
    }

    fn get(&self, column: &str) -> String {
        self.raw(column).trim().to_owned()
    }

    fn optional(&self, column: &str) -> Option<String> {
        Some(self.get(column)).filter(|value| !value.is_empty())
    }
}

/// One row per request, the first text kept where `E07T` holds several.
fn read_requests(result: &QueryResult) -> Vec<FoundRequest> {
    let rows = Rows::new(result);
    let mut requests: Vec<FoundRequest> = Vec::new();
    for row in rows.each() {
        let number = row.get("TRKORR");
        if let Some(known) = requests.iter_mut().find(|request| request.number == number) {
            known.description = known.description.take().or_else(|| row.optional("AS4TEXT"));
            continue;
        }
        requests.push(FoundRequest {
            request_type: type_name(&row.get("TRFUNCTION")),
            status: status_name(&row.get("TRSTATUS")),
            owner: row.get("AS4USER"),
            changed_at: timestamp(&row.get("AS4DATE"), &row.get("AS4TIME")),
            description: row.optional("AS4TEXT"),
            target: row.optional("TARSYSTEM"),
            tasks: Vec::new(),
            objects: Vec::new(),
            number,
        });
    }
    requests
}

fn attach_tasks(requests: &mut [FoundRequest], result: &QueryResult) {
    let rows = Rows::new(result);
    for row in rows.each() {
        let Some(request) = requests
            .iter_mut()
            .find(|request| request.number == row.get("STRKORR"))
        else {
            continue;
        };
        let number = row.get("TRKORR");
        if let Some(known) = request.tasks.iter_mut().find(|task| task.number == number) {
            known.description = known.description.take().or_else(|| row.optional("AS4TEXT"));
            continue;
        }
        request.tasks.push(FoundTask {
            task_type: type_name(&row.get("TRFUNCTION")),
            status: status_name(&row.get("TRSTATUS")),
            owner: row.get("AS4USER"),
            description: row.optional("AS4TEXT"),
            number,
        });
    }
}

fn attach_objects(requests: &mut [FoundRequest], result: &QueryResult) {
    let rows = Rows::new(result);
    for row in rows.each() {
        let recorded_in = row.get("TRKORR");
        let parent = row.get("STRKORR");
        let Some(request) = requests
            .iter_mut()
            .find(|request| request.number == recorded_in || request.number == parent)
        else {
            continue;
        };
        request.objects.push(FoundObject {
            recorded_in,
            program_id: row.get("PGMID"),
            object_type: row.get("OBJECT"),
            name: row.get("OBJ_NAME"),
        });
    }
}

/// What a `TRFUNCTION` code means, the code itself where it is none of these.
pub(super) fn type_name(code: &str) -> String {
    match code {
        "K" => "workbench",
        "W" => "customizing",
        "T" => "copies",
        "S" => "development",
        "R" => "repair",
        "Q" => "customizing task",
        "X" => "unclassified",
        other => other,
    }
    .to_owned()
}

fn status_name(code: &str) -> String {
    match code {
        "D" | "L" => "modifiable",
        "O" => "releasing",
        "R" | "N" => "released",
        other => other,
    }
    .to_owned()
}

pub(super) fn timestamp(date: &str, time: &str) -> String {
    match (date.get(0..4), date.get(4..6), date.get(6..8)) {
        (Some(year), Some(month), Some(day)) if date.len() == 8 => {
            let time = match (time.get(0..2), time.get(2..4), time.get(4..6)) {
                (Some(hour), Some(minute), Some(second)) if time.len() == 6 => {
                    format!(" {hour}:{minute}:{second}")
                }
                _ => String::new(),
            };
            format!("{year}-{month}-{day}{time}")
        }
        _ => date.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn search() -> RequestSearch {
        RequestSearch {
            owner: None,
            object: None,
            text: None,
            request_type: None,
            status: StatusFilter::Any,
            limit: 50,
        }
    }

    #[test]
    fn an_exact_name_also_matches_its_parts() {
        let condition = object_condition("CLAS:zcl_sample").unwrap();
        assert_eq!(
            condition,
            "( e~obj_name = 'ZCL_SAMPLE' OR e~obj_name LIKE 'ZCL#_SAMPLE %' ESCAPE '#' \
             OR e~obj_name LIKE 'ZCL#_SAMPLE=%' ESCAPE '#' ) \
             AND ( e~pgmid <> 'R3TR' OR e~object = 'CLAS' )"
        );
    }

    #[test]
    fn a_pattern_is_matched_as_given() {
        assert_eq!(
            object_condition("ZSAMPLE*").unwrap(),
            "e~obj_name LIKE 'ZSAMPLE%' ESCAPE '#'"
        );
    }

    #[test]
    fn types_map_to_what_the_transport_records() {
        assert!(
            object_condition("FUNC:Z_SAMPLE")
                .unwrap()
                .ends_with("AND e~pgmid = 'LIMU' AND e~object = 'FUNC'")
        );
        assert!(
            object_condition("STRU:ZSAMPLE_S")
                .unwrap()
                .ends_with("e~object = 'TABL' )")
        );
        assert!(
            object_condition("TABU:ZSAMPLE_T")
                .unwrap()
                .ends_with("e~object = 'TABU' )")
        );
        assert!(matches!(
            object_condition("NOT_A_TYPE:ZSAMPLE"),
            Err(TransportSearchError::InvalidType(_))
        ));
        assert!(matches!(
            object_condition("ZSAMPLE'X"),
            Err(TransportSearchError::InvalidName(_))
        ));
    }

    #[test]
    fn text_is_a_substring_unless_it_has_a_wildcard() {
        assert_eq!(text_pattern("deploy_1"), "%DEPLOY#_1%");
        assert_eq!(text_pattern("/ui5/RA/*"), "/UI5/RA/%");
        assert_eq!(text_pattern("it's"), "%IT''S%");
    }

    #[test]
    fn a_listing_reads_requests_owned_directly_or_through_a_task() {
        let query = requests_query(
            &RequestSearch {
                owner: Some("developer".to_owned()),
                request_type: Some(RequestType::Customizing),
                status: StatusFilter::Modifiable,
                ..search()
            },
            None,
        );
        assert!(query.contains("h~trfunction IN ('W')"), "{query}");
        assert!(query.contains("h~trstatus IN ('D', 'L')"), "{query}");
        assert!(
            query.contains(
                "( h~as4user = 'DEVELOPER' OR h~trkorr IN ( SELECT strkorr FROM e070 WHERE as4user = 'DEVELOPER' ) )"
            ),
            "{query}"
        );
    }

    #[test]
    fn every_request_type_is_listed_without_a_filter() {
        let query = requests_query(&search(), None);
        assert!(query.contains("h~trfunction IN ('K', 'W', 'T')"), "{query}");
        assert!(!query.contains("h~trstatus IN"), "{query}");
    }

    #[test]
    fn dates_read_as_timestamps() {
        assert_eq!(timestamp("20261114", "211512"), "2026-11-14 21:15:12");
        assert_eq!(timestamp("20261114", ""), "2026-11-14");
        assert_eq!(timestamp("", ""), "");
    }
}
