use std::fmt::Write as _;

use serde::Serialize;

use super::{connect, connect_other, object::version_name, object_grep::target};
use crate::{
    cli::CompareArgs,
    output::{OutputFormat, print_json},
    reported::Reported,
};
use fractal::sap::{
    object_address::object_uri,
    object_compare::{ObjectComparison, Side, Verdict, compare_objects},
};

#[derive(Debug, Serialize)]
pub struct ObjectCompareOutput {
    ok: bool,
    profile: String,
    with: String,
    version: &'static str,
    identical: usize,
    layout_only: usize,
    different: usize,
    missing: usize,
    objects: Vec<ObjectOutput>,
}

#[derive(Debug, Serialize)]
struct ObjectOutput {
    /// `TYPE:NAME`.
    object: String,
    verdict: Verdict,
    parts: Vec<PartOutput>,
}

#[derive(Debug, Serialize)]
struct PartOutput {
    /// `source`, a class include, or `document`.
    part: String,
    verdict: Verdict,
    /// The profile that lacks it.
    #[serde(skip_serializing_if = "Option::is_none")]
    missing_on: Option<String>,
    /// Bookkeeping attributes whose values differed and were not counted.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    ignored: Vec<String>,
    /// From this profile's copy to the other's.
    #[serde(skip_serializing_if = "Option::is_none")]
    diff: Option<String>,
}

pub async fn object_compare(
    explicit_profile: Option<&str>,
    args: &CompareArgs,
) -> Result<ObjectCompareOutput, Reported> {
    let (profile_name, profile, client) = connect(explicit_profile).await?;
    let other = connect_other(&args.with, &profile)?;
    let sides = [
        Side {
            profile: &profile_name,
            sap: &client,
        },
        Side {
            profile: &args.with,
            sap: &other,
        },
    ];
    let mut targets = Vec::with_capacity(args.objects.len());
    for address in &args.objects {
        targets.push(target(&object_uri(&client, address).await?));
    }
    let compared = compare_objects([&sides[0], &sides[1]], targets, args.version.into()).await?;
    let count = |verdict| {
        compared
            .iter()
            .filter(|compared| compared.verdict == verdict)
            .count()
    };
    let names = [profile_name.as_str(), args.with.as_str()];
    Ok(ObjectCompareOutput {
        ok: true,
        identical: count(Verdict::Identical),
        layout_only: count(Verdict::LayoutOnly),
        different: count(Verdict::Different),
        missing: count(Verdict::Missing),
        objects: compared
            .into_iter()
            .map(|compared| object_output(compared, names))
            .collect(),
        profile: profile_name.clone(),
        with: args.with.clone(),
        version: version_name(args.version),
    })
}

fn object_output(compared: ObjectComparison, names: [&str; 2]) -> ObjectOutput {
    ObjectOutput {
        object: format!("{}:{}", compared.target.kind.as_str(), compared.target.name),
        verdict: compared.verdict,
        parts: compared
            .parts
            .into_iter()
            .map(|part| PartOutput {
                part: part.part,
                verdict: part.verdict,
                missing_on: part.missing_on.map(|side| names[side].to_owned()),
                ignored: part.ignored,
                diff: part.diff,
            })
            .collect(),
    }
}

const fn verdict_word(verdict: Verdict) -> &'static str {
    match verdict {
        Verdict::Identical => "identical",
        Verdict::LayoutOnly => "layout only",
        Verdict::Different => "different",
        Verdict::Missing => "missing",
    }
}

pub fn print_object_compare(result: &ObjectCompareOutput, output: OutputFormat) {
    if matches!(output, OutputFormat::Json) {
        print_json(result);
        return;
    }
    let mut text = format!(
        "{} against {}: {} identical, {} layout only, {} different, {} missing\n",
        result.profile,
        result.with,
        result.identical,
        result.layout_only,
        result.different,
        result.missing
    );
    for object in &result.objects {
        let _ = writeln!(text, "{}: {}", object.object, verdict_word(object.verdict));
        if object.parts.len() > 1 || object.verdict == Verdict::Missing {
            for part in &object.parts {
                let missing = part
                    .missing_on
                    .as_ref()
                    .map_or_else(String::new, |profile| format!(" on {profile}"));
                let _ = writeln!(
                    text,
                    "  {}: {}{missing}",
                    part.part,
                    verdict_word(part.verdict)
                );
            }
        }
        for diff in object.parts.iter().filter_map(|part| part.diff.as_ref()) {
            let _ = write!(text, "{diff}");
        }
    }
    out!("{text}");
}
