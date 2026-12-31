//! Finding text in the source of named objects or a package.
//!
//! SAP's own source search needs a text index most systems lack, so each
//! source is read and matched here, line by line.

use futures::future::{join_all, try_join_all};
use regex::{Regex, RegexBuilder};
use thiserror::Error;

use super::{
    adt_version::AdtVersion,
    class_include::ClassInclude,
    client::SapClient,
    function_group::{group_of_part, parse_group_parts},
    object_source::{ObjectSourceError, listed_class_includes},
    package::{PackageError, PackageFailure, PackageItemsOptions, get_package_items},
    read_limit::ReadLimit,
    repository_kind::RepositoryKind,
};
use crate::reportable_error::{Report, ReportableError};
use crate::source_change::to_lf;

#[derive(Debug, Error)]
pub enum SourceGrepError {
    #[error("pattern '{pattern}' is not a valid regex: {reason}")]
    InvalidRegex { pattern: String, reason: String },
    #[error("nothing to search for")]
    NoTerms,
    #[error(transparent)]
    Package(#[from] PackageError),
}

impl ReportableError for SourceGrepError {
    fn report(&self) -> Report {
        match self {
            Self::InvalidRegex { .. } => Report::new("grep_regex_invalid").with_hint(
                "Drop --regex to match the text literally, or fix the pattern (Rust regex syntax).",
            ),
            Self::NoTerms => {
                Report::new("grep_no_terms").with_hint("Give at least one text to find.")
            }
            Self::Package(error) => error.report(),
        }
    }
}

/// What to find: any of several texts, literally unless `regex`.
#[derive(Debug, Clone)]
pub struct Pattern(Regex);

impl Pattern {
    /// # Errors
    ///
    /// Returns [`SourceGrepError`] for no terms or, with `regex`, a term that
    /// does not compile.
    pub fn new(
        terms: &[String],
        regex: bool,
        case_sensitive: bool,
    ) -> Result<Self, SourceGrepError> {
        if terms.iter().all(String::is_empty) {
            return Err(SourceGrepError::NoTerms);
        }
        if regex {
            for term in terms {
                Regex::new(term).map_err(|error| SourceGrepError::InvalidRegex {
                    pattern: term.clone(),
                    reason: error.to_string(),
                })?;
            }
        }
        let alternatives = terms
            .iter()
            .filter(|term| !term.is_empty())
            .map(|term| {
                if regex {
                    format!("(?:{term})")
                } else {
                    regex::escape(term)
                }
            })
            .collect::<Vec<_>>()
            .join("|");
        RegexBuilder::new(&alternatives)
            .case_insensitive(!case_sensitive)
            .build()
            .map(Self)
            .map_err(|error| SourceGrepError::InvalidRegex {
                pattern: terms.join(" "),
                reason: error.to_string(),
            })
    }

    fn is_match(&self, line: &str) -> bool {
        self.0.is_match(line)
    }
}

/// One matching line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineMatch {
    pub line: usize,
    pub text: String,
    /// The method, form, module or function the line is in, such as
    /// `METHOD LHC_ITEM=>VALIDATE`.
    pub block: Option<String>,
    /// The whole line is a comment.
    pub comment: bool,
    pub before: Vec<String>,
    pub after: Vec<String>,
}

/// Every line of `source` that matches, with `context` lines either side.
#[must_use]
pub fn match_lines(source: &str, pattern: &Pattern, context: usize) -> Vec<LineMatch> {
    let lines: Vec<&str> = source.lines().collect();
    let blocks = enclosing_blocks(&lines);
    lines
        .iter()
        .enumerate()
        .filter(|(_, line)| pattern.is_match(line))
        .map(|(index, line)| LineMatch {
            line: index + 1,
            text: (*line).to_owned(),
            block: blocks[index].clone(),
            comment: is_comment(line),
            before: lines[index.saturating_sub(context)..index]
                .iter()
                .map(|line| (*line).to_owned())
                .collect(),
            after: lines[(index + 1).min(lines.len())..(index + 1 + context).min(lines.len())]
                .iter()
                .map(|line| (*line).to_owned())
                .collect(),
        })
        .collect()
}

