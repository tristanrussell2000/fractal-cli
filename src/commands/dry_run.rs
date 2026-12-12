//! The one line every dry run prints on stderr.
//!
//! A dry run succeeds and exits 0, and captured output is JSON, where the
//! `dry_run` field is easy to miss. Stderr stays visible when stdout is
//! captured, so a caller that only checks the exit code still sees it.

/// How to make the same command write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToWrite {
    AddExecute,
    DropDryRun,
}

#[must_use]
pub fn notice(to_write: ToWrite) -> String {
    let how = match to_write {
        ToWrite::AddExecute => "run it again with --execute to write",
        ToWrite::DropDryRun => "run it again without --dry-run to write",
    };
    format!("dry run: nothing was written; {how}")
}

/// Prints [`notice`] on stderr when `dry_run` is set.
pub fn announce(dry_run: bool, to_write: ToWrite) {
    if dry_run {
        eprintln!("{}", notice(to_write));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_nothing_was_written_and_how_to_write() {
        let table = notice(ToWrite::AddExecute);
        assert!(table.starts_with("dry run: nothing was written"));
        assert!(table.contains("--execute"));
        assert!(notice(ToWrite::DropDryRun).contains("without --dry-run"));
    }
}
