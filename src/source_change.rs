use std::fmt::Write as _;

use crate::reportable_error::{Report, ReportableError};
use sha2::{Digest, Sha256};
use thiserror::Error;

const SHA256_HEX_LENGTH: usize = 64;

/// A fully validated source change that has not been written to SAP.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatchPlan {
    pub updated_source: String,
    pub original_sha256: String,
    pub updated_sha256: String,
    pub original_bytes: usize,
    pub updated_bytes: usize,
    pub replacements: usize,
}

/// The line endings SAP stores a source with.
///
/// Fractal works on LF text: a source is converted as it is read, and gets its
/// stored line endings back as it is written. ABAP is always stored with CRLF;
/// the CDS family keeps whatever its last writer sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineEnding {
    Lf,
    CrLf,
}

impl LineEnding {
    /// The convention `stored` uses. One that mixes the two counts as CRLF.
    #[must_use]
    pub fn of(stored: &str) -> Self {
        if stored.contains("\r\n") {
            Self::CrLf
        } else {
            Self::Lf
        }
    }

    /// LF text as SAP stores it.
    #[must_use]
    pub fn restore(self, source: &str) -> String {
        match self {
            Self::Lf => source.to_owned(),
            Self::CrLf => source.replace('\n', "\r\n"),
        }
    }
}

/// `text` with LF line endings.
#[must_use]
pub fn to_lf(text: &str) -> String {
    text.replace("\r\n", "\n")
}

/// A fully validated complete-source replacement that has not been written to SAP.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceReplacementPlan {
    pub replacement_source: String,
    pub original_sha256: String,
    pub replacement_sha256: String,
    pub original_bytes: usize,
    pub replacement_bytes: usize,
}

/// A deterministic failure while planning a source change.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum SourceChangePlanError {
    #[error("expected SHA-256 must contain exactly 64 hexadecimal characters")]
    InvalidExpectedSha256,
    #[error("source changed since it was read: expected SHA-256 {expected}, found {actual}")]
    SourceHashMismatch { expected: String, actual: String },
    #[error("patch find text cannot be empty")]
    EmptyFind,
    #[error("patch find text was not found in the source")]
    AnchorNotFound,
    #[error("patch find text matched {occurrences} times")]
    AnchorAmbiguous { occurrences: usize },
    #[error("the patch would not change the source")]
    NoChanges,
    #[error("complete replacement source cannot be blank")]
    BlankReplacementSource,
    #[error("the complete replacement source is identical to the current source")]
    SourceReplacementNoChanges,
    #[error("finds {first} and {second} overlap in the source")]
    AnchorsOverlap { first: usize, second: usize },
    /// One pair of a patch with several, numbered from 1.
    #[error("find {pair}: {source}")]
    InPair {
        pair: usize,
        source: Box<Self>,
    },
}

impl SourceChangePlanError {
    /// The error itself, whichever pair it came from.
    #[must_use]
    pub fn unpaired(&self) -> &Self {
        match self {
            Self::InPair { source, .. } => source.unpaired(),
            other => other,
        }
    }
}

impl ReportableError for SourceChangePlanError {
    fn report(&self) -> Report {
        match self {
            Self::InvalidExpectedSha256 => Report::new("invalid_expected_sha256")
                .with_hint("Use the SHA-256 returned by the source-read operation."),
            Self::SourceHashMismatch { .. } => Report::new("source_hash_mismatch")
                .with_hint("Re-read the object and reapply the edit to the current source."),
            Self::EmptyFind => Report::new("empty_patch_anchor")
                .with_hint("Provide non-empty literal text to replace."),
            Self::AnchorNotFound => Report::new("patch_anchor_not_found")
                .with_hint("Copy the anchor from the source-read result, including its whitespace and indentation."),
            Self::AnchorAmbiguous { .. } => Report::new("patch_anchor_ambiguous")
                .with_hint("Include more surrounding source so the literal anchor matches exactly once."),
            Self::NoChanges => Report::new("patch_no_change")
                .with_hint("Use replacement text that differs from the anchor."),
            Self::BlankReplacementSource => Report::new("blank_replacement_source")
                .with_hint("Provide the complete non-blank source for the object."),
            Self::SourceReplacementNoChanges => Report::new("source_replacement_no_change")
                .with_hint("The supplied complete source already matches SAP's current inactive source."),
            Self::AnchorsOverlap { .. } => Report::new("patch_anchors_overlap").with_hint(
                "Each find is matched against the source as read, so two may not share text. Merge them into one pair.",
            ),
            Self::InPair { pair, source } => {
                let report = source.report();
                let hint = report.hint.clone().unwrap_or_default();
                report.with_hint(format!("Pair {pair} (its --find and --replace): {hint}").trim_end().to_owned())
            }
        }
    }
}