fn is_comment(line: &str) -> bool {
    line.starts_with('*') || line.trim_start().starts_with('"')
}

/// The block each line is in, from the statements that open and close one.
///
/// Only a statement at the start of a line counts, and only when a name
/// follows the keyword, so `PERFORM x`, `CALL METHOD x` and a field named
/// `method = …` open nothing. A block's closing line is still inside it. An
/// event block such as `START-OF-SELECTION` has no closing statement: it
/// runs until the next block or class opens.
fn enclosing_blocks(lines: &[&str]) -> Vec<Option<String>> {
    let mut class: Option<String> = None;
    let mut block: Option<String> = None;
    let mut in_event = false;
    let mut blocks = Vec::with_capacity(lines.len());
    for line in lines {
        let mut closes = false;
        if let Some(event) = event_block(line).filter(|_| block.is_none() || in_event) {
            block = Some(event);
            in_event = true;
        } else if !is_comment(line) {
            let mut words = line.split_whitespace();
            let keyword = words
                .next()
                .unwrap_or_default()
                .trim_end_matches('.')
                .to_ascii_uppercase();
            let name = words.next().and_then(block_name);
            match (keyword.as_str(), name) {
                ("CLASS", Some(name))
                    if words.next().is_some_and(|word| {
                        word.trim_end_matches('.')
                            .eq_ignore_ascii_case("IMPLEMENTATION")
                    }) =>
                {
                    class = Some(name);
                    if in_event {
                        (block, in_event) = (None, false);
                    }
                }
                ("CLASS", Some(_)) if in_event => (block, in_event) = (None, false),
                ("ENDCLASS", _) => class = None,
                ("METHOD", Some(name)) => {
                    block = Some(class.as_ref().map_or_else(
                        || format!("METHOD {name}"),
                        |class| format!("METHOD {class}=>{name}"),
                    ));
                }
                (keyword @ ("FORM" | "MODULE" | "FUNCTION"), Some(name)) => {
                    block = Some(format!("{keyword} {name}"));
                    in_event = false;
                }
                ("ENDMETHOD" | "ENDFORM" | "ENDMODULE" | "ENDFUNCTION", _) => closes = true,
                _ => {}
            }
        }
        blocks.push(block.clone());
        if closes {
            block = None;
        }
    }
    blocks
}

/// The event a line opens, such as `START-OF-SELECTION` or
/// `AT SELECTION-SCREEN OUTPUT`. `AT NEW`, `AT FIRST` and the other control
/// levels of a loop are not events.
fn event_block(line: &str) -> Option<String> {
    const EVENTS: [&str; 6] = [
        "LOAD-OF-PROGRAM",
        "INITIALIZATION",
        "START-OF-SELECTION",
        "END-OF-SELECTION",
        "TOP-OF-PAGE",
        "END-OF-PAGE",
    ];
    const AT_EVENTS: [&str; 3] = ["SELECTION-SCREEN", "LINE-SELECTION", "USER-COMMAND"];
    if is_comment(line) {
        return None;
    }
    let statement = line
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    let words: Vec<&str> = statement.split_whitespace().collect();
    let opens = match words.as_slice() {
        [first, ..] if EVENTS.contains(first) => true,
        ["AT", second, ..] => AT_EVENTS.contains(second),
        _ => false,
    };
    opens.then(|| words.join(" "))
}

/// The name after a block keyword, or `None` when what follows is not one.
fn block_name(word: &str) -> Option<String> {
    let name = word.trim_end_matches('.');
    let starts_like_a_name = name
        .chars()
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_' || first == '/');
    (starts_like_a_name
        && name
            .chars()
            .all(|char| char.is_ascii_alphanumeric() || "_/~=>-".contains(char)))
    .then(|| name.to_ascii_uppercase())
}

