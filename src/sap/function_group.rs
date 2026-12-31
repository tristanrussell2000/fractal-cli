//! A function group's parts: its modules and its includes.
//!
//! A group's own source is only its generated main program; the code is in
//! its function modules and includes, each with its own URI under the group,
//! its own lock and its own activation. The group's object structure lists
//! them all with their source URIs. A group's includes are missing from
//! SAP's repository search, but SAP names every one `L<group>` plus three
//! characters, so the name alone says which group to look in.

use serde::Serialize;
use thiserror::Error;

use super::{
    adt_object_uri::SOURCE_SUFFIX,
    client::{SapClient, SapClientError},
    find_attribute_value, find_children, find_non_empty_attribute,
    repository_kind::{AdtObjectType, RepositoryKind, uri_under},
};
use crate::reportable_error::{Report, ReportableError};

const GROUPS: &str = "/sap/bc/adt/functions/groups";

#[derive(Debug, Error)]
pub enum FunctionGroupError {
    #[error(transparent)]
    Sap(#[from] SapClientError),
    #[error("SAP returned a malformed function group structure: {0}")]
    Parse(#[from] roxmltree::Error),
}

impl ReportableError for FunctionGroupError {
    fn report(&self) -> Report {
        match self {
            Self::Sap(error) => error.report(),
            Self::Parse(_) => Report::new("function_group_structure_malformed"),
        }
    }
}

/// One function module or include of a group.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GroupPart {
    /// `FUNC` or `INCL`.
    pub kind: &'static str,
    pub name: String,
    pub uri: String,
}

impl GroupPart {
    #[must_use]
    pub fn repository_kind(&self) -> RepositoryKind {
        RepositoryKind::parse(self.kind).unwrap_or(RepositoryKind::Other)
    }
}

/// Reads a group's modules and includes, modules first, each in SAP's order.
///
/// # Errors
///
/// Returns [`FunctionGroupError`] when the structure cannot be read or parsed.
pub async fn group_parts(
    sap: &SapClient,
    group_uri: &str,
    version: &str,
) -> Result<Vec<GroupPart>, FunctionGroupError> {
    let xml = sap
        .get_text_with_query(
            &format!("{}/objectstructure", group_uri.trim_end_matches('/')),
            &[("version", version)],
        )
        .await?;
    Ok(parse_group_parts(&xml)?)
}

pub(super) fn parse_group_parts(xml: &str) -> Result<Vec<GroupPart>, roxmltree::Error> {
    let document = roxmltree::Document::parse(xml)?;
    let mut modules = Vec::new();
    let mut includes = Vec::new();
    for element in find_children(document.root_element(), "objectStructureElement") {
        let (Some(adt_type), Some(name)) = (
            find_non_empty_attribute(element, "type"),
            find_non_empty_attribute(element, "name"),
        ) else {
            continue;
        };
        let (kind, list) = match AdtObjectType::parse(&adt_type) {
            AdtObjectType::FugrFf => ("FUNC", &mut modules),
            AdtObjectType::FugrI => ("INCL", &mut includes),
            _ => continue,
        };
        let Some(uri) = find_children(element, "link")
            .filter_map(|link| find_attribute_value(link, "href"))
            .find_map(|href| href.strip_suffix(SOURCE_SUFFIX))
        else {
            continue;
        };
        list.push(GroupPart {
            kind,
            name,
            uri: uri.to_owned(),
        });
    }
    modules.extend(includes);
    Ok(modules)
}

/// Whether a URI is a function group's own, not one of its parts'.
#[must_use]
pub fn is_group_uri(uri: &str) -> bool {
    uri.trim_end_matches('/')
        .strip_prefix(GROUPS)
        .and_then(|rest| rest.strip_prefix('/'))
        .is_some_and(|group| !group.is_empty() && !group.contains('/'))
}

/// The group a module's or include's URI lies under, by name.
#[must_use]
pub fn group_of_part(uri: &str) -> Option<String> {
    let rest = uri.strip_prefix(GROUPS)?.strip_prefix('/')?;
    let (group, part) = rest.split_once('/')?;
    (part.starts_with("fmodules/") || part.starts_with("includes/")).then(|| {
        group
            .replace("%2f", "/")
            .replace("%2F", "/")
            .to_ascii_uppercase()
    })
}

/// The URI a function group's include would have, by SAP's naming rule:
/// `L` + group + three characters, with a namespace in front of the `L`.
#[must_use]
pub fn group_include_uri(name: &str) -> Option<String> {
    let name = name.trim().to_ascii_uppercase();
    let (namespace, local) = match name.strip_prefix('/') {
        Some(rest) => {
            let (namespace, local) = rest.split_once('/')?;
            (format!("/{namespace}/"), local.to_owned())
        }
        None => (String::new(), name.clone()),
    };
    let group = local.strip_prefix('L')?;
    let group = group.get(..group.len().checked_sub(3)?)?;
    if group.is_empty() {
        return None;
    }
    let group_uri = uri_under(GROUPS, &format!("{namespace}{group}"));
    Some(uri_under(&format!("{group_uri}/includes"), &name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_group_lists_its_modules_then_its_includes() {
        let xml = r#"<abapsource:objectStructureElement xmlns:abapsource="http://www.sap.com/adt/abapsource" xmlns:adtcore="http://www.sap.com/adt/core" xmlns:atom="http://www.w3.org/2005/Atom" adtcore:name="ZSAMPLE" adtcore:type="FUGR/F">
<abapsource:objectStructureElement adtcore:name="LZSAMPLETOP" adtcore:type="FUGR/I"><atom:link rel="http://www.sap.com/adt/relations/source/definitionIdentifier" href="/sap/bc/adt/functions/groups/zsample/includes/lzsampletop/source/main"/></abapsource:objectStructureElement>
<abapsource:objectStructureElement adtcore:name="Z_SAMPLE_READ" adtcore:type="FUGR/FF"><atom:link rel="http://www.sap.com/adt/relations/source/definitionIdentifier" href="/sap/bc/adt/functions/groups/zsample/fmodules/z_sample_read/source/main"/></abapsource:objectStructureElement>
<abapsource:objectStructureElement adtcore:name="GV_COUNT" adtcore:type="FUGR/PD"><atom:link rel="http://www.sap.com/adt/relations/source/definitionIdentifier" href="/sap/bc/adt/functions/groups/zsample/includes/lzsampletop/source/main#type=FUGR%2FPD;name=GV_COUNT"/></abapsource:objectStructureElement>
</abapsource:objectStructureElement>"#;
        assert_eq!(
            parse_group_parts(xml).unwrap(),
            [
                GroupPart {
                    kind: "FUNC",
                    name: "Z_SAMPLE_READ".to_owned(),
                    uri: "/sap/bc/adt/functions/groups/zsample/fmodules/z_sample_read".to_owned(),
                },
                GroupPart {
                    kind: "INCL",
                    name: "LZSAMPLETOP".to_owned(),
                    uri: "/sap/bc/adt/functions/groups/zsample/includes/lzsampletop".to_owned(),
                },
            ]
        );
    }

    #[test]
    fn an_include_name_says_its_group() {
        assert_eq!(
            group_include_uri("lzsampletop").as_deref(),
            Some("/sap/bc/adt/functions/groups/zsample/includes/lzsampletop")
        );
        assert_eq!(
            group_include_uri("/ACME/LSAMPLEF01").as_deref(),
            Some("/sap/bc/adt/functions/groups/%2facme%2fsample/includes/%2facme%2flsamplef01")
        );
        assert_eq!(group_include_uri("ZSAMPLE_INCLUDE"), None);
        assert_eq!(group_include_uri("LTOP"), None);
    }

    #[test]
    fn a_part_uri_names_its_group() {
        assert_eq!(
            group_of_part("/sap/bc/adt/functions/groups/%2facme%2fsample/includes/x").as_deref(),
            Some("/ACME/SAMPLE")
        );
        assert_eq!(
            group_of_part("/sap/bc/adt/functions/groups/zsample/fmodules/z_sample_read").as_deref(),
            Some("ZSAMPLE")
        );
        assert_eq!(group_of_part("/sap/bc/adt/functions/groups/zsample"), None);
        assert_eq!(group_of_part("/sap/bc/adt/programs/includes/zsample"), None);
    }
}