/// Verifies an optional expected SHA-256 against content just read from SAP.
///
/// The stale-read guard on its own, separated from patch and replacement
/// planning because a whole-document write has no plan: it only needs to know
/// that nobody changed the document between the read and the write.
///
/// # Errors
///
/// Returns [`SourceChangePlanError::InvalidExpectedSha256`] for a malformed
/// hash, or [`SourceChangePlanError::SourceHashMismatch`] when the content has
/// changed since the caller read it.
pub fn verify_expected_sha256(
    expected_sha256: Option<&str>,
    content: &str,
) -> Result<(), SourceChangePlanError> {
    let Some(expected_sha256) = expected_sha256 else {
        return Ok(());
    };
    if !is_sha256(expected_sha256) {
        return Err(SourceChangePlanError::InvalidExpectedSha256);
    }
    let actual = source_sha256(content);
    if !expected_sha256.eq_ignore_ascii_case(&actual) {
        return Err(SourceChangePlanError::SourceHashMismatch {
            expected: expected_sha256.to_ascii_lowercase(),
            actual,
        });
    }
    Ok(())
}

/// Returns the lowercase SHA-256 of a UTF-8 source string.
#[must_use]
pub fn source_sha256(source: &str) -> String {
    let digest = Sha256::digest(source.as_bytes());
    let mut hash = String::with_capacity(SHA256_HEX_LENGTH);
    for byte in digest {
        let _ = write!(hash, "{byte:02x}");
    }
    hash
}

/// One literal replacement of a patch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatchChange {
    pub find: String,
    pub replace: String,
}

/// Plans literal replacements against a known source version.
///
/// This function does not perform I/O. Every find is matched against `source`
/// as given, not as earlier changes left it: each must occur exactly once, no
/// two may overlap, and `expected_sha256` must match `source`. With several
/// changes, an error names the pair it came from.
///
/// `source` is LF text; the find and replacement text may use either line
/// ending.
///
/// # Errors
///
/// Returns [`SourceChangePlanError`] when the expected hash is invalid or stale,
/// a find text is empty, absent, or ambiguous, a replacement changes nothing,
/// or two finds overlap.
pub fn plan_patch(
    source: &str,
    changes: &[PatchChange],
    expected_sha256: &str,
) -> Result<PatchPlan, SourceChangePlanError> {
    let numbered = changes.len() > 1;
    let in_pair = |pair: usize, error| {
        if numbered {
            SourceChangePlanError::InPair {
                pair,
                source: Box::new(error),
            }
        } else {
            error
        }
    };
    if let Some(pair) = changes.iter().position(|change| change.find.is_empty()) {
        return Err(in_pair(pair + 1, SourceChangePlanError::EmptyFind));
    }
    verify_expected_sha256(Some(expected_sha256), source)?;
    let mut spans = Vec::with_capacity(changes.len());
    for (index, change) in changes.iter().enumerate() {
        let pair = index + 1;
        let find = to_lf(&change.find);
        let replace = to_lf(&change.replace);
        let starts: Vec<usize> = source.match_indices(&find).map(|(at, _)| at).collect();
        let start = match starts.as_slice() {
            [] => return Err(in_pair(pair, SourceChangePlanError::AnchorNotFound)),
            [start] => *start,
            _ => {
                let occurrences = starts.len();
                return Err(in_pair(
                    pair,
                    SourceChangePlanError::AnchorAmbiguous { occurrences },
                ));
            }
        };
        if replace == find {
            return Err(in_pair(pair, SourceChangePlanError::NoChanges));
        }
        spans.push((start, start + find.len(), replace, pair));
    }
    spans.sort_by_key(|(start, ..)| *start);
    for window in spans.windows(2) {
        let (earlier, later) = (&window[0], &window[1]);
        if later.0 < earlier.1 {
            return Err(SourceChangePlanError::AnchorsOverlap {
                first: earlier.3.min(later.3),
                second: earlier.3.max(later.3),
            });
        }
    }
    let mut updated_source = String::with_capacity(source.len());
    let mut copied = 0;
    for (start, end, replace, _) in &spans {
        updated_source.push_str(&source[copied..*start]);
        updated_source.push_str(replace);
        copied = *end;
    }
    updated_source.push_str(&source[copied..]);
    Ok(PatchPlan {
        original_sha256: source_sha256(source),
        updated_sha256: source_sha256(&updated_source),
        original_bytes: source.len(),
        updated_bytes: updated_source.len(),
        updated_source,
        replacements: changes.len(),
    })
}

