use std::fmt::Write as _;

use serde::Serialize;

use super::connect;
use crate::{
    cli::DocsArgs,
    output::{OutputFormat, print_json},
    reported::Reported,
};
use fractal::sap::docs::{DocsAnswer, DocsLink, DocsPage, read_docs_page, search_docs};

#[derive(Debug, Serialize)]
pub struct DocsOutput {
    ok: bool,
    profile: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    query: Option<String>,
    /// `page`, or `hits` when the query has no page of its own.
    answer: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    page: Option<PageOutput>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    hits: Vec<HitOutput>,
}

#[derive(Debug, Serialize)]
struct PageOutput {
    /// What --page reads it by, where the page says.
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    title: String,
    path: Vec<LinkOutput>,
    text: String,
    links: Vec<LinkOutput>,
}

#[derive(Debug, Serialize)]
struct LinkOutput {
    text: String,
    page: String,
}

#[derive(Debug, Serialize)]
struct HitOutput {
    #[serde(skip_serializing_if = "Option::is_none")]
    group: Option<String>,
    title: String,
    page: String,
}

pub async fn docs(explicit_profile: Option<&str>, args: &DocsArgs) -> Result<DocsOutput, Reported> {
    let (profile_name, _profile, client) = connect(explicit_profile).await?;
    let (query, answer) = if let Some(name) = &args.page {
        (None, DocsAnswer::Page(read_docs_page(&client, name).await?))
    } else {
        let query = args.query.join(" ");
        let answer = search_docs(&client, &query).await?;
        (Some(query), answer)
    };
    Ok(match answer {
        DocsAnswer::Page(page) => DocsOutput {
            ok: true,
            profile: profile_name,
            query,
            answer: "page",
            page: Some(page_output(page)),
            hits: Vec::new(),
        },
        DocsAnswer::Hits(hits) => DocsOutput {
            ok: true,
            profile: profile_name,
            query,
            answer: "hits",
            page: None,
            hits: hits
                .into_iter()
                .map(|hit| HitOutput {
                    group: hit.group,
                    title: hit.title,
                    page: hit.page,
                })
                .collect(),
        },
    })
}

fn page_output(page: DocsPage) -> PageOutput {
    let links = |links: Vec<DocsLink>| {
        links
            .into_iter()
            .map(|link| LinkOutput {
                text: link.text,
                page: link.page,
            })
            .collect()
    };
    PageOutput {
        name: page.name,
        title: page.title,
        path: links(page.path),
        text: page.text,
        links: links(page.links),
    }
}

pub fn print_docs(result: &DocsOutput, output: OutputFormat) {
    if matches!(output, OutputFormat::Json) {
        print_json(result);
        return;
    }
    let mut text = String::new();
    if let Some(page) = &result.page {
        let path: Vec<&str> = page.path.iter().map(|link| link.text.as_str()).collect();
        let name = page
            .name
            .as_ref()
            .map_or_else(String::new, |name| format!(" ({name})"));
        let _ = writeln!(text, "{}{name}", page.title);
        if !path.is_empty() {
            let _ = writeln!(text, "{}", path.join(" > "));
        }
        let _ = writeln!(text, "\n{}\n", page.text);
        if !page.links.is_empty() {
            let _ = writeln!(text, "Links (read with --page):");
            for link in &page.links {
                let _ = writeln!(text, "  {:<32} {}", link.page, link.text);
            }
        }
    } else {
        let mut group = None;
        for hit in &result.hits {
            if hit.group != group {
                group.clone_from(&hit.group);
                let _ = writeln!(text, "{}", hit.group.as_deref().unwrap_or("Other"));
            }
            let _ = writeln!(text, "  {:<32} {}", hit.page, hit.title);
        }
        let _ = writeln!(text, "-- read one with `fractal docs --page NAME`");
    }
    out!("{text}");
}
