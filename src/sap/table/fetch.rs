use reqwest::header::{HeaderMap, HeaderValue};

use super::{
    TableColumn, TableDataResult, TableError, TableFieldMetadata, TableMetadata, TableQueryError,
    TableQueryErrorKind,
    error::{classify_query_error, closest_names},
    parse_table_data,
    statement::{QuerySource, candidate_sources, column_qualifier, query_sources},
};
use crate::sap::{
    adt_version::AdtVersion,
    client::{SapClient, SapClientError},
    ddic_fields::{DdicFieldsError, read_field_list},
};

const DDIC_PREVIEW_PATH: &str = "/sap/bc/adt/datapreview/ddic";
const FREESTYLE_PREVIEW_PATH: &str = "/sap/bc/adt/datapreview/freestyle";
/// The most rows one page returns.
const MAX_PAGE_ROWS: usize = 5_000;
/// The furthest row a page can end at. A page is cut from every row before it,
/// so a deep one costs what reading from the start would: 100,000 rows of 15
/// columns are 73 MB.
const MAX_REACH_ROWS: usize = 100_000;
/// The most tables a failed query's diagnosis reads fields for.
const MAX_DIAGNOSED_SOURCES: usize = 4;

const SQL_BREAK_KEYWORDS: [&str; 13] = [
    "INNER JOIN",
    "LEFT OUTER JOIN",
    "LEFT JOIN",
    "RIGHT OUTER JOIN",
    "RIGHT JOIN",
    "FULL OUTER JOIN",
    "CROSS JOIN",
    "FROM",
    "WHERE",
    "GROUP BY",
    "HAVING",
    "ORDER BY",
    "UNION",
];

/// Options for fetching a locally paged table-data preview.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableDataOptions {
    pub fields: Vec<String>,
    pub where_clause: Option<String>,
    pub offset: usize,
    pub limit: usize,
}

impl Default for TableDataOptions {
    fn default() -> Self {
        Self {
            fields: Vec::new(),
            where_clause: None,
            offset: 0,
            limit: 100,
        }
    }
}

/// Options for running a complete, locally paged `OpenSQL` query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryOptions {
    pub offset: usize,
    pub limit: usize,
}

impl Default for QueryOptions {
    fn default() -> Self {
        Self {
            offset: 0,
            limit: 100,
        }
    }
}

/// Options for fetching combined table metadata.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TableMetadataOptions {
    /// Run an additional accurate `COUNT(*)` query.
    pub include_row_count: bool,
}

/// Fetches a table's recorded field list.
///
/// The field list carries everything the table commands report — key flag,
/// data element, DDIC type, runtime type, length and description — so no data
/// preview is involved. `object show` reads the same list.
///
/// # Errors
///
/// Returns [`TableError`] when validation, session setup, the SAP request, or
/// response parsing fails.
pub async fn get_table_metadata(
    sap: &mut SapClient,
    entity: &str,
    options: &TableMetadataOptions,
) -> Result<TableMetadata, TableError> {
    let entity = validate_entity_name(entity)?;
    sap.establish_csrf_session().await?;

    let fields = get_entity_fields(sap, &entity).await?;
    let total_rows = get_optional_row_count(sap, &entity, options.include_row_count).await?;

    Ok(TableMetadata {
        entity: entity.to_ascii_lowercase(),
        total_rows,
        fields,
    })
}

/// Reads the fields SAP records for one entity, appends and includes
/// flattened, for a caller that wants them alongside a data read.
///
/// # Errors
///
/// Returns [`TableError`] when validation, session setup, the SAP request, or
/// response parsing fails.
pub async fn get_table_fields(
    sap: &mut SapClient,
    entity: &str,
) -> Result<Vec<TableFieldMetadata>, TableError> {
    let entity = validate_entity_name(entity)?;
    sap.establish_csrf_session().await?;
    get_entity_fields(sap, &entity).await
}

/// Reads the fields SAP records for one entity, appends and includes flattened.
async fn get_entity_fields(
    sap: &mut SapClient,
    entity: &str,
) -> Result<Vec<TableFieldMetadata>, TableError> {
    let list = read_field_list(sap, entity, AdtVersion::Active)
        .await
        .map_err(|error| field_list_error(entity, error))?;
    Ok(list.fields.into_iter().map(Into::into).collect())
}

