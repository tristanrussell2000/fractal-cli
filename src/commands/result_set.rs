//! The rows `query` and `table data` return, as each output prints them.

use serde::{Serialize, Serializer, ser::SerializeMap};
use serde_json::Value;

use super::tabular::{ColumnOutput, map_columns, render_grid};
use crate::output::print_raw;
use fractal::sap::table::TableColumn;

/// Serializes as `columns` and `rows`, each row an object keyed by column name.
/// SAP refuses a statement that returns two columns of one name.
#[derive(Debug)]
pub(super) struct ResultSet {
    pub(super) columns: Vec<ColumnOutput>,
    rows: Vec<Vec<Value>>,
}

impl ResultSet {
    pub(super) fn new(columns: Vec<TableColumn>, rows: Vec<Vec<String>>) -> Self {
        let rows = rows
            .into_iter()
            .map(|row| {
                row.into_iter()
                    .zip(&columns)
                    .map(|(cell, column)| cell_value(cell, column.sap_type.as_deref()))
                    .collect()
            })
            .collect();
        Self {
            columns: map_columns(columns),
            rows,
        }
    }

    pub(super) fn grid(&self) -> String {
        let rows: Vec<Vec<String>> = self
            .rows
            .iter()
            .map(|row| row.iter().map(cell_text).collect())
            .collect();
        render_grid(&self.columns, &rows)
    }

    /// What `--raw` prints: the rows, and on stderr that more of them follow.
    pub(super) fn print_raw(&self, next_offset: Option<usize>) {
        let note = next_offset.map(|next| {
            format!(
                "more rows follow: raise --limit (at most 5,000), or continue with --offset {next}"
            )
        });
        print_raw(&self.tab_separated(), note.as_deref());
    }

    /// A header line and one line per row, separated by tabs.
    fn tab_separated(&self) -> String {
        let header: Vec<&str> = self
            .columns
            .iter()
            .map(|column| column.name.as_str())
            .collect();
        let mut text = header.join("\t");
        text.push('\n');
        for row in &self.rows {
            let cells: Vec<String> = row.iter().map(|cell| escaped(&cell_text(cell))).collect();
            text.push_str(&cells.join("\t"));
            text.push('\n');
        }
        text
    }
}

impl Serialize for ResultSet {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let rows: Vec<RowObject<'_>> = self
            .rows
            .iter()
            .map(|cells| RowObject {
                columns: &self.columns,
                cells,
            })
            .collect();
        let mut map = serializer.serialize_map(Some(2))?;
        map.serialize_entry("columns", &self.columns)?;
        map.serialize_entry("rows", &rows)?;
        map.end()
    }
}

struct RowObject<'a> {
    columns: &'a [ColumnOutput],
    cells: &'a [Value],
}

impl Serialize for RowObject<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_map(
            self.columns
                .iter()
                .map(|column| &column.name)
                .zip(self.cells),
        )
    }
}

/// SAP writes a number with its sign last and a space in place of a plus.
///
/// Decimals stay text: a JSON reader that parses them as doubles would change
/// the digits of a long one, a `TIMESTAMPL` for example.
fn cell_value(cell: String, sap_type: Option<&str>) -> Value {
    match sap_type {
        Some("I" | "8" | "b" | "s") => {
            let number = sign_first(&cell);
            number
                .parse::<i64>()
                .map_or_else(|_| Value::from(number), Value::from)
        }
        Some("F") => cell
            .parse::<f64>()
            .map_or_else(|_| Value::from(cell), Value::from),
        Some("P") => Value::from(sign_first(&cell)),
        _ => Value::from(cell),
    }
}

fn sign_first(number: &str) -> String {
    let number = number.trim();
    number
        .strip_suffix('-')
        .map_or_else(|| number.to_owned(), |digits| format!("-{digits}"))
}

fn cell_text(cell: &Value) -> String {
    cell.as_str()
        .map_or_else(|| cell.to_string(), str::to_owned)
}

fn escaped(cell: &str) -> String {
    cell.replace('\\', "\\\\")
        .replace('\t', "\\t")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result(columns: &[(&str, &str)], rows: &[&[&str]]) -> ResultSet {
        ResultSet::new(
            columns
                .iter()
                .map(|(name, sap_type)| TableColumn {
                    name: (*name).to_owned(),
                    sap_type: Some((*sap_type).to_owned()),
                    col_type: None,
                    length: None,
                    description: None,
                })
                .collect(),
            rows.iter()
                .map(|row| row.iter().map(|cell| (*cell).to_owned()).collect())
                .collect(),
        )
    }

    #[test]
    fn rows_are_objects_in_column_order_with_numbers_as_numbers() {
        let result = result(
            &[
                ("POSITION", "N"),
                ("N", "8"),
                ("EXP10", "s"),
                ("RATE", "P"),
                ("FACTOR", "F"),
                ("CHANGED_AT", "P"),
            ],
            &[&[
                "0005",
                "269 ",
                "5-",
                "12.50-",
                "-1.2345678000000000E+04",
                "20261103181954.1234567 ",
            ]],
        );

        let json = serde_json::to_string(&result).unwrap();
        assert!(
            json.contains(
                r#""rows":[{"POSITION":"0005","N":269,"EXP10":-5,"RATE":"-12.50","FACTOR":-12345.678,"CHANGED_AT":"20261103181954.1234567"}]"#
            ),
            "{json}"
        );
    }

    #[test]
    fn tab_separated_rows_keep_one_line_each_and_every_character() {
        let long = "x".repeat(60);
        let result = result(
            &[("N", "I"), ("NOTE", "C")],
            &[&["7-", "a\tb\r\nc\\d"], &["1 ", &long]],
        );

        assert_eq!(
            result.tab_separated(),
            format!("N\tNOTE\n-7\ta\\tb\\r\\nc\\\\d\n1\t{long}\n")
        );
    }
}
