//! The system's own ABAP keyword documentation, as text.
//!
//! ADT serves it as HTML for Eclipse's help view: a search answers with a
//! page, a list of hits, or a page saying nothing was found, and the layout
//! differs between releases (and between a page reached by name and one
//! reached by search). What every page has is its path, a `span` of class
//! `path`; a hit list has none. Parsing keys on that, not on the layout.

use std::sync::LazyLock;

use regex::Regex;
use thiserror::Error;

use super::client::{SapClient, SapClientError};
use crate::reportable_error::{Report, ReportableError};

const DOCS_PATH: &str = "/sap/bc/adt/docu/abap/langu";
/// Wide enough that html2text never wraps a paragraph; the reader's terminal
/// can.
const TEXT_WIDTH: usize = 1000;

#[derive(Debug, Error)]
pub enum DocsError {
    #[error("the documentation has nothing for '{0}'")]
    NotFound(String),
    #[error("could not read the documentation: {0}")]
    Read(#[from] SapClientError),
    #[error("could not turn the documentation page into text: {0}")]
    Convert(String),
}

impl ReportableError for DocsError {
    fn report(&self) -> Report {
        match self {
            Self::NotFound(_) => Report::new("docs_not_found").with_hint(
                "Search with fewer or other words, such as a statement's first keywords (`LOOP AT`) or a topic (`determination`).",
            ),
            Self::Read(error) => error.report().with_code("docs_read_failed"),
            Self::Convert(_) => Report::new("docs_unreadable")
                .with_hint("SAP served a page Fractal could not convert into text."),
        }
    }
}

/// A link to another documentation page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocsLink {
    pub text: String,
    /// The page's name, such as `ABENBDL_DETERMINATIONS`.
    pub page: String,
}

/// One documentation page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocsPage {
    /// Its name, where the page says it.
    pub name: Option<String>,
    pub title: String,
    /// The pages above it, from the top.
    pub path: Vec<DocsLink>,
    pub text: String,
    /// The pages it links to, each once, in order.
    pub links: Vec<DocsLink>,
}

/// One entry of a search's hit list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocsHit {
    /// The heading it is listed under, such as `ABAP Programming Language`.
    pub group: Option<String>,
    pub title: String,
    pub page: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DocsAnswer {
    Page(DocsPage),
    Hits(Vec<DocsHit>),
}

/// Searches the documentation: a statement or term with its own page answers
/// with that page, anything else with the list of pages it appears in.
///
/// # Errors
///
/// Returns [`DocsError`] when nothing matches, the request fails, or the page
/// cannot be converted.
pub async fn search_docs(sap: &SapClient, query: &str) -> Result<DocsAnswer, DocsError> {
    let html = sap
        .get_text_with_query(DOCS_PATH, &[("query", query), ("language", "EN")])
        .await?;
    parse_answer(&html, query, None)
}

/// Reads one page by name.
///
/// # Errors
///
/// Returns [`DocsError`] for a name with no page, a failed request, or a page
/// that cannot be converted.
pub async fn read_docs_page(sap: &SapClient, name: &str) -> Result<DocsPage, DocsError> {
    let name = name.trim().to_ascii_uppercase();
    let html = sap
        .get_text_with_query(DOCS_PATH, &[("object", &name), ("language", "EN")])
        .await?;
    match parse_answer(&html, &name, Some(&name))? {
        DocsAnswer::Page(page) => Ok(page),
        DocsAnswer::Hits(_) => Err(DocsError::NotFound(name)),
    }
}

static PATH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?s)<span[^>]*class="path"[^>]*>(.*?)</span>"#).unwrap_or_else(|_| unreachable!())
});
static LINK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?s)<a\b[^>]*href="adtcom:[^"]*[?&;]object=([A-Za-z0-9_/]+)(?:&[^"]*)?"[^>]*>(.*?)</a>"#,
    )
    .unwrap_or_else(|_| unreachable!())
});
static ANY_LINK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)<a\b[^>]*>(.*?)</a>").unwrap_or_else(|_| unreachable!()));
static HEADING_OR_LINK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?s)<h2[^>]*>(.*?)</h2>|<b>(.*?)</b>|<a\b[^>]*href="adtcom:[^"]*[?&;]object=([A-Za-z0-9_/]+)(?:&[^"]*)?"[^>]*>(.*?)</a>"#)
        .unwrap_or_else(|_| unreachable!())
});
static TITLE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)<title>(.*?)</title>").unwrap_or_else(|_| unreachable!()));
static DOCUMENT_NAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"Document: [^(]*\(([A-Za-z0-9_/]+),|/sap/public/bc/abap/docu\?[^\x22]*object=([A-Za-z0-9_/]+)")
        .unwrap_or_else(|_| unreachable!())
});
static TAG: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"<[^>]+>").unwrap_or_else(|_| unreachable!()));