/// Keeps the table commands' own error vocabulary rather than leaking the
/// shared reader's.
fn field_list_error(entity: &str, error: DdicFieldsError) -> TableError {
    match error {
        DdicFieldsError::Query(error) => error,
        DdicFieldsError::NoFields { .. } => TableError::EntityFieldsMissing {
            entity: entity.to_owned(),
        },
        DdicFieldsError::TooManyFields { limit, .. } => TableError::FieldListTruncated {
            entity: entity.to_owned(),
            limit,
        },
        DdicFieldsError::Unreadable { .. } => TableError::FieldListUnreadable {
            entity: entity.to_owned(),
        },
    }
}

async fn get_optional_row_count(
    sap: &SapClient,
    entity: &str,
    include_row_count: bool,
) -> Result<Option<u64>, TableError> {
    if !include_row_count {
        return Ok(None);
    }

    get_table_row_count(sap, entity).await.map(Some)
}

async fn get_table_row_count(sap: &SapClient, entity: &str) -> Result<u64, TableError> {
    let query = fit_sql_lines(&format!("SELECT COUNT(*) AS ROW_COUNT FROM {entity}"))?;
    let xml = post_freestyle_preview(sap, &query, 1).await?;
    let result = parse_table_data(&xml)?;
    extract_count(&result).ok_or(TableError::CountMissing)
}

/// Fetches table data through the appropriate SAP ADT preview endpoint.
///
/// An unfiltered request uses the inexpensive DDIC endpoint. A request with
/// fields or a WHERE clause uses the freestyle endpoint. Because SAP has no
/// offset parameter, this requests `offset + limit` rows and applies the
/// requested page locally.
///
/// The unfiltered path concurrently requests an accurate row count. Filtered
/// simple queries concurrently request DDIC column metadata. These enrichment
/// requests are best-effort and never replace an otherwise valid preview with
/// an error.
///
/// # Errors
///
/// Returns [`TableError`] when input validation, the SAP request, or XML
/// parsing fails.
pub async fn get_table_data(
    sap: &mut SapClient,
    entity: &str,
    options: &TableDataOptions,
) -> Result<TableDataResult, TableError> {
    let entity = validate_entity_name(entity)?;
    let row_count = preview_row_count(options.offset, options.limit)?;
    sap.establish_csrf_session().await?;

    let mut result = if options.fields.is_empty()
        && options
            .where_clause
            .as_deref()
            .is_none_or(|value| value.trim().is_empty())
    {
        let (preview, count) = tokio::join!(
            post_ddic_preview(sap, &entity, row_count),
            get_table_row_count(sap, &entity),
        );

        let mut result = parse_table_data(&preview?)?;
        if let Ok(total_rows) = count {
            result.total_rows = Some(total_rows);
        }
        result
    } else {
        let query = build_simple_query(&entity, &options.fields, options.where_clause.as_deref())?;
        let query = fit_sql_lines(&query)?;
        let (preview, metadata) = tokio::join!(
            post_freestyle_preview(sap, &query, row_count),
            post_ddic_preview(sap, &entity, 1),
        );

        let metadata_result = metadata
            .ok()
            .and_then(|metadata_xml| parse_table_data(&metadata_xml).ok());
        let mut result = match preview {
            Ok(preview_xml) => parse_table_data(&preview_xml)?,
            Err(error) => {
                let columns = metadata_result
                    .as_ref()
                    .map_or(&[][..], |metadata| metadata.columns.as_slice());
                return Err(classify_query_error(error, columns, Some(&entity)));
            }
        };
        if let Some(metadata_result) = metadata_result {
            merge_column_metadata(&mut result.columns, &metadata_result.columns);
        }
        result
    };

    apply_local_page(&mut result, options.offset, options.limit);
    Ok(result)
}

/// One page of a caller's statement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryResult {
    pub executed_query: Option<String>,
    pub columns: Vec<TableColumn>,
    pub rows: Vec<Vec<String>>,
    /// The rows the statement returns, counted. `None` when there are more
    /// than were fetched, since SAP's own figure is not that count.
    pub total_rows: Option<u64>,
    /// More rows follow this page.
    pub more_rows: bool,
    /// SAP's `totalRows`: what the statement matches before it is collapsed.
    /// It is the row count for a plain select, the one row of an aggregate
    /// counts every matched row, and `DISTINCT` counts the duplicates.
    pub sap_matched_rows: Option<u64>,
}

