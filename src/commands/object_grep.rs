use std::fmt::Write as _;

use serde::Serialize;

use super::connect;
use crate::{
    cli::GrepArgs,
    output::{OutputFormat, print_json},
    reported::Reported,
};
use fractal::sap::{
    class_include::ClassInclude,
    object_address::object_uri,
    repository_kind::RepositoryKind,
    source_grep::{GrepTarget, Pattern, grep_objects, package_targets},
};

#[derive(Debug, Serialize)]
pub struct ObjectGrepOutput {
    ok: bool,
    profile: String,
    terms: Vec<String>,
    version: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    package: Option<String>,
    /// False when an object with code was not searched, or a subpackage could
    /// not be listed: the answer may then be missing matches.
    complete: bool,
    objects_searched: usize,
    sources_read: usize,
    objects_matched: usize,
    match_count: usize,
    /// More matches than --max-matches; `match_count` still counts them all.
    truncated: bool,
    matches: Vec<MatchOutput>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    skipped: Vec<SkippedOutput>,
    /// Objects of kinds with no source, by kind: there was nothing to search.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    without_source: std::collections::BTreeMap<String, usize>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    packages_failed: Vec<PackageFailedOutput>,
}

#[derive(Debug, Serialize)]
struct MatchOutput {
    /// `TYPE:NAME`.
    object: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    include: Option<&'static str>,
    line: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    block: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    comment: bool,
    text: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    before: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    after: Vec<String>,
}

#[derive(Debug, Serialize)]
struct SkippedOutput {
    object: String,
    reason: String,
}

#[derive(Debug, Serialize)]
struct PackageFailedOutput {
    package: String,
    message: String,
}

pub async fn object_grep(
    explicit_profile: Option<&str>,
    args: &GrepArgs,
) -> Result<ObjectGrepOutput, Reported> {
    let pattern = Pattern::new(&args.terms, args.regex, args.case_sensitive)?;
    let (profile_name, _profile, mut client) = connect(explicit_profile).await?;
    let (targets, packages_failed) = if let Some(package) = &args.package {
        package_targets(&mut client, package).await?
    } else {
        let mut targets = Vec::with_capacity(args.objects.len());
        for address in &args.objects {
            targets.push(target(&object_uri(&client, address).await?));
        }
        (targets, Vec::new())
    };
    let result = grep_objects(
        &client,
        targets,
        &pattern,
        args.version.into(),
        args.context,
    )
    .await;

    let objects_matched = {
        let mut names: Vec<(&str, &str)> = result
            .found
            .iter()
            .map(|found| (found.target.kind.as_str(), found.target.name.as_str()))
            .collect();
        names.dedup();
        names.len()
    };
    let all: Vec<MatchOutput> = result
        .found
        .into_iter()
        .flat_map(|found| {
            let object = format!("{}:{}", found.target.kind.as_str(), found.target.name);
            let include = found.include.map(ClassInclude::as_str);
            found.matches.into_iter().map(move |found| MatchOutput {
                object: object.clone(),
                include,
                line: found.line,
                block: found.block,
                comment: found.comment,
                text: found.text,
                before: found.before,
                after: found.after,
            })
        })
        .collect();
    let match_count = all.len();
    let matches: Vec<MatchOutput> = all.into_iter().take(args.max_matches).collect();
    Ok(ObjectGrepOutput {
        ok: true,
        profile: profile_name,
        terms: args.terms.clone(),
        version: super::object::version_name(args.version),
        package: args
            .package
            .as_ref()
            .map(|package| package.to_ascii_uppercase()),
        complete: result.skipped.is_empty() && packages_failed.is_empty(),
        objects_searched: result.objects_searched,
        sources_read: result.sources_read,
        objects_matched,
        match_count,
        truncated: match_count > matches.len(),
        matches,
        skipped: result
            .skipped
            .into_iter()
            .map(|skipped| SkippedOutput {
                object: format!("{}:{}", skipped.kind, skipped.name),
                reason: skipped.reason,
            })
            .collect(),
        without_source: result.without_source,
        packages_failed: packages_failed
            .into_iter()
            .map(|failed| PackageFailedOutput {
                package: failed.package,
                message: failed.message,
            })
            .collect(),
    })
}

/// What a resolved URI searches: a class include's URI searches its class.
pub(super) fn target(uri: &str) -> GrepTarget {
    let uri = ClassInclude::split_source_uri(uri).map_or(uri, |(class, _)| class);
    GrepTarget::from_uri(uri).unwrap_or_else(|| GrepTarget {
        kind: RepositoryKind::Other,
        adt_type: None,
        name: uri.rsplit('/').next().unwrap_or(uri).to_ascii_uppercase(),
        uri: uri.to_owned(),
    })
}

pub fn print_object_grep(result: &ObjectGrepOutput, output: OutputFormat) {
    if matches!(output, OutputFormat::Json) {
        print_json(result);
        return;
    }
    let mut text = String::new();
    for found in &result.matches {
        let include = found
            .include
            .map_or_else(String::new, |include| format!(" {include}"));
        let block = found
            .block
            .as_ref()
            .map_or_else(String::new, |block| format!(" [{block}]"));
        for (offset, line) in found.before.iter().enumerate() {
            let number = found.line - found.before.len() + offset;
            let _ = writeln!(text, "{}{include}:{number}-  {line}", found.object);
        }
        let _ = writeln!(
            text,
            "{}{include}:{}{block}  {}",
            found.object,
            found.line,
            found.text.trim_end()
        );
        for (offset, line) in found.after.iter().enumerate() {
            let _ = writeln!(
                text,
                "{}{include}:{}-  {line}",
                found.object,
                found.line + 1 + offset
            );
        }
    }
    let shown = if result.truncated {
        format!(", {} shown", result.matches.len())
    } else {
        String::new()
    };
    let _ = writeln!(
        text,
        "-- {} match(es){shown} in {} of {} object(s) searched",
        result.match_count, result.objects_matched, result.objects_searched
    );
    for skipped in &result.skipped {
        let _ = writeln!(
            text,
            "not searched: {} ({})",
            skipped.object, skipped.reason
        );
    }
    for failed in &result.packages_failed {
        let _ = writeln!(
            text,
            "package not listed: {} ({})",
            failed.package, failed.message
        );
    }
    if !result.complete {
        let _ = writeln!(
            text,
            "-- incomplete: the objects above may hold more matches"
        );
    }
    out!("{text}");
}