/// Reads an answer: nothing found, a page, or a hit list.
fn parse_answer(html: &str, asked: &str, name: Option<&str>) -> Result<DocsAnswer, DocsError> {
    if html.contains("couldn't find any results") || html.contains("No help topics found") {
        return Err(DocsError::NotFound(asked.to_owned()));
    }
    // A glossary entry opens with an empty path before its real one.
    let path = PATH
        .captures_iter(html)
        .find(|path| LINK.is_match(&path[1]))
        .or_else(|| PATH.captures(html));
    if let Some(path) = path {
        let span = path.get(0).map_or(0..0, |span| span.range());
        return parse_page(html, &path[1], span.end, name).map(DocsAnswer::Page);
    }
    let mut group = None;
    let mut hits = Vec::new();
    for found in HEADING_OR_LINK.captures_iter(html) {
        if let Some(heading) = found.get(1).or_else(|| found.get(2)) {
            group = Some(plain(heading.as_str())).filter(|heading| !heading.is_empty());
        } else if let (Some(page), Some(title)) = (found.get(3), found.get(4)) {
            hits.push(DocsHit {
                group: group.clone(),
                title: plain(title.as_str()),
                page: page.as_str().to_ascii_uppercase(),
            });
        }
    }
    if hits.is_empty() {
        return Err(DocsError::NotFound(asked.to_owned()));
    }
    Ok(DocsAnswer::Hits(hits))
}

fn parse_page(
    html: &str,
    path: &str,
    content_start: usize,
    name: Option<&str>,
) -> Result<DocsPage, DocsError> {
    let path_links = links_in(path);
    let after_last_link = path.rfind("</a>").map_or(path, |at| &path[at + 4..]);
    let trailing = plain(after_last_link)
        .trim_matches(|char: char| char.is_whitespace() || "→>".contains(char))
        .to_owned();
    let content = &html[content_start..];
    let text = html2text::config::plain_no_decorate()
        .string_from_read(ANY_LINK.replace_all(content, "$1").as_bytes(), TEXT_WIDTH)
        .map_err(|error| DocsError::Convert(error.to_string()))?;
    let text = tidy(&text);
    let title = TITLE
        .captures(html)
        .map(|title| {
            plain(&title[1])
                .trim_end_matches(" - ABAP Help")
                .trim()
                .to_owned()
        })
        .filter(|title| !title.is_empty() && title != "ABAP Keyword Documentation")
        .or_else(|| Some(trailing).filter(|trailing| !trailing.is_empty()))
        .unwrap_or_else(|| {
            text.lines()
                .find(|line| !line.trim().is_empty())
                .unwrap_or_default()
                .trim_start_matches('#')
                .trim()
                .to_owned()
        });
    let name = name.map(str::to_owned).or_else(|| {
        DOCUMENT_NAME.captures(html).and_then(|found| {
            found
                .get(1)
                .or_else(|| found.get(2))
                .map(|name| name.as_str().to_ascii_uppercase())
        })
    });
    let mut links: Vec<DocsLink> = Vec::new();
    for link in links_in(content) {
        if !links.iter().any(|seen| seen.page == link.page) {
            links.push(link);
        }
    }
    Ok(DocsPage {
        name,
        title,
        path: path_links,
        text,
        links,
    })
}

fn links_in(html: &str) -> Vec<DocsLink> {
    LINK.captures_iter(html)
        .map(|found| DocsLink {
            text: plain(&found[2]),
            page: found[1].to_ascii_uppercase(),
        })
        .collect()
}