/// One object to search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrepTarget {
    pub kind: RepositoryKind,
    /// The ADT type as a package listing gives it, such as `PROG/I`, which
    /// says what an object of kind `OTHER` is.
    pub adt_type: Option<String>,
    pub name: String,
    pub uri: String,
}

impl GrepTarget {
    /// The object a URI addresses, where Fractal knows its kind.
    #[must_use]
    pub fn from_uri(uri: &str) -> Option<Self> {
        let uri = uri.trim_end_matches('/');
        let decoded = |segment: &str| {
            segment
                .replace("%2f", "/")
                .replace("%2F", "/")
                .replace("%24", "$")
                .to_ascii_uppercase()
        };
        if group_of_part(uri).is_some() || uri.starts_with(PROGRAM_INCLUDES) {
            let kind = if uri.contains("/fmodules/") {
                RepositoryKind::Func
            } else {
                RepositoryKind::Incl
            };
            return Some(Self {
                kind,
                adt_type: None,
                name: decoded(uri.rsplit('/').next().unwrap_or(uri)),
                uri: uri.to_owned(),
            });
        }
        RepositoryKind::ALL.into_iter().find_map(|kind| {
            let collection = kind.collection_path()?;
            let segment = uri.strip_prefix(collection)?.strip_prefix('/')?;
            (!segment.contains('/')).then(|| Self {
                kind,
                adt_type: None,
                name: decoded(segment),
                uri: uri.to_owned(),
            })
        })
    }
}

/// Main types and ADT types of kind `OTHER` that hold code Fractal does not
/// read, so a search that meets one is incomplete. Any other `OTHER` has no
/// source to search.
const UNREAD_CODE_TYPES: [&str; 5] = ["ENHO", "ENHS", "XSLT", "WAPA", "SFPF"];

const PROGRAM_INCLUDES: &str = "/sap/bc/adt/programs/includes/";

fn holds_unread_code(adt_type: &str) -> bool {
    let main_type = adt_type.split('/').next().unwrap_or(adt_type);
    UNREAD_CODE_TYPES.contains(&adt_type) || UNREAD_CODE_TYPES.contains(&main_type)
}

/// Whether Fractal reads a target's source, and if not, whether it has code
/// that a search therefore missed.
fn coverage(target: &GrepTarget) -> Coverage {
    match target.kind {
        RepositoryKind::Other => match target.adt_type.as_deref() {
            Some(adt_type) if !holds_unread_code(adt_type) => Coverage::NoSource,
            _ => Coverage::NotRead,
        },
        RepositoryKind::Clas
        | RepositoryKind::Intf
        | RepositoryKind::Prog
        | RepositoryKind::Incl
        | RepositoryKind::Func
        | RepositoryKind::Tabl
        | RepositoryKind::Stru
        | RepositoryKind::Ddls
        | RepositoryKind::Ddlx
        | RepositoryKind::Dcls
        | RepositoryKind::Srvd
        | RepositoryKind::Bdef => Coverage::Read,
        RepositoryKind::Ttyp
        | RepositoryKind::View
        | RepositoryKind::Dtel
        | RepositoryKind::Doma
        | RepositoryKind::Srvb
        | RepositoryKind::Msag
        | RepositoryKind::Devc => Coverage::NoSource,
        RepositoryKind::Fugr => Coverage::Group,
        RepositoryKind::Enho | RepositoryKind::Enhs => Coverage::NotRead,
    }
}

enum Coverage {
    Read,
    /// Read as its modules and includes.
    Group,
    NoSource,
    NotRead,
}

/// The matches in one stream of one object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceMatches {
    pub target: GrepTarget,
    /// A class's stream; `None` for every other kind.
    pub include: Option<ClassInclude>,
    pub matches: Vec<LineMatch>,
}