/// Runs a complete caller-supplied `OpenSQL` SELECT through SAP's freestyle
/// preview endpoint and applies local paging.
///
/// One row past the page is fetched, so whether more follow, and the total
/// when none do, are counted rather than taken from SAP.
///
/// # Errors
///
/// Returns [`TableError`] when validation, the SAP request, or XML parsing
/// fails.
pub async fn run_query(
    sap: &mut SapClient,
    query: &str,
    options: &QueryOptions,
) -> Result<QueryResult, TableError> {
    let query = validate_full_query(query)?;
    let page_end = preview_row_count(options.offset, options.limit)?;
    sap.establish_csrf_session().await?;
    let xml = post_freestyle_preview(sap, &fit_sql_lines(query)?, page_end + 1)
        .await
        .map_err(|error| classify_query_error(error, &[], None))?;
    Ok(page_query_result(
        parse_table_data(&xml)?,
        options.offset,
        options.limit,
    ))
}

fn page_query_result(result: TableDataResult, offset: usize, limit: usize) -> QueryResult {
    let fetched = result.rows.len();
    let more_rows = fetched > offset.saturating_add(limit);
    QueryResult {
        executed_query: result.executed_query,
        columns: result.columns,
        rows: result.rows.into_iter().skip(offset).take(limit).collect(),
        total_rows: (!more_rows).then_some(fetched as u64),
        more_rows,
        sap_matched_rows: result.total_rows,
    }
}

/// [`run_query`] for a statement the caller wrote: a refusal SAP explains
/// poorly is diagnosed from the statement and the fields of its tables.
///
/// # Errors
///
/// As [`run_query`].
pub async fn run_caller_query(
    sap: &mut SapClient,
    query: &str,
    options: &QueryOptions,
) -> Result<QueryResult, TableError> {
    let mut error = match run_query(sap, query, options).await {
        Ok(result) => return Ok(result),
        Err(error) => error,
    };
    if let TableError::Query {
        query: diagnosis, ..
    } = &mut error
    {
        diagnose_query_error(sap, query, diagnosis).await;
    }
    Err(error)
}

/// Adds what SAP's message leaves out, from the statement and the fields of
/// the tables it reads. Runs only after a refusal; a field read that fails just
/// leaves the error as SAP put it.
async fn diagnose_query_error(sap: &mut SapClient, statement: &str, error: &mut TableQueryError) {
    let sources = query_sources(statement);
    let Some(identifier) = error.identifier.clone() else {
        return;
    };
    match error.kind {
        TableQueryErrorKind::UnknownAlias => {
            error.suggestions = sources
                .iter()
                .map(|source| source.reference().to_owned())
                .collect();
        }
        TableQueryErrorKind::UnknownColumn => {
            let qualifier = column_qualifier(statement, &identifier);
            let candidates = candidate_sources(&sources, qualifier.as_deref());
            let fields = read_source_fields(sap, &candidates).await;
            if fields.is_empty() {
                return;
            }
            let qualify = candidates.len() > 1;
            error.suggestions = closest_names(
                &identifier,
                fields.iter().flat_map(|(source, fields)| {
                    fields.iter().map(move |field| {
                        let name = field.name.to_ascii_uppercase();
                        let label = if qualify {
                            format!("{}~{name}", source.reference())
                        } else {
                            name
                        };
                        (field.name.as_str(), label)
                    })
                }),
            );
            if let [(source, _)] = fields.as_slice() {
                error.entity = Some(source.name.clone());
            }
        }
        TableQueryErrorKind::AmbiguousColumn => {
            let fields = read_source_fields(sap, &sources.iter().collect::<Vec<_>>()).await;
            error.suggestions = fields
                .iter()
                .filter(|(_, fields)| has_field(fields, &identifier))
                .map(|(source, _)| format!("{}~{identifier}", source.reference()))
                .collect();
        }
        TableQueryErrorKind::TypeMismatch => {
            let qualifier = column_qualifier(statement, &identifier);
            let candidates = candidate_sources(&sources, qualifier.as_deref());
            error.column_type = read_source_fields(sap, &candidates)
                .await
                .iter()
                .flat_map(|(_, fields)| fields)
                .find(|field| field.name.eq_ignore_ascii_case(&identifier))
                .and_then(describe_type);
        }
        TableQueryErrorKind::InvalidSyntax
        | TableQueryErrorKind::UnknownSource
        | TableQueryErrorKind::ClientFieldInJoin
        | TableQueryErrorKind::MissingGroupBy => {}
    }
}

/// The fields of each source that could be read, up to a small cap.
async fn read_source_fields<'a>(
    sap: &mut SapClient,
    sources: &[&'a QuerySource],
) -> Vec<(&'a QuerySource, Vec<TableFieldMetadata>)> {
    let mut read = Vec::new();
    for source in sources.iter().take(MAX_DIAGNOSED_SOURCES) {
        if let Ok(fields) = get_entity_fields(sap, &source.name).await {
            read.push((*source, fields));
        }
    }
    read
}

