//! Comparing one object as two systems hold it.
//!
//! Systems lay out SAP's generated lines differently (blank lines, the case of
//! a class name) and stamp documents with their own bookkeeping, so a byte
//! comparison calls almost everything different. Layout and bookkeeping are
//! told apart from a real difference instead.

use std::sync::LazyLock;

use futures::future::{try_join, try_join_all};
use regex::Regex;
use serde::Serialize;
use thiserror::Error;

use super::{
    adt_version::AdtVersion,
    class_include::ClassInclude,
    client::{SapClient, SapClientError},
    metadata_document::strip_navigation_links,
    object_source::{ObjectSourceError, listed_class_includes},
    read_limit::ReadLimit,
    repository_kind::RepositoryKind,
    source_grep::GrepTarget,
    versions::unified_diff,
};
use crate::reportable_error::{Report, ReportableError};
use crate::source_change::to_lf;

#[derive(Debug, Error)]
pub enum ObjectCompareError {
    #[error("reading {uri} from {profile} failed: {source}")]
    Read {
        profile: String,
        uri: String,
        #[source]
        source: SapClientError,
    },
    #[error("the document of {uri} from {profile} could not be parsed: {source}")]
    Parse {
        profile: String,
        uri: String,
        #[source]
        source: ObjectSourceError,
    },
}

impl ReportableError for ObjectCompareError {
    fn report(&self) -> Report {
        match self {
            Self::Read { source, .. } => source.report().with_code("compare_read_failed"),
            Self::Parse { source, .. } => source.report().with_code("compare_read_failed"),
        }
    }
}

/// How two copies of one part of an object compare.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Identical,
    /// The same apart from blank lines, trailing whitespace, and letter case
    /// on lines without a string literal; for a document, apart from
    /// bookkeeping attributes.
    LayoutOnly,
    Different,
    /// One side does not have it.
    Missing,
}

/// One compared part: a source stream or the object's document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartComparison {
    /// `source`, a class include such as `implementations`, or `document`.
    pub part: String,
    pub verdict: Verdict,
    /// The side that lacks it, with [`Verdict::Missing`]: `0` this command's
    /// own profile, `1` the other.
    pub missing_on: Option<usize>,
    /// With [`Verdict::Different`], from this side to the other.
    pub diff: Option<String>,
    /// Bookkeeping attributes whose values differed and were not counted.
    pub ignored: Vec<String>,
}

/// One object on two systems.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectComparison {
    pub target: GrepTarget,
    /// The worst of its parts.
    pub verdict: Verdict,
    pub parts: Vec<PartComparison>,
}

/// How two copies of a source compare. `labels` head the diff.
#[must_use]
pub fn compare_source(left: &str, right: &str, labels: (&str, &str)) -> (Verdict, Option<String>) {
    let (left, right) = (to_lf(left), to_lf(right));
    if left == right {
        (Verdict::Identical, None)
    } else if layout_key(&left) == layout_key(&right) {
        (Verdict::LayoutOnly, None)
    } else {
        (
            Verdict::Different,
            Some(unified_diff(labels.0, labels.1, &left, &right)),
        )
    }
}

/// The text with layout taken out: blank lines and trailing whitespace
/// dropped, and case folded on every line that holds no string literal,
/// since ABAP and CDS ignore case outside literals.
fn layout_key(source: &str) -> Vec<String> {
    source
        .lines()
        .map(str::trim_end)
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            if line.contains(['\'', '`', '|']) {
                line.to_owned()
            } else {
                line.to_ascii_uppercase()
            }
        })
        .collect()
}

/// Attributes every system writes for itself.
const BOOKKEEPING: [&str; 5] = [
    "adtcore:changedAt",
    "adtcore:changedBy",
    "adtcore:createdAt",
    "adtcore:createdBy",
    "adtcore:responsible",
];

static ATTRIBUTE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"\s([\w.-]+:[\w.-]+|[\w.-]+)="([^"]*)""#).unwrap_or_else(|_| unreachable!())
});

/// How two copies of an object's document compare.
#[must_use]
pub fn compare_document(
    left: &str,
    right: &str,
    labels: (&str, &str),
) -> (Verdict, Option<String>, Vec<String>) {
    let (left, right) = (strip_navigation_links(left), strip_navigation_links(right));
    if left == right {
        return (Verdict::Identical, None, Vec::new());
    }
    let values = |xml: &str| -> Vec<(String, String)> {
        ATTRIBUTE
            .captures_iter(xml)
            .map(|found| (found[1].to_owned(), found[2].to_owned()))
            .collect()
    };
    let (left_values, right_values) = (values(&left), values(&right));
    let mut ignored: Vec<String> = BOOKKEEPING
        .iter()
        .filter(|name| {
            let pick = |values: &[(String, String)]| {
                values
                    .iter()
                    .find(|(found, _)| found == *name)
                    .map(|(_, value)| value.clone())
            };
            pick(&left_values) != pick(&right_values)
        })
        .map(|name| (*name).to_owned())
        .collect();
    let (left_key, right_key) = (document_key(&left), document_key(&right));
    if left_key != right_key {
        return (
            Verdict::Different,
            Some(unified_diff(
                labels.0,
                labels.1,
                &one_element_per_line(&left),
                &one_element_per_line(&right),
            )),
            ignored,
        );
    }
    if language_version(&left) != language_version(&right) {
        ignored.push("adtcore:abapLanguageVersion".to_owned());
    }
    (Verdict::LayoutOnly, None, ignored)
}