/// An object that has code the search did not read, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skipped {
    pub kind: String,
    pub name: String,
    pub reason: String,
}

#[derive(Debug, Clone, Default)]
pub struct GrepResult {
    pub objects_searched: usize,
    pub sources_read: usize,
    pub found: Vec<SourceMatches>,
    pub skipped: Vec<Skipped>,
    /// Objects of kinds that have no source, by kind: nothing to search.
    pub without_source: std::collections::BTreeMap<String, usize>,
    pub packages_failed: Vec<PackageFailure>,
}

/// Searches the source of each target, every read started at once under one
/// cap on reads in flight. The answer keeps the order of `targets`.
pub async fn grep_objects(
    sap: &SapClient,
    targets: Vec<GrepTarget>,
    pattern: &Pattern,
    version: AdtVersion,
    context: usize,
) -> GrepResult {
    let mut result = GrepResult::default();
    let limit = ReadLimit::new();
    let mut readable = Vec::new();
    let mut groups = Vec::new();
    for target in targets {
        match coverage(&target) {
            Coverage::Read => readable.push(target),
            Coverage::Group => groups.push(target),
            Coverage::NoSource => {
                *result
                    .without_source
                    .entry(type_label(&target))
                    .or_insert(0) += 1;
            }
            Coverage::NotRead => result.skipped.push(Skipped {
                reason: not_read_reason(&target),
                kind: type_label(&target),
                name: target.name,
            }),
        }
    }
    for parts in join_all(
        groups
            .into_iter()
            .map(|group| group_targets(sap, group, version, &limit)),
    )
    .await
    {
        match parts {
            Ok(parts) => readable.extend(parts),
            Err(skipped) => result.skipped.push(skipped),
        }
    }
    let mut seen = std::collections::HashSet::new();
    readable.retain(|target| seen.insert(target.uri.clone()));
    result.objects_searched = readable.len();
    let searched = join_all(
        readable
            .into_iter()
            .map(|target| search_one(sap, target, pattern, version, context, &limit)),
    )
    .await;
    for outcome in searched {
        match outcome {
            Ok((read, found)) => {
                result.sources_read += read;
                result
                    .found
                    .extend(found.into_iter().filter(|found| !found.matches.is_empty()));
            }
            Err(skipped) => result.skipped.push(skipped),
        }
    }
    result
}

/// The kind, or for `OTHER` the ADT type that says what it is.
fn type_label(target: &GrepTarget) -> String {
    match (target.kind, &target.adt_type) {
        (RepositoryKind::Other, Some(adt_type)) => adt_type.clone(),
        (kind, _) => kind.as_str().to_owned(),
    }
}

/// A group's modules and includes, as targets of their own.
async fn group_targets(
    sap: &SapClient,
    group: GrepTarget,
    version: AdtVersion,
    limit: &ReadLimit,
) -> Result<Vec<GrepTarget>, Skipped> {
    let skipped = |reason: String| Skipped {
        kind: group.kind.as_str().to_owned(),
        name: group.name.clone(),
        reason,
    };
    let xml = limit
        .get_text(
            sap,
            &format!("{}/objectstructure", group.uri),
            &[("version", version.as_str())],
        )
        .await
        .map_err(|error| {
            skipped(format!(
                "its modules and includes could not be listed: {error}"
            ))
        })?;
    let parts = parse_group_parts(&xml).map_err(|error| {
        skipped(format!(
            "its modules and includes could not be parsed: {error}"
        ))
    })?;
    Ok(parts
        .into_iter()
        .map(|part| GrepTarget {
            kind: part.repository_kind(),
            adt_type: None,
            name: part.name,
            uri: part.uri,
        })
        .collect())
}