fn has_field(fields: &[TableFieldMetadata], name: &str) -> bool {
    fields
        .iter()
        .any(|field| field.name.eq_ignore_ascii_case(name))
}

fn describe_type(field: &TableFieldMetadata) -> Option<String> {
    let kind = field.col_type.as_ref().or(field.sap_type.as_ref())?;
    Some(
        field
            .length
            .map_or_else(|| kind.clone(), |length| format!("{kind}, length {length}")),
    )
}

async fn post_ddic_preview(
    sap: &SapClient,
    entity: &str,
    row_count: usize,
) -> Result<String, SapClientError> {
    let row_count = row_count.to_string();
    let query = [
        ("rowNumber", row_count.as_str()),
        ("ddicEntityName", entity),
    ];
    sap.post_text_read_only(DDIC_PREVIEW_PATH, &query, None, HeaderMap::new())
        .await
}

async fn post_freestyle_preview(
    sap: &SapClient,
    statement: &str,
    row_count: usize,
) -> Result<String, SapClientError> {
    let row_count = row_count.to_string();
    let query = [("rowNumber", row_count.as_str()), ("dataAging", "true")];
    let mut headers = HeaderMap::new();
    headers.insert(
        "Content-Type",
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    sap.post_text_read_only(FREESTYLE_PREVIEW_PATH, &query, Some(statement), headers)
        .await
}

fn extract_count(result: &TableDataResult) -> Option<u64> {
    let count_index = result
        .columns
        .iter()
        .position(|column| column.name.eq_ignore_ascii_case("ROW_COUNT"))
        .or_else(|| (result.columns.len() == 1).then_some(0))?;
    result.rows.first()?.get(count_index)?.trim().parse().ok()
}

fn merge_column_metadata(columns: &mut [TableColumn], metadata: &[TableColumn]) {
    for column in columns {
        let Some(source) = metadata
            .iter()
            .find(|candidate| candidate.name.eq_ignore_ascii_case(&column.name))
        else {
            continue;
        };

        if source.sap_type.is_some() {
            column.sap_type.clone_from(&source.sap_type);
        }
        if source.col_type.is_some() {
            column.col_type.clone_from(&source.col_type);
        }
        if source.length.is_some() {
            column.length = source.length;
        }
        if source.description.is_some() {
            column.description.clone_from(&source.description);
        }
    }
}

fn preview_row_count(offset: usize, limit: usize) -> Result<usize, TableError> {
    if limit > MAX_PAGE_ROWS {
        return Err(TableError::PageTooLarge {
            limit,
            maximum: MAX_PAGE_ROWS,
        });
    }
    let page_end = offset.saturating_add(limit);
    if page_end > MAX_REACH_ROWS {
        return Err(TableError::PageOutOfReach {
            page_end,
            maximum: MAX_REACH_ROWS,
        });
    }
    Ok(page_end.max(1))
}

fn apply_local_page(result: &mut TableDataResult, offset: usize, limit: usize) {
    result.rows = std::mem::take(&mut result.rows)
        .into_iter()
        .skip(offset)
        .take(limit)
        .collect();
}

fn build_simple_query(
    entity: &str,
    fields: &[String],
    where_clause: Option<&str>,
) -> Result<String, TableError> {
    let entity = validate_entity_name(entity)?;
    let fields = validate_field_names(fields, &entity)?;
    let select_list = if fields.is_empty() {
        "*".to_owned()
    } else {
        fields.join(", ")
    };

    let mut sql = format!("SELECT {select_list} FROM {entity}");
    if let Some(where_clause) = where_clause
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        if where_clause.contains(';') {
            return Err(TableError::WhereContainsSemicolon);
        }
        sql.push_str(" WHERE ");
        sql.push_str(&pad_abap_tokens(where_clause));
    }
    Ok(sql)
}

fn validate_entity_name(name: &str) -> Result<String, TableError> {
    let trimmed = name.trim();
    let valid = !trimmed.is_empty()
        && trimmed.chars().all(|character| {
            character.is_ascii_alphanumeric() || character == '_' || character == '/'
        });
    if valid {
        Ok(trimmed.to_ascii_uppercase())
    } else {
        Err(TableError::InvalidEntityName(name.to_owned()))
    }
}

