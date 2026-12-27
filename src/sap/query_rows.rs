//! Reading a freestyle query's rows by column name, and quoting values into
//! the statements that produce them.

use super::table::QueryResult;
use std::collections::BTreeMap;

pub(super) fn literal(value: &str) -> String {
    value.replace('\'', "''")
}

pub(super) fn in_list<S: AsRef<str>>(values: &[S]) -> String {
    values
        .iter()
        .map(|value| format!("'{}'", literal(value.as_ref())))
        .collect::<Vec<_>>()
        .join(", ")
}

pub(super) struct Rows<'a> {
    result: &'a QueryResult,
    columns: BTreeMap<String, usize>,
}

impl<'a> Rows<'a> {
    pub(super) fn new(result: &'a QueryResult) -> Self {
        let columns = result
            .columns
            .iter()
            .enumerate()
            .map(|(index, column)| (column.name.to_ascii_uppercase(), index))
            .collect();
        Self { result, columns }
    }

    pub(super) fn each(&self) -> impl Iterator<Item = Row<'_>> {
        self.result
            .rows
            .iter()
            .map(|cells| Row { rows: self, cells })
    }
}

pub(super) struct Row<'a> {
    rows: &'a Rows<'a>,
    cells: &'a [String],
}

impl Row<'_> {
    pub(super) fn raw(&self, column: &str) -> &str {
        self.rows
            .columns
            .get(column)
            .and_then(|index| self.cells.get(*index))
            .map_or("", String::as_str)
    }

    pub(super) fn get(&self, column: &str) -> String {
        self.raw(column).trim().to_owned()
    }

    pub(super) fn optional(&self, column: &str) -> Option<String> {
        Some(self.get(column)).filter(|value| !value.is_empty())
    }
}