/// Plans replacement of an object's complete source against a known source version.
///
/// This function does not perform I/O. `current_source` is LF text; the
/// replacement may use either line ending. Blank source is rejected, and so is
/// a replacement that is the [`same_source`]. When `expected_sha256` is
/// supplied, it must be a valid SHA-256 matching the current source; otherwise
/// the caller's locked read is treated as the authoritative baseline.
///
/// # Errors
///
/// Returns [`SourceChangePlanError`] when replacement source is blank or unchanged, or when
/// the optional expected hash is invalid or stale.
pub fn plan_source_replacement(
    current_source: &str,
    replacement_source: &str,
    expected_sha256: Option<&str>,
) -> Result<SourceReplacementPlan, SourceChangePlanError> {
    if replacement_source.trim().is_empty() {
        return Err(SourceChangePlanError::BlankReplacementSource);
    }
    plan_source_replacement_allowing_blank(current_source, replacement_source, expected_sha256)
}

/// [`plan_source_replacement`] without the blank-source refusal, for the one
/// case where empty is the intended content: putting an include back to the
/// empty state SAP creates it in.
///
/// # Errors
///
/// Returns [`SourceChangePlanError`] when the replacement is unchanged, or when
/// the optional expected hash is invalid or stale.
pub fn plan_source_replacement_allowing_blank(
    current_source: &str,
    replacement_source: &str,
    expected_sha256: Option<&str>,
) -> Result<SourceReplacementPlan, SourceChangePlanError> {
    verify_expected_sha256(expected_sha256, current_source)?;
    let original_sha256 = source_sha256(current_source);

    let replacement_source = to_lf(replacement_source);
    if same_source(&replacement_source, current_source) {
        return Err(SourceChangePlanError::SourceReplacementNoChanges);
    }

    Ok(SourceReplacementPlan {
        original_sha256,
        replacement_sha256: source_sha256(&replacement_source),
        original_bytes: current_source.len(),
        replacement_bytes: replacement_source.len(),
        replacement_source,
    })
}

/// Whether two LF sources differ in nothing but trailing whitespace.
///
/// SAP has been seen both to add a trailing line break on save and to drop
/// one, so any "is what is stored what I meant to store" check compares this
/// way.
#[must_use]
pub fn same_source(left: &str, right: &str) -> bool {
    left.trim_end() == right.trim_end()
}