fn validate_field_names(fields: &[String], entity: &str) -> Result<Vec<String>, TableError> {
    fields
        .iter()
        .map(String::as_str)
        .map(str::trim)
        .filter(|field| !field.is_empty())
        .map(|field| {
            if field
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || character == '_')
            {
                Ok(field.to_ascii_uppercase())
            } else {
                Err(TableError::InvalidFieldName {
                    entity: entity.to_owned(),
                    field: field.to_owned(),
                })
            }
        })
        .collect()
}

fn validate_full_query(query: &str) -> Result<&str, TableError> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Err(TableError::QueryRequired);
    }
    if trimmed.contains(';') {
        return Err(TableError::QueryContainsSemicolon);
    }
    let Some(prefix) = trimmed.get(.."SELECT".len()) else {
        return Err(TableError::QueryMustBeSelect);
    };
    let remainder = &trimmed["SELECT".len()..];
    if !prefix.eq_ignore_ascii_case("SELECT")
        || remainder.trim().is_empty()
        || !remainder.chars().next().is_some_and(char::is_whitespace)
    {
        return Err(TableError::QueryMustBeSelect);
    }
    Ok(trimmed)
}

/// The longest statement line SAP accepts, in characters. One more and SAP
/// cuts the line wherever it falls, inside a literal or a keyword.
const MAX_SQL_LINE: usize = 255;

/// A statement as SAP accepts it: a line per clause, and any line still too
/// long broken at its last blank, or just after its last comma, outside a
/// literal. Never just after an opening parenthesis without a blank: ABAP
/// wants blanks on both sides of a parenthesis or on neither, and a line break
/// counts as one.
fn fit_sql_lines(sql: &str) -> Result<String, TableError> {
    let mut lines = Vec::new();
    for line in break_sql_lines(sql).split('\n') {
        wrap_sql_line(line, &mut lines)?;
    }
    Ok(lines.join("\n"))
}

fn wrap_sql_line(line: &str, lines: &mut Vec<String>) -> Result<(), TableError> {
    let mut rest = line;
    while rest.chars().count() > MAX_SQL_LINE {
        let mut quote = None;
        let mut cut = None;
        for (count, (byte, character)) in rest.char_indices().enumerate().take(MAX_SQL_LINE + 1) {
            match quote {
                Some(open) if character == open => quote = None,
                None if character == '\'' || character == '`' => quote = Some(character),
                None if character.is_whitespace() => {
                    cut = Some((byte, byte + character.len_utf8()));
                }
                None if character == ',' && count < MAX_SQL_LINE => {
                    cut = Some((byte + 1, byte + 1));
                }
                Some(_) | None => {}
            }
        }
        let Some((end, start)) = cut else {
            return Err(TableError::QueryLineTooLong {
                length: rest.chars().count(),
                excerpt: rest.chars().take(60).collect(),
            });
        };
        let kept = rest[..end].trim_end();
        if !kept.is_empty() {
            lines.push(kept.to_owned());
        }
        rest = rest[start..].trim_start();
    }
    lines.push(rest.to_owned());
    Ok(())
}

fn break_sql_lines(sql: &str) -> String {
    let mut out = String::with_capacity(sql.len() + 16);
    let mut index = 0;
    let mut in_quote = false;

    while index < sql.len() {
        let Some(character) = sql[index..].chars().next() else {
            break;
        };
        let character_len = character.len_utf8();

        if character == '\'' {
            out.push(character);
            index += character_len;
            if in_quote && sql[index..].starts_with('\'') {
                out.push('\'');
                index += '\''.len_utf8();
            } else {
                in_quote = !in_quote;
            }
            continue;
        }

        if !in_quote && character.is_whitespace() {
            let whitespace_start = index;
            index += character_len;
            while index < sql.len() {
                let Some(next) = sql[index..].chars().next() else {
                    break;
                };
                if !next.is_whitespace() {
                    break;
                }
                index += next.len_utf8();
            }

            if starts_with_break_keyword(&sql[index..]) {
                if !out.is_empty() && !out.ends_with('\n') {
                    out.push('\n');
                }
            } else {
                out.push_str(&sql[whitespace_start..index]);
            }
            continue;
        }

        out.push(character);
        index += character_len;
    }

    out
}

fn starts_with_break_keyword(value: &str) -> bool {
    SQL_BREAK_KEYWORDS
        .iter()
        .any(|keyword| matches_keyword(value, keyword))
}

