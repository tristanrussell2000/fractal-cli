//! The freestyle preview's answer, for tests that read tables.

use std::fmt::Write as _;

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