fn not_read_reason(target: &GrepTarget) -> String {
    match (target.kind, target.adt_type.as_deref()) {
        (RepositoryKind::Enho | RepositoryKind::Enhs, _) => {
            "enhancements are not searched".to_owned()
        }
        (_, Some(adt_type)) if adt_type.starts_with("ENHO") || adt_type.starts_with("ENHS") => {
            "enhancements are not searched".to_owned()
        }
        _ => "Fractal does not read this kind's source".to_owned(),
    }
}

/// The number of sources read and what they matched, or why the object was
/// not searched.
type Searched = Result<(usize, Vec<SourceMatches>), Skipped>;

async fn search_one(
    sap: &SapClient,
    target: GrepTarget,
    pattern: &Pattern,
    version: AdtVersion,
    context: usize,
    limit: &ReadLimit,
) -> Searched {
    let skipped = |reason: String| Skipped {
        kind: target.kind.as_str().to_owned(),
        name: target.name.clone(),
        reason,
    };
    let query = [("version", version.as_str())];
    let streams: Vec<(Option<ClassInclude>, String)> = if target.kind == RepositoryKind::Clas {
        let document = limit
            .get_text(sap, &target.uri, &query)
            .await
            .map_err(|error| skipped(format!("its document could not be read: {error}")))?;
        listed_class_includes(&document)
            .map_err(|error: ObjectSourceError| {
                skipped(format!("its document could not be parsed: {error}"))
            })?
            .into_iter()
            .map(|include| (Some(include), include.source_uri(&target.uri)))
            .collect()
    } else {
        vec![(None, format!("{}/source/main", target.uri))]
    };
    let found = try_join_all(streams.iter().map(|(include, uri)| async {
        let source = limit.get_text(sap, uri, &query).await.map_err(|error| {
            skipped(include.map_or_else(
                || format!("its source could not be read: {error}"),
                |include| {
                    format!(
                        "its {} include could not be read: {error}",
                        include.as_str()
                    )
                },
            ))
        })?;
        Ok(SourceMatches {
            target: target.clone(),
            include: *include,
            matches: match_lines(&to_lf(&source), pattern, context),
        })
    }))
    .await?;
    Ok((streams.len(), found))
}