/// Markup to one line of text.
fn plain(html: &str) -> String {
    let text = TAG.replace_all(html, " ");
    let text = text
        .replace("&nbsp;", " ")
        .replace("&rarr;", "→")
        .replace("&gt;", ">")
        .replace("&lt;", "<")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&");
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Trailing spaces off every line, and no more than one blank line in a row.
fn tidy(text: &str) -> String {
    let mut tidied = String::with_capacity(text.len());
    let mut blank = 0;
    for line in text.lines().map(str::trim_end) {
        blank = if line.is_empty() { blank + 1 } else { 0 };
        if blank <= 1 {
            tidied.push_str(line);
            tidied.push('\n');
        }
    }
    tidied.trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A page reached by name, as the older layout serves it.
    const PAGE: &str = r#"<html><head><title>RAP - determination - ABAP Help</title></head><body><div><a href="mailto:f1_help@sap.com?body=Document: RAP - determination (ABENBDL_DETERMINATIONS, EN, DEV, 758, )">Mail Feedback</a></div><div class="all"><span class="path"><a href="adtcom:/sap/bc/adt/docu/abap/langu?object=abenabap&amp;sap-language=EN" class="blue">ABAP - Help</a>&nbsp;&gt;&nbsp;<a href="adtcom:/sap/bc/adt/docu/abap/langu?object=abenbdl_body&amp;sap-language=EN" class="blue">Entity Behavior Body</a>&nbsp;&gt;&nbsp;</span><h1>RAP - determination</h1><h2>Syntax</h2><pre>determination DetName [on modify]
                      [{ field <a href="adtcom:/sap/bc/adt/docu/abap/langu?object=abenbdl_field&amp;version=X">Field1</a> }]</pre><p>A <a href="adtcom:/sap/bc/adt/docu/abap/langu?object=abenbdl_field&amp;version=X">field</a> &amp; a <a href="adtcom:/sap/bc/adt/docu/abap/langu?object=abenrap_luw_glosry&amp;version=X">RAP LUW</a>.</p></div></body></html>"#;

    #[test]
    fn a_page_gives_its_title_path_text_and_each_link_once() {
        let DocsAnswer::Page(page) = parse_answer(PAGE, "determination", None).unwrap() else {
            panic!("expected a page");
        };
        assert_eq!(page.name.as_deref(), Some("ABENBDL_DETERMINATIONS"));
        assert_eq!(page.title, "RAP - determination");
        assert_eq!(
            page.path
                .iter()
                .map(|link| link.page.as_str())
                .collect::<Vec<_>>(),
            ["ABENABAP", "ABENBDL_BODY"]
        );
        assert_eq!(
            page.links
                .iter()
                .map(|link| link.page.as_str())
                .collect::<Vec<_>>(),
            ["ABENBDL_FIELD", "ABENRAP_LUW_GLOSRY"]
        );
        // Link text joins the syntax without brackets of its own, so the
        // brackets left are the syntax's.
        assert!(page.text.contains("[{ field Field1 }]"), "{}", page.text);
        assert!(page.text.contains("A field & a RAP LUW."), "{}", page.text);
        assert!(!page.text.contains("Mail Feedback"), "{}", page.text);
    }

    #[test]
    fn a_glossary_entry_uses_the_path_that_has_links_not_the_empty_one() {
        let html = r#"<title>RAP transaction - ABAP Help</title><span class="path"></span> <span class="path"><a href="adtcom:/sap/bc/adt/docu/abap/langu?object=abenabap&sap-language=EN">ABAP Help</a>&nbsp;&gt;&nbsp;<a href="adtcom:/sap/bc/adt/docu/abap/langu?object=abenabap_glossary">ABAP Glossary</a>&nbsp;&gt;&nbsp;</span><p><span class="glosry">RAP transaction</span></p><p>A RAP transaction ...</p>"#;
        let DocsAnswer::Page(page) = parse_answer(html, "x", None).unwrap() else {
            panic!("expected a page");
        };
        assert_eq!(page.path.len(), 2);
        assert!(page.links.is_empty());
        assert_eq!(page.text, "RAP transaction\n\nA RAP transaction ...");
    }

    #[test]
    fn a_page_reached_by_search_takes_its_title_from_the_end_of_its_path() {
        let html = r#"<title>ABAP Keyword Documentation</title><body><div class="topnav"><a href="https://dev.example/sap/public/bc/abap/docu?sap-language=EN&amp;object=ABAPCOMMIT_ENTITIES">Web Version</a></div><div id="main"><span xmlns="" class="path"><a href="adtcom:/sap/bc/adt/docu/abap/langu?sap-language=EN&amp;object=abenabap">ABAP - Keyword Documentation</a> &rarr;&nbsp;COMMIT ENTITIES</span><h1>COMMIT ENTITIES</h1></div></body>"#;
        let DocsAnswer::Page(page) = parse_answer(html, "commit entities", None).unwrap() else {
            panic!("expected a page");
        };
        assert_eq!(page.title, "COMMIT ENTITIES");
        assert_eq!(page.name.as_deref(), Some("ABAPCOMMIT_ENTITIES"));
    }

    #[test]
    fn a_hit_list_keeps_each_entry_under_its_heading_in_both_layouts() {
        let newer = r#"<div class="column-right"><h2 xmlns="">ABAP Programming Language</h2><span class="tab"><a href="adtcom:/sap/bc/adt/docu/abap/langu?sap-language=EN&amp;object=ABAPLOOP_AT_ITAB_VARIANTS" class="blue">LOOP AT itab, ABAP Statement</a></span><h2>Obsolete ABAP Language Elements</h2><span class="tab"><a href="adtcom:/sap/bc/adt/docu/abap/langu?object=ABAPLOOP_AT_DBTAB">LOOP AT dbtab, Obsolete ABAP Statement</a></span></div>"#;
        let older = r#"<span class="h3">Search Result from ABAP Index</span><b>ABAP Programming Language</b><br>&nbsp;<a href="adtcom:/sap/bc/adt/docu/abap/langu?object=ABAPLOOP_AT_GROUP&amp;anchor=@@x@@" class="blue">LOOP AT GROUP, ABAP Statement</a>"#;
        let DocsAnswer::Hits(hits) = parse_answer(newer, "loop at", None).unwrap() else {
            panic!("expected hits");
        };
        assert_eq!(
            hits,
            [
                DocsHit {
                    group: Some("ABAP Programming Language".to_owned()),
                    title: "LOOP AT itab, ABAP Statement".to_owned(),
                    page: "ABAPLOOP_AT_ITAB_VARIANTS".to_owned(),
                },
                DocsHit {
                    group: Some("Obsolete ABAP Language Elements".to_owned()),
                    title: "LOOP AT dbtab, Obsolete ABAP Statement".to_owned(),
                    page: "ABAPLOOP_AT_DBTAB".to_owned(),
                },
            ]
        );
        let DocsAnswer::Hits(hits) = parse_answer(older, "loop at", None).unwrap() else {
            panic!("expected hits");
        };
        assert_eq!(hits[0].group.as_deref(), Some("ABAP Programming Language"));
        assert_eq!(hits[0].page, "ABAPLOOP_AT_GROUP");
    }

    #[test]
    fn a_full_text_search_link_is_not_listed_as_a_page() {
        let html = r#"<b>Glossary Entries</b><a href="adtcom:/sap/bc/adt/docu/abap/langu?object=abenfts%22sap luw%22&sap-language=EN">Full text search</a><a href="adtcom:/sap/bc/adt/docu/abap/langu?object=ABENSAP_LUW_GLOSRY&sap-language=EN">SAP LUW</a>"#;
        let DocsAnswer::Hits(hits) = parse_answer(html, "sap luw", None).unwrap() else {
            panic!("expected hits");
        };
        assert_eq!(
            hits.iter().map(|hit| hit.page.as_str()).collect::<Vec<_>>(),
            ["ABENSAP_LUW_GLOSRY"]
        );
    }

    #[test]
    fn both_releases_ways_of_finding_nothing_are_not_found() {
        for html in [
            r#"<div class="column-right">We couldn't find any results for "xyzzy"</div>"#,
            r#"<title>No Documentation Found - ABAP Help</title><span class="path"><a href="adtcom:/x?object=abenabap">Entry page</a></span>No help topics found!"#,
        ] {
            let error = parse_answer(html, "xyzzy", None).unwrap_err();
            assert_eq!(error.code(), "docs_not_found");
        }
    }
}