fn matches_keyword(mut value: &str, keyword: &str) -> bool {
    for (index, word) in keyword.split(' ').enumerate() {
        if index > 0 {
            let trimmed = value.trim_start();
            if trimmed.len() == value.len() {
                return false;
            }
            value = trimmed;
        }

        let Some(candidate) = value.get(..word.len()) else {
            return false;
        };
        if !candidate.eq_ignore_ascii_case(word) {
            return false;
        }
        value = &value[word.len()..];
    }

    value
        .chars()
        .next()
        .is_none_or(|character| !is_identifier_char(character))
}

fn pad_abap_tokens(where_clause: &str) -> String {
    let mut out = String::with_capacity(where_clause.len() + 16);
    let mut in_quote = false;
    let mut chars = where_clause.chars().peekable();

    while let Some(character) = chars.next() {
        if character == '\'' {
            if in_quote && chars.peek() == Some(&'\'') {
                chars.next();
                out.push_str("''");
                continue;
            }
            in_quote = !in_quote;
            out.push('\'');
            continue;
        }

        if in_quote {
            out.push(character);
            continue;
        }

        match character {
            character if character.is_whitespace() => push_token_space(&mut out),
            '(' => {
                let previous_word = trailing_identifier(&out);
                let is_function_call =
                    !previous_word.is_empty() && !is_grouping_keyword(previous_word);
                if is_function_call {
                    trim_token_space(&mut out);
                } else {
                    push_token_space(&mut out);
                }
                out.push('(');
                push_token_space(&mut out);
            }
            ')' => {
                push_token_space(&mut out);
                out.push(')');
                push_token_space(&mut out);
            }
            '<' => {
                push_token_space(&mut out);
                out.push('<');
                if matches!(chars.peek(), Some('=' | '>'))
                    && let Some(next) = chars.next()
                {
                    out.push(next);
                }
                push_token_space(&mut out);
            }
            '>' => {
                push_token_space(&mut out);
                out.push('>');
                if chars.peek() == Some(&'=')
                    && let Some(next) = chars.next()
                {
                    out.push(next);
                }
                push_token_space(&mut out);
            }
            '=' => {
                push_token_space(&mut out);
                out.push('=');
                push_token_space(&mut out);
            }
            _ => out.push(character),
        }
    }

    trim_token_space(&mut out);
    out
}

const fn is_identifier_char(character: char) -> bool {
    character.is_ascii_alphanumeric() || character == '_'
}

fn trailing_identifier(value: &str) -> &str {
    let trimmed = value.trim_end();
    let start = trimmed
        .char_indices()
        .rev()
        .find_map(|(index, character)| {
            (!is_identifier_char(character)).then_some(index + character.len_utf8())
        })
        .unwrap_or(0);
    &trimmed[start..]
}

fn is_grouping_keyword(word: &str) -> bool {
    ["ALL", "AND", "ANY", "EXISTS", "IN", "NOT", "OR"]
        .iter()
        .any(|keyword| word.eq_ignore_ascii_case(keyword))
}

fn push_token_space(out: &mut String) {
    if !out.is_empty() && !out.ends_with(' ') {
        out.push(' ');
    }
}

