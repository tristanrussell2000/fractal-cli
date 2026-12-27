//! The transport tables, as the freestyle preview answers for them.

use std::fmt::Write as _;

use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{body_string_contains, method, path},
};

pub const FREESTYLE_PATH: &str = "/sap/bc/adt/datapreview/freestyle";

/// A preview of the given columns and rows.
pub fn preview(columns: &[&str], rows: &[Vec<&str>]) -> String {
    let mut xml = String::from(
        r#"<dataPreview:tableData xmlns:dataPreview="http://www.sap.com/adt/dataPreview">"#,
    );
    let _ = write!(
        xml,
        "<dataPreview:totalRows>{}</dataPreview:totalRows>",
        rows.len()
    );
    for (index, column) in columns.iter().enumerate() {
        let _ = write!(
            xml,
            r#"<dataPreview:columns><dataPreview:metadata dataPreview:name="{column}"/><dataPreview:dataSet>"#
        );
        for row in rows {
            let _ = write!(xml, "<dataPreview:data>{}</dataPreview:data>", row[index]);
        }
        xml.push_str("</dataPreview:dataSet></dataPreview:columns>");
    }
    xml.push_str("</dataPreview:tableData>");
    xml
}

/// Modifiable workbench requests owned by `DEVELOPER`, each with its number,
/// text and target (empty for a local request).
pub fn requests(rows: &[(&str, &str, &str)]) -> String {
    preview(
        &[
            "TRKORR",
            "TRFUNCTION",
            "TRSTATUS",
            "TARSYSTEM",
            "AS4USER",
            "AS4DATE",
            "AS4TIME",
            "AS4TEXT",
        ],
        &rows
            .iter()
            .map(|(number, text, target)| {
                vec![
                    *number,
                    "K",
                    "D",
                    *target,
                    "DEVELOPER",
                    "20261227",
                    "101500",
                    *text,
                ]
            })
            .collect::<Vec<_>>(),
    )
}

/// The request query alone reads `AS4DATE`.
pub fn request_query() -> wiremock::matchers::BodyContainsMatcher {
    body_string_contains("h~as4date")
}

/// Answers every other read (tasks, objects, keys) with no rows.
pub async fn mount_no_details(server: &MockServer) {
    Mock::given(method("POST"))
        .and(path(FREESTYLE_PATH))
        .respond_with(ResponseTemplate::new(200).set_body_string(preview(&["TRKORR"], &[])))
        .mount(server)
        .await;
}