fn is_sha256(value: &str) -> bool {
    value.len() == SHA256_HEX_LENGTH && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_absent_expected_hash_is_no_constraint() {
        assert!(verify_expected_sha256(None, "anything at all").is_ok());
    }

    #[test]
    fn a_matching_hash_passes_whatever_its_case() {
        let content = "<doma:domain/>";
        let hash = source_sha256(content);
        assert!(verify_expected_sha256(Some(&hash), content).is_ok());
        assert!(verify_expected_sha256(Some(&hash.to_ascii_uppercase()), content).is_ok());
    }

    #[test]
    fn a_changed_document_is_refused_and_names_both_hashes() {
        let hash = source_sha256("<doma:domain>old</doma:domain>");
        let error =
            verify_expected_sha256(Some(&hash), "<doma:domain>new</doma:domain>").unwrap_err();

        assert_eq!(error.code(), "source_hash_mismatch");
        let SourceChangePlanError::SourceHashMismatch { expected, actual } = &error else {
            panic!("expected a hash mismatch");
        };
        assert_eq!(expected, &hash);
        assert_ne!(actual, &hash);
    }

    #[test]
    fn a_malformed_hash_is_refused_before_it_is_compared() {
        // Too short, non-hex, and empty must all fail as malformed rather than
        // as a mismatch: the caller made a different mistake.
        for bad in ["abc", &"z".repeat(64), ""] {
            let error = verify_expected_sha256(Some(bad), "content").unwrap_err();
            assert_eq!(error.code(), "invalid_expected_sha256", "{bad}");
        }
    }

    use super::*;

    const SOURCE: &str = "REPORT zsample.\nWRITE 'before'.\n";

    fn one(find: &str, replace: &str) -> PatchChange {
        PatchChange {
            find: find.to_owned(),
            replace: replace.to_owned(),
        }
    }

    fn source_hash() -> String {
        source_sha256(SOURCE)
    }

    fn plan(source: &str, find: &str, replace: &str) -> Result<PatchPlan, SourceChangePlanError> {
        plan_patch(source, &[one(find, replace)], &source_sha256(source))
    }

    #[test]
    fn several_pairs_match_the_source_as_read_in_any_order() {
        let source = "a = 1.\nb = 2.\nc = 3.\n";
        let changes = [one("c = 3.", "c = 30."), one("a = 1.", "b = 2.")];
        let plan = plan_patch(source, &changes, &source_sha256(source)).unwrap();
        // The second pair's replacement makes a second `b = 2.`; the first
        // pair was matched before that, against the source as read.
        assert_eq!(plan.updated_source, "b = 2.\nb = 2.\nc = 30.\n");
        assert_eq!(plan.replacements, 2);
    }

    #[test]
    fn a_failing_pair_is_named_and_nothing_is_planned() {
        let source = "a = 1.\nb = 2.\n";
        let error = plan_patch(
            source,
            &[one("a = 1.", "a = 10."), one("z = 9.", "z = 0.")],
            &source_sha256(source),
        )
        .unwrap_err();
        assert_eq!(error.code(), "patch_anchor_not_found");
        assert_eq!(error.unpaired(), &SourceChangePlanError::AnchorNotFound);
        assert_eq!(
            error.to_string(),
            "find 2: patch find text was not found in the source"
        );
        assert!(
            error
                .hint()
                .unwrap()
                .starts_with("Pair 2 (its --find and --replace): Copy")
        );
    }

    #[test]
    fn overlapping_finds_are_refused() {
        let source = "a = 1.\nb = 2.\n";
        let error = plan_patch(
            source,
            &[one("b = 2.", "b = 20."), one("1.\nb", "1.\nbb")],
            &source_sha256(source),
        )
        .unwrap_err();
        assert_eq!(
            error,
            SourceChangePlanError::AnchorsOverlap {
                first: 1,
                second: 2
            }
        );
    }

    #[test]
    fn a_crlf_anchor_and_replacement_are_planned_as_lf() {
        let plan = plan(
            "METHOD set.\n  ENDMETHOD.\n",
            "METHOD set.\r\n",
            "METHOD set.\r\n    x = 1.\r\n",
        )
        .unwrap();
        assert_eq!(
            plan.updated_source,
            "METHOD set.\n    x = 1.\n  ENDMETHOD.\n"
        );
    }

    #[test]
    fn a_patch_that_differs_only_in_line_endings_changes_nothing() {
        assert_eq!(
            plan("METHOD set.\n", "METHOD set.\n", "METHOD set.\r\n"),
            Err(SourceChangePlanError::NoChanges)
        );
    }

    #[test]
    fn a_replacement_that_differs_only_in_line_endings_or_trailing_space_changes_nothing() {
        for same in [
            "REPORT zsample.\r\nWRITE 'before'.\r\n",
            "REPORT zsample.\nWRITE 'before'.",
            "REPORT zsample.\nWRITE 'before'.\n\n",
        ] {
            assert_eq!(
                plan_source_replacement(SOURCE, same, None),
                Err(SourceChangePlanError::SourceReplacementNoChanges),
                "{same:?}"
            );
        }
    }

    #[test]
    fn stored_line_endings_survive_a_round_trip() {
        for stored in ["a\r\nb\r\n", "a\nb", "one line", ""] {
            assert_eq!(LineEnding::of(stored).restore(&to_lf(stored)), stored);
        }
    }

    #[test]
    fn plans_one_exact_replacement() {
        let plan = plan_patch(SOURCE, &[one("'before'", "'after'")], &source_hash()).unwrap();

        assert_eq!(plan.updated_source, "REPORT zsample.\nWRITE 'after'.\n");
        assert_eq!(plan.original_sha256, source_hash());
        assert_eq!(plan.updated_sha256, source_sha256(&plan.updated_source));
        assert_eq!(plan.original_bytes, SOURCE.len());
        assert_eq!(plan.updated_bytes, plan.updated_source.len());
        assert_eq!(plan.replacements, 1);
    }

    #[test]
    fn accepts_an_uppercase_expected_hash() {
        let hash = source_hash().to_ascii_uppercase();

        assert!(plan_patch(SOURCE, &[one("before", "after")], &hash).is_ok());
    }

    #[test]
    fn calculates_sha256_over_utf8_bytes() {
        assert_eq!(
            source_sha256("hello"),
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
        );
        assert_ne!(source_sha256("é"), source_sha256("e"));
    }

    #[test]
    fn rejects_an_invalid_expected_hash() {
        assert_eq!(
            plan_patch(SOURCE, &[one("before", "after")], "not-a-hash"),
            Err(SourceChangePlanError::InvalidExpectedSha256)
        );
    }

    #[test]
    fn rejects_a_stale_expected_hash_before_matching_the_anchor() {
        let stale = source_sha256("older source");
        let error = plan_patch(SOURCE, &[one("missing", "after")], &stale).unwrap_err();

        assert!(matches!(
            error,
            SourceChangePlanError::SourceHashMismatch { .. }
        ));
        assert_eq!(error.code(), "source_hash_mismatch");
    }

    #[test]
    fn rejects_an_empty_anchor() {
        assert_eq!(
            plan_patch(SOURCE, &[one("", "after")], &source_hash()),
            Err(SourceChangePlanError::EmptyFind)
        );
    }

    #[test]
    fn rejects_a_missing_anchor() {
        assert_eq!(
            plan_patch(SOURCE, &[one("not present", "after")], &source_hash()),
            Err(SourceChangePlanError::AnchorNotFound)
        );
    }

    #[test]
    fn rejects_an_ambiguous_anchor() {
        let source = "WRITE value.\nWRITE value.\n";
        let error =
            plan_patch(source, &[one("WRITE", "SKIP")], &source_sha256(source)).unwrap_err();

        assert_eq!(
            error,
            SourceChangePlanError::AnchorAmbiguous { occurrences: 2 }
        );
        assert!(error.hint().unwrap().contains("exactly once"));
    }

    #[test]
    fn rejects_a_no_op_replacement() {
        assert_eq!(
            plan_patch(SOURCE, &[one("before", "before")], &source_hash()),
            Err(SourceChangePlanError::NoChanges)
        );
    }

    #[test]
    fn plans_a_complete_source_replacement_without_requiring_a_hash() {
        let replacement = "REPORT zsample.\nWRITE 'after'.\n";
        let plan = plan_source_replacement(SOURCE, replacement, None).unwrap();

        assert_eq!(plan.replacement_source, replacement);
        assert_eq!(plan.original_sha256, source_hash());
        assert_eq!(plan.replacement_sha256, source_sha256(replacement));
        assert_eq!(plan.original_bytes, SOURCE.len());
        assert_eq!(plan.replacement_bytes, replacement.len());
    }

    #[test]
    fn complete_source_replacement_honors_an_optional_expected_hash() {
        let replacement = "REPORT zsample.\nWRITE 'after'.\n";
        assert!(
            plan_source_replacement(
                SOURCE,
                replacement,
                Some(&source_hash().to_ascii_uppercase())
            )
            .is_ok()
        );

        let error =
            plan_source_replacement(SOURCE, replacement, Some(&source_sha256("older source")))
                .unwrap_err();
        assert!(matches!(
            error,
            SourceChangePlanError::SourceHashMismatch { .. }
        ));
    }

    #[test]
    fn only_trailing_whitespace_is_tolerated() {
        assert!(same_source("a.\nb.\n", "a.\nb."));
        assert!(!same_source("a.\nb.", "a.\n b."));
    }

    #[test]
    fn blank_source_is_accepted_only_when_asked_for() {
        assert!(plan_source_replacement(SOURCE, "", None).is_err());
        let plan = plan_source_replacement_allowing_blank(SOURCE, "", None).unwrap();
        assert_eq!(plan.replacement_bytes, 0);
    }

    #[test]
    fn rejects_blank_or_unchanged_complete_source() {
        assert_eq!(
            plan_source_replacement(SOURCE, " \n\t", None),
            Err(SourceChangePlanError::BlankReplacementSource)
        );
        assert_eq!(
            plan_source_replacement(SOURCE, SOURCE, None),
            Err(SourceChangePlanError::SourceReplacementNoChanges)
        );
    }
}