/// The document without bookkeeping, and with the language version's two
/// spellings of standard ABAP made one.
fn document_key(xml: &str) -> String {
    ATTRIBUTE
        .replace_all(xml, |found: &regex::Captures<'_>| {
            let name = &found[1];
            if BOOKKEEPING.contains(&name) {
                String::new()
            } else if name == "adtcore:abapLanguageVersion" && found[2] == *"0" {
                format!(r#" {name}="standard""#)
            } else {
                found[0].to_owned()
            }
        })
        .into_owned()
}

fn language_version(xml: &str) -> Option<String> {
    ATTRIBUTE
        .captures_iter(xml)
        .find(|found| &found[1] == "adtcore:abapLanguageVersion")
        .map(|found| found[2].to_owned())
}

/// ADT serves a document on one line; a diff of it needs lines.
fn one_element_per_line(xml: &str) -> String {
    xml.replace("><", ">\n<")
}

/// Whether Fractal compares this kind by its source rather than its document.
const fn has_source(kind: RepositoryKind) -> bool {
    matches!(
        kind,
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
            | RepositoryKind::Bdef
    )
}

/// One side of a comparison: a client, and the profile it is named by.
pub struct Side<'a> {
    pub profile: &'a str,
    pub sap: &'a SapClient,
}

/// Compares each object as the two sides hold it, all at once under one
/// cap on reads in flight. The answer keeps the order of `targets`.
///
/// # Errors
///
/// Returns [`ObjectCompareError`] for a read that fails other than with 404,
/// which is the object missing on that side.
pub async fn compare_objects(
    sides: [&Side<'_>; 2],
    targets: Vec<GrepTarget>,
    version: AdtVersion,
) -> Result<Vec<ObjectComparison>, ObjectCompareError> {
    let limit = ReadLimit::new();
    try_join_all(
        targets
            .into_iter()
            .map(|target| compare_object(sides, target, version, &limit)),
    )
    .await
}

async fn compare_object(
    sides: [&Side<'_>; 2],
    target: GrepTarget,
    version: AdtVersion,
    limit: &ReadLimit,
) -> Result<ObjectComparison, ObjectCompareError> {
    let both = |uri: String| {
        try_join(
            read(sides[0], version, uri.clone(), limit),
            read(sides[1], version, uri, limit),
        )
    };
    let parts = if has_source(target.kind) {
        let streams: Vec<(String, String)> = if target.kind == RepositoryKind::Clas {
            let documents: [Option<String>; 2] = both(target.uri.clone()).await?.into();
            let mut listed = [Vec::new(), Vec::new()];
            for (index, document) in documents.iter().enumerate() {
                if let Some(document) = document {
                    listed[index] = listed_class_includes(document).map_err(|source| {
                        ObjectCompareError::Parse {
                            profile: sides[index].profile.to_owned(),
                            uri: target.uri.clone(),
                            source,
                        }
                    })?;
                }
            }
            ClassInclude::ALL
                .into_iter()
                .filter(|include| listed.iter().any(|listed| listed.contains(include)))
                .map(|include| (include.as_str().to_owned(), include.source_uri(&target.uri)))
                .collect()
        } else {
            vec![("source".to_owned(), format!("{}/source/main", target.uri))]
        };
        if streams.is_empty() {
            vec![missing("source", false)]
        } else {
            try_join_all(
                streams
                    .into_iter()
                    .map(|(part, uri)| compare_stream(sides, &target, part, uri, version, limit)),
            )
            .await?
        }
    } else {
        let (left, right) = both(target.uri.clone()).await?;
        vec![match (&left, &right) {
            (Some(left), Some(right)) => {
                let (verdict, diff, ignored) = compare_document(
                    left,
                    right,
                    (
                        &label(sides[0], &target, "document"),
                        &label(sides[1], &target, "document"),
                    ),
                );
                PartComparison {
                    part: "document".to_owned(),
                    verdict,
                    missing_on: None,
                    diff,
                    ignored,
                }
            }
            _ => missing("document", left.is_some()),
        }]
    };
    let verdict = parts
        .iter()
        .map(|part| part.verdict)
        .max()
        .unwrap_or(Verdict::Identical);
    Ok(ObjectComparison {
        target,
        verdict,
        parts,
    })
}

/// One source stream, read from both sides at once.
async fn compare_stream(
    sides: [&Side<'_>; 2],
    target: &GrepTarget,
    part: String,
    uri: String,
    version: AdtVersion,
    limit: &ReadLimit,
) -> Result<PartComparison, ObjectCompareError> {
    let (left, right) = try_join(
        read_source(sides[0], version, target, uri.clone(), limit),
        read_source(sides[1], version, target, uri, limit),
    )
    .await?;
    Ok(match (&left, &right) {
        (Some(left), Some(right)) => {
            let (verdict, diff) = compare_source(
                left,
                right,
                (
                    &label(sides[0], target, &part),
                    &label(sides[1], target, &part),
                ),
            );
            PartComparison {
                part,
                verdict,
                missing_on: None,
                diff,
                ignored: Vec::new(),
            }
        }
        _ => missing(&part, left.is_some()),
    })
}

/// What heads one side of a diff, such as `DEV:CLAS:ZCL_X main`.
fn label(side: &Side<'_>, target: &GrepTarget, part: &str) -> String {
    format!(
        "{}:{}:{} {part}",
        side.profile,
        target.kind.as_str(),
        target.name
    )
}

/// Reads one document or stream from a side; `None` when it has none.
async fn read(
    side: &Side<'_>,
    version: AdtVersion,
    uri: String,
    limit: &ReadLimit,
) -> Result<Option<String>, ObjectCompareError> {
    match limit
        .get_text(side.sap, &uri, &[("version", version.as_str())])
        .await
    {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.is_not_found() => Ok(None),
        Err(source) => Err(ObjectCompareError::Read {
            profile: side.profile.to_owned(),
            uri,
            source,
        }),
    }
}

/// Reads a source stream. TADIR files a structure as `TABL`, and not every
/// system serves one from the tables collection, so a table that is not
/// there is looked for as a structure before it counts as missing.
async fn read_source(
    side: &Side<'_>,
    version: AdtVersion,
    target: &GrepTarget,
    uri: String,
    limit: &ReadLimit,
) -> Result<Option<String>, ObjectCompareError> {
    let found = read(side, version, uri, limit).await?;
    match (&found, RepositoryKind::Stru.object_uri(&target.name)) {
        (None, Some(structure)) if target.kind == RepositoryKind::Tabl => {
            read(side, version, format!("{structure}/source/main"), limit).await
        }
        _ => Ok(found),
    }
}

/// A part one side lacks: the other side when this one has it, else this
/// one, which also covers neither having it.
fn missing(part: &str, here: bool) -> PartComparison {
    PartComparison {
        part: part.to_owned(),
        verdict: Verdict::Missing,
        missing_on: Some(usize::from(here)),
        diff: None,
        ignored: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LABELS: (&str, &str) = ("DEV:CLAS:ZCL_X main", "QAS:CLAS:ZCL_X main");

    #[test]
    fn blank_lines_and_the_case_of_generated_lines_are_layout() {
        let left =
            "CLASS zcl_x DEFINITION.\r\nENDCLASS.\r\nCLASS zcl_x IMPLEMENTATION.\r\nENDCLASS.";
        let right =
            "CLASS zcl_x DEFINITION.\nENDCLASS.\n\n\nCLASS ZCL_X IMPLEMENTATION.  \nENDCLASS.\n";
        assert_eq!(
            compare_source(left, left, LABELS),
            (Verdict::Identical, None)
        );
        assert_eq!(
            compare_source(left, right, LABELS),
            (Verdict::LayoutOnly, None)
        );
    }

    #[test]
    fn the_case_inside_a_literal_is_a_real_difference_with_a_diff() {
        let (verdict, diff) = compare_source("WRITE 'Abc'.", "WRITE 'ABC'.", LABELS);
        assert_eq!(verdict, Verdict::Different);
        let diff = diff.unwrap();
        assert!(diff.contains("--- DEV:CLAS:ZCL_X main"), "{diff}");
        assert!(diff.contains("-WRITE 'Abc'."), "{diff}");
    }

    fn domain(changed_at: &str, language: &str, length: &str) -> String {
        format!(
            r#"<doma:domain adtcore:changedAt="{changed_at}" adtcore:abapLanguageVersion="{language}" adtcore:name="ZSAMPLE" xmlns:doma="d" xmlns:adtcore="a"><doma:length>{length}</doma:length></doma:domain>"#
        )
    }

    #[test]
    fn bookkeeping_and_the_spelling_of_standard_abap_are_not_differences() {
        let (verdict, diff, ignored) = compare_document(
            &domain("2026-01-01", "0", "10"),
            &domain("2026-02-02", "standard", "10"),
            LABELS,
        );
        assert_eq!(verdict, Verdict::LayoutOnly);
        assert_eq!(diff, None);
        assert_eq!(
            ignored,
            ["adtcore:changedAt", "adtcore:abapLanguageVersion"]
        );
    }

    #[test]
    fn another_language_version_or_content_is_a_difference() {
        let (verdict, _, _) = compare_document(
            &domain("x", "standard", "10"),
            &domain("x", "5", "10"),
            LABELS,
        );
        assert_eq!(verdict, Verdict::Different);
        let (verdict, diff, _) =
            compare_document(&domain("x", "0", "10"), &domain("y", "0", "12"), LABELS);
        assert_eq!(verdict, Verdict::Different);
        assert!(diff.unwrap().contains("+<doma:length>12</doma:length>"));
    }
}