fn trim_token_space(out: &mut String) {
    while out.ends_with(' ') {
        out.pop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fetched(rows: usize, sap_total: u64) -> TableDataResult {
        TableDataResult {
            entity: None,
            executed_query: None,
            total_rows: Some(sap_total),
            columns: Vec::new(),
            rows: (0..rows).map(|row| vec![row.to_string()]).collect(),
        }
    }

    #[test]
    fn a_result_that_fits_is_counted_not_taken_from_sap() {
        // COUNT(*): one row, while SAP counts the 21 it matched.
        let count = page_query_result(fetched(1, 21), 0, 100);
        assert_eq!((count.total_rows, count.more_rows), (Some(1), false));
        assert_eq!(count.sap_matched_rows, Some(21));
        // A count of nothing is still one row.
        assert_eq!(page_query_result(fetched(1, 0), 0, 100).total_rows, Some(1));
        // A page filled exactly, with no row past it, is the whole result.
        let exact = page_query_result(fetched(10, 3544), 0, 10);
        assert_eq!((exact.total_rows, exact.more_rows), (Some(10), false));
        let tail = page_query_result(fetched(23, 23), 20, 5);
        assert_eq!((tail.rows.len(), tail.total_rows), (3, Some(23)));
    }

    #[test]
    fn a_row_past_the_page_means_more_and_no_total() {
        // DISTINCT: SAP's figure counts the duplicates.
        let distinct = page_query_result(fetched(11, 3544), 0, 10);
        assert_eq!(distinct.rows.len(), 10);
        assert_eq!((distinct.total_rows, distinct.more_rows), (None, true));
        assert_eq!(distinct.sap_matched_rows, Some(3544));
    }
    use crate::reportable_error::ReportableError;

    #[test]
    fn builds_a_star_query_with_no_fields_or_where() {
        let sql = build_simple_query("ztable", &[], None).unwrap();
        assert_eq!(sql, "SELECT * FROM ZTABLE");
    }

    #[test]
    fn builds_a_field_list_query_with_a_padded_where_clause() {
        let fields = vec!["id".to_owned(), "status".to_owned()];
        let sql = build_simple_query("ztable", &fields, Some("STATUS='OPEN'")).unwrap();
        assert_eq!(sql, "SELECT ID, STATUS FROM ZTABLE WHERE STATUS = 'OPEN'");
    }

    #[test]
    fn filters_out_blank_field_entries_from_a_stray_comma() {
        let fields = vec![
            "ID".to_owned(),
            String::new(),
            "  ".to_owned(),
            "STATUS".to_owned(),
        ];
        let sql = build_simple_query("ztable", &fields, None).unwrap();
        assert_eq!(sql, "SELECT ID, STATUS FROM ZTABLE");
    }

    #[test]
    fn treats_a_blank_where_clause_as_absent() {
        let sql = build_simple_query("ztable", &[], Some("   ")).unwrap();
        assert_eq!(sql, "SELECT * FROM ZTABLE");
    }

    #[test]
    fn rejects_invalid_simple_query_inputs() {
        assert_eq!(
            build_simple_query("ztable; drop", &[], None)
                .unwrap_err()
                .code(),
            "invalid_table_entity_name"
        );
        assert_eq!(
            build_simple_query("ztable", &["ID; DROP TABLE".to_owned()], None)
                .unwrap_err()
                .code(),
            "invalid_table_field_name"
        );
        assert_eq!(
            build_simple_query("ztable", &[], Some("STATUS='OPEN'; SELECT *"))
                .unwrap_err()
                .code(),
            "where_contains_semicolon"
        );
    }

    #[test]
    fn validates_full_select_queries() {
        assert_eq!(
            validate_full_query("  select * from zdemo  ").unwrap(),
            "select * from zdemo"
        );
        assert_eq!(
            validate_full_query(" ").unwrap_err().code(),
            "table_query_required"
        );
        assert_eq!(
            validate_full_query("DELETE FROM zdemo").unwrap_err().code(),
            "table_query_must_be_select"
        );
        assert_eq!(
            validate_full_query("SELECT * FROM zdemo;")
                .unwrap_err()
                .code(),
            "table_query_contains_semicolon"
        );
    }

    #[test]
    fn breaks_sql_lines_before_clauses_but_not_inside_literals() {
        let sql = "SELECT ID FROM ZDEMO WHERE NOTE = 'FROM WHERE' ORDER   BY ID";
        assert_eq!(
            break_sql_lines(sql),
            "SELECT ID\nFROM ZDEMO\nWHERE NOTE = 'FROM WHERE'\nORDER   BY ID"
        );
    }

    fn longest_line(sql: &str) -> usize {
        sql.split('\n')
            .map(|line| line.chars().count())
            .max()
            .unwrap_or(0)
    }

    fn without_whitespace(sql: &str) -> String {
        sql.chars().filter(|c| !c.is_whitespace()).collect()
    }

    #[test]
    fn wraps_a_long_clause_at_blanks_and_keeps_every_token() {
        let likes = (0..30)
            .map(|i| format!("tabname LIKE 'T{i:03}%'"))
            .collect::<Vec<_>>()
            .join(" OR ");
        let sql = format!("SELECT tabname FROM dd02l WHERE as4local = 'A' AND ( {likes} )");

        let fitted = fit_sql_lines(&sql).unwrap();

        assert!(longest_line(&fitted) <= MAX_SQL_LINE, "{fitted}");
        assert_eq!(without_whitespace(&fitted), without_whitespace(&sql));
    }

    #[test]
    fn wraps_a_list_written_without_blanks_after_its_commas() {
        let list = (0..40)
            .map(|i| format!("'{i:030}'"))
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!("SELECT * FROM usobhash WHERE name IN ({list})");

        let fitted = fit_sql_lines(&sql).unwrap();

        assert!(longest_line(&fitted) <= MAX_SQL_LINE, "{fitted}");
        assert_eq!(without_whitespace(&fitted), without_whitespace(&sql));
        // A break straight after the parenthesis would add a blank on one side
        // only, which ABAP refuses.
        assert!(!fitted.contains("(\n"), "{fitted}");
        for line in fitted.lines().skip(3) {
            assert!(line.starts_with('\''), "{line}");
        }
    }

    #[test]
    fn never_breaks_inside_a_literal() {
        let literal = format!("'{}'", "A, B ".repeat(40).trim_end());
        let sql = format!(
            "SELECT id FROM zdemo WHERE {} note = {literal}",
            "x = 1 AND ".repeat(8)
        );

        let fitted = fit_sql_lines(&sql).unwrap();

        assert!(longest_line(&fitted) <= MAX_SQL_LINE, "{fitted}");
        assert!(fitted.contains(&literal), "{fitted}");
    }

    #[test]
    fn counts_characters_not_bytes() {
        let sql = format!("SELECT id FROM zdemo WHERE note = '{}'", "Ä".repeat(200));
        assert_eq!(fit_sql_lines(&sql).unwrap(), break_sql_lines(&sql));
    }

    #[test]
    fn refuses_a_stretch_with_nowhere_to_break() {
        let sql = format!("SELECT id FROM zdemo WHERE id=1{}", "AND(id=1)".repeat(40));
        let error = fit_sql_lines(&sql).unwrap_err();
        assert_eq!(error.code(), "table_query_line_too_long");
    }

    #[test]
    fn a_page_is_capped_by_its_size_and_by_its_reach() {
        let too_large = preview_row_count(0, 5_001).unwrap_err();
        assert_eq!(too_large.code(), "page_too_large");
        assert!(too_large.hint().unwrap().contains("--limit 5000"));

        assert_eq!(preview_row_count(4_950, 100).unwrap(), 5_050);
        assert_eq!(preview_row_count(95_000, 5_000).unwrap(), 100_000);
        let out_of_reach = preview_row_count(95_001, 5_000).unwrap_err();
        assert_eq!(out_of_reach.code(), "page_out_of_reach");
        assert!(out_of_reach.to_string().contains("100001"));
    }

    #[test]
    fn pads_abap_tokens_without_changing_literals() {
        assert_eq!(
            pad_abap_tokens("(STATUS='OPEN')AND(PRIORITY>=2)"),
            "( STATUS = 'OPEN' ) AND ( PRIORITY >= 2 )"
        );
        assert_eq!(pad_abap_tokens("NAME='O''BRIEN'"), "NAME = 'O''BRIEN'");
        assert_eq!(
            pad_abap_tokens("NAME='(two  spaces)'"),
            "NAME = '(two  spaces)'"
        );
    }

    #[test]
    fn keeps_function_calls_tight_and_keyword_parentheses_grouped() {
        assert_eq!(pad_abap_tokens("COUNT(x)"), "COUNT( x )");
        assert_eq!(pad_abap_tokens("ID IN(1,2)"), "ID IN ( 1,2 )");
        assert_eq!(
            pad_abap_tokens("NOT(COALESCE(SCORE,0)<10)"),
            "NOT ( COALESCE( SCORE,0 ) < 10 )"
        );
    }

    #[test]
    fn preserves_composite_comparison_operators() {
        assert_eq!(pad_abap_tokens("LOW<=VALUE"), "LOW <= VALUE");
        assert_eq!(pad_abap_tokens("HIGH>=VALUE"), "HIGH >= VALUE");
        assert_eq!(pad_abap_tokens("STATUS<>VALUE"), "STATUS <> VALUE");
    }

    #[test]
    fn token_padding_is_idempotent() {
        let once = pad_abap_tokens(" STATUS  =  'OPEN' ");
        assert_eq!(once, "STATUS = 'OPEN'");
        assert_eq!(pad_abap_tokens(&once), once);
    }

    #[test]
    fn merges_metadata_by_case_insensitive_column_name() {
        let mut columns = vec![TableColumn {
            name: "event_id".to_owned(),
            sap_type: None,
            col_type: None,
            length: None,
            description: Some("event_id".to_owned()),
        }];
        let metadata = vec![TableColumn {
            name: "EVENT_ID".to_owned(),
            sap_type: Some("N".to_owned()),
            col_type: Some("NUMC".to_owned()),
            length: Some(10),
            description: Some("Event ID".to_owned()),
        }];

        merge_column_metadata(&mut columns, &metadata);

        assert_eq!(columns[0].sap_type.as_deref(), Some("N"));
        assert_eq!(columns[0].col_type.as_deref(), Some("NUMC"));
        assert_eq!(columns[0].length, Some(10));
        assert_eq!(columns[0].description.as_deref(), Some("Event ID"));
    }
}
