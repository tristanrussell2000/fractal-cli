use serde::Serialize;

use fractal::sap::table::TableColumn;

/// A longer cell is printed whole and pushes its own row out of line, instead
/// of widening the column for every row.
const MAX_PADDED_CELL_WIDTH: usize = 40;

#[derive(Debug, Serialize)]
pub(super) struct ColumnOutput {
    pub(super) name: String,
    /// Only present when the caller asked for types; omitted entirely
    /// otherwise, so the default shape is unchanged.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) declared_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) is_key: Option<bool>,
    pub(super) sap_type: Option<String>,
    pub(super) col_type: Option<String>,
    pub(super) length: Option<u32>,
    pub(super) description: Option<String>,
}

pub(super) fn map_columns(columns: Vec<TableColumn>) -> Vec<ColumnOutput> {
    columns
        .into_iter()
        .map(|column| ColumnOutput {
            name: column.name,
            declared_type: None,
            is_key: None,
            sap_type: column.sap_type,
            col_type: column.col_type,
            length: column.length,
            description: column.description,
        })
        .collect()
}

/// A grid column that is only a heading: the metadata fields describe SAP
/// table columns and mean nothing for a rendered-only grid.
pub(super) fn plain_column(name: &str) -> ColumnOutput {
    ColumnOutput {
        name: name.to_owned(),
        declared_type: None,
        is_key: None,
        sap_type: None,
        col_type: None,
        length: None,
        description: None,
    }
}

pub(super) fn render_grid(columns: &[ColumnOutput], rows: &[Vec<String>]) -> String {
    if columns.is_empty() {
        return "(no columns)\n".to_owned();
    }

    let rows: Vec<Vec<String>> = rows
        .iter()
        .map(|row| row.iter().map(|cell| normalize_cell(cell)).collect())
        .collect();
    let widths: Vec<usize> = columns
        .iter()
        .enumerate()
        .map(|(index, column)| {
            rows.iter()
                .filter_map(|row| row.get(index))
                .map(|cell| cell.chars().count())
                .filter(|width| *width <= MAX_PADDED_CELL_WIDTH)
                .chain(std::iter::once(column.name.chars().count()))
                .max()
                .unwrap_or_default()
        })
        .collect();
    let headers: Vec<String> = columns.iter().map(|column| column.name.clone()).collect();
    let mut output = String::new();
    write_row(&mut output, &headers, &widths);
    let separators: Vec<String> = widths.iter().map(|width| "-".repeat(*width)).collect();
    write_row(&mut output, &separators, &widths);
    for row in &rows {
        write_row(&mut output, row, &widths);
    }
    output
}

fn normalize_cell(cell: &str) -> String {
    cell.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn write_row(output: &mut String, cells: &[String], widths: &[usize]) {
    let padded: Vec<String> = widths
        .iter()
        .enumerate()
        .map(|(index, width)| format!("{:<width$}", cells.get(index).map_or("", String::as_str)))
        .collect();
    output.push_str(padded.join("  ").trim_end());
    output.push('\n');
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_rows_and_normalizes_multiline_cells() {
        let columns = vec![ColumnOutput {
            name: "NOTE".to_owned(),
            declared_type: None,
            is_key: None,
            sap_type: None,
            col_type: None,
            length: None,
            description: None,
        }];
        let rendered = render_grid(&columns, &[vec!["first\nsecond".to_owned()]]);

        assert!(rendered.contains("NOTE"));
        assert!(rendered.contains("first second"));
    }

    #[test]
    fn a_long_cell_is_whole_and_does_not_widen_its_column() {
        let long = "x".repeat(60);
        let row = |name: &str| vec![name.to_owned(), "ok".to_owned()];
        let rendered = render_grid(
            &[plain_column("NAME"), plain_column("STATE")],
            &[row("short"), row(&long)],
        );

        assert_eq!(
            rendered,
            format!("NAME   STATE\n-----  -----\nshort  ok\n{long}  ok\n")
        );
    }
}