/// Every object in `package` and its subpackages, as search targets.
///
/// # Errors
///
/// Returns [`SourceGrepError`] when the package itself cannot be listed. A
/// subpackage that fails is reported in the result instead.
pub async fn package_targets(
    sap: &mut SapClient,
    package: &str,
) -> Result<(Vec<GrepTarget>, Vec<PackageFailure>), SourceGrepError> {
    let listed = get_package_items(
        sap,
        package,
        PackageItemsOptions {
            recursive: true,
            limit: usize::MAX,
            ..PackageItemsOptions::default()
        },
    )
    .await?;
    let targets = listed
        .items
        .into_iter()
        .map(|item| {
            let kind = item.object_type.kind();
            let uri = item
                .uri
                .or_else(|| kind.object_uri(&item.name))
                .unwrap_or_default();
            GrepTarget {
                kind,
                adt_type: Some(item.object_type.as_str().to_owned()),
                name: item.name.to_ascii_uppercase(),
                uri,
            }
        })
        .collect();
    Ok((targets, listed.packages_failed))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pattern(terms: &[&str]) -> Pattern {
        let terms: Vec<String> = terms.iter().map(|term| (*term).to_owned()).collect();
        Pattern::new(&terms, false, false).unwrap()
    }

    const CLASS: &str = "CLASS lhc_item DEFINITION.\nENDCLASS.\nCLASS lhc_item IMPLEMENTATION.\n  METHOD validate.\n    DATA(x) = VALUE ty( method = 'A' ).\n    PERFORM log.\n    \" check the status\n  ENDMETHOD.\n  METHOD if_x~read BY DATABASE PROCEDURE.\n    SELECT status FROM ztab.\n  ENDMETHOD.\nENDCLASS.\nFORM log.\n  WRITE 'status'.\nENDFORM.\nWRITE 'status'.";

    #[test]
    fn a_match_names_the_method_form_and_local_class_it_is_in() {
        let found = match_lines(CLASS, &pattern(&["status"]), 0);
        let found: Vec<(usize, Option<&str>, bool)> = found
            .iter()
            .map(|found| (found.line, found.block.as_deref(), found.comment))
            .collect();
        assert_eq!(
            found,
            [
                (7, Some("METHOD LHC_ITEM=>VALIDATE"), true),
                (10, Some("METHOD LHC_ITEM=>IF_X~READ"), false),
                (14, Some("FORM LOG"), false),
                (16, None, false),
            ]
        );
    }

    #[test]
    fn an_event_block_runs_until_the_next_block_or_class() {
        let program = "REPORT zsample.\nAT SELECTION-SCREEN OUTPUT.\n  PERFORM a.\nSTART-OF-SELECTION.\n  LOOP AT t INTO s.\n    AT NEW k.\n      PERFORM b.\n    ENDAT.\n  ENDLOOP.\nFORM b.\n  PERFORM c.\nENDFORM.\nCLASS lcl DEFINITION.\n  PERFORM d.";
        let found = match_lines(program, &pattern(&["perform"]), 0);
        assert_eq!(
            found
                .iter()
                .map(|found| found.block.as_deref())
                .collect::<Vec<_>>(),
            [
                Some("AT SELECTION-SCREEN OUTPUT"),
                Some("START-OF-SELECTION"),
                Some("FORM B"),
                None,
            ]
        );
    }

    #[test]
    fn a_field_named_method_and_a_perform_open_no_block() {
        let found = match_lines(CLASS, &pattern(&["method = ", "perform"]), 0);
        assert_eq!(
            found
                .iter()
                .map(|found| found.block.as_deref())
                .collect::<Vec<_>>(),
            [
                Some("METHOD LHC_ITEM=>VALIDATE"),
                Some("METHOD LHC_ITEM=>VALIDATE")
            ]
        );
    }

    #[test]
    fn literal_terms_are_escaped_and_any_of_them_matches_in_any_case() {
        let found = match_lines("a.b\naxb\nSELECT\n", &pattern(&["a.b", "select"]), 0);
        assert_eq!(
            found.iter().map(|found| found.line).collect::<Vec<_>>(),
            [1, 3]
        );
    }

    #[test]
    fn case_sensitive_and_regex_are_opt_in() {
        let terms = vec!["^SEL".to_owned()];
        let regex = Pattern::new(&terms, true, true).unwrap();
        let found = match_lines("SELECT\nselect\n x SELECT\n", &regex, 0);
        assert_eq!(
            found.iter().map(|found| found.line).collect::<Vec<_>>(),
            [1]
        );
        let error = Pattern::new(&["(".to_owned()], true, false).unwrap_err();
        assert_eq!(error.code(), "grep_regex_invalid");
    }

    #[test]
    fn context_stops_at_the_ends_of_the_source() {
        let found = match_lines("a\nb\nc", &pattern(&["a", "c"]), 2);
        assert!(found[0].before.is_empty());
        assert_eq!(found[0].after, ["b", "c"]);
        assert_eq!(found[1].before, ["a", "b"]);
        assert!(found[1].after.is_empty());
    }

    #[test]
    fn a_uri_gives_the_kind_and_the_name_back() {
        let target = GrepTarget::from_uri("/sap/bc/adt/oo/classes/%2fabc%2fcl_x").unwrap();
        assert_eq!(target.kind, RepositoryKind::Clas);
        assert_eq!(target.name, "/ABC/CL_X");
        assert_eq!(
            GrepTarget::from_uri("/sap/bc/adt/ddic/ddl/sources/zi_item")
                .unwrap()
                .kind,
            RepositoryKind::Ddls
        );
        assert!(GrepTarget::from_uri("/sap/bc/adt/oo/classes/zcl_x/includes/macros").is_none());
    }
}
