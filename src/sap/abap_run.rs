//! `fractal run`: ABAP the caller wrote, run in the executor class.

use thiserror::Error;

use super::{
    client::SapClient,
    editable_source::EditableAdtObjectType,
    exec_class::{
        ExecClassError, executor_class_name, new_run_id, rerun_executor, run_generated_source,
    },
    executor_lock::{ExecutorLockError, lock_executor},
};
use crate::journal::JournalError;
use crate::journal::entry::ObjectRef;
use crate::journal::recorder::Journal;
use crate::reportable_error::{Report, ReportableError};

/// How the run's database work ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunMode {
    Commit,
    Rollback,
}

/// What a run printed, and the journal entry that records it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunOutcome {
    /// Every line the code wrote through `out->write( )`, in order.
    pub output: Vec<String>,
    /// Absent for a rolled-back run, which changes nothing and records nothing.
    pub journal_entry: Option<String>,
}

#[derive(Debug, Error)]
pub enum RunError {
    #[error("there is no code to run")]
    Empty,
    #[error("line {line} commits, so --rollback cannot hold: {statement}")]
    CommitsInRollback { line: usize, statement: String },
    #[error("the code did not compile: {source}")]
    DoesNotCompile {
        /// Lines of the generated class above the caller's first line.
        offset: usize,
        #[source]
        source: Box<ExecClassError>,
    },
    #[error(transparent)]
    Executor(Box<ExecClassError>),
    #[error(transparent)]
    Lock(#[from] ExecutorLockError),
    #[error(transparent)]
    Journal(#[from] JournalError),
    #[error("{exception}: {text}")]
    Raised {
        exception: String,
        text: String,
        /// What the code printed before it raised.
        output: Vec<String>,
    },
    #[error("the executor ran, but not this code: another run replaced it first")]
    NotThisRun,
}

impl From<ExecClassError> for RunError {
    fn from(error: ExecClassError) -> Self {
        Self::Executor(Box::new(error))
    }
}

impl ReportableError for RunError {
    fn report(&self) -> Report {
        match self {
            Self::Empty => Report::new("run_code_empty")
                .with_hint("Pass the body of a method: ABAP statements, with `out->write( )` to print."),
            Self::CommitsInRollback { .. } => Report::new("run_commits_in_rollback").with_hint(
                "A commit inside the code would make the rollback a lie. Remove it, or run with --commit.",
            ),
            Self::DoesNotCompile { offset, source } => source
                .report()
                .with_code("run_does_not_compile")
                .led_by(&format!(
                    "Line numbers count from the generated class: subtract {offset} for a line of your code."
                )),
            Self::Executor(error) => error.report(),
            Self::Lock(error) => error.report(),
            Self::Journal(error) => error.report(),
            Self::Raised { .. } => Report::new("run_raised").with_hint(
                "The code raised an exception it did not catch, and its database work was rolled back. Lines printed before it are in the message.",
            ),
            Self::NotThisRun => Report::new("run_replaced").with_hint(
                "Another `fractal run` or table write by this user replaced the executor between the write and the run. Run it again.",
            ),
        }
    }

    fn message(&self) -> String {
        match self {
            Self::Raised {
                exception,
                text,
                output,
            } if !output.is_empty() => {
                format!(
                    "{exception}: {text}\nprinted before it:\n{}",
                    output.join("\n")
                )
            }
            other => other.to_string(),
        }
    }
}

/// Statements that end the database transaction, which a rollback cannot follow.
const COMMITS: [&str; 4] = [
    "COMMIT WORK",
    "COMMIT ENTITIES",
    "BAPI_TRANSACTION_COMMIT",
    "DB_COMMIT",
];

/// Refuses code that commits on its own, for a run meant to roll back.
///
/// # Errors
///
/// Returns [`RunError::CommitsInRollback`] naming the first such line.
pub fn refuse_commits(code: &str) -> Result<(), RunError> {
    for (index, line) in code.lines().enumerate() {
        if line.starts_with('*') {
            continue;
        }
        let words = line.split_whitespace().collect::<Vec<_>>().join(" ");
        let upper = words.to_ascii_uppercase();
        if COMMITS.iter().any(|commit| upper.contains(commit)) {
            return Err(RunError::CommitsInRollback {
                line: index + 1,
                statement: line.trim().to_owned(),
            });
        }
    }
    Ok(())
}

/// The executor class with `code` as the body of a method of its own.
///
/// A method of its own so that a `RETURN` in the code still reaches the
/// commit or rollback after it. An exception the code does not catch is
/// caught here, rolled back, and reported, rather than left to dump.
#[must_use]
pub fn wrap(class: &str, run_id: &str, code: &str, mode: RunMode) -> String {
    let class = class.to_ascii_lowercase();
    let settle = match mode {
        RunMode::Commit => "COMMIT WORK.",
        RunMode::Rollback => "ROLLBACK WORK.",
    };
    let body = code
        .lines()
        .map(|line| {
            if line.is_empty() {
                String::new()
            } else {
                format!("    {line}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "{}{body}
  ENDMETHOD.
ENDCLASS.
",
        header(&class, run_id, settle)
    )
}

fn header(class: &str, run_id: &str, settle: &str) -> String {
    format!(
        "CLASS {class} DEFINITION PUBLIC FINAL CREATE PUBLIC.
  PUBLIC SECTION.
    INTERFACES if_oo_adt_classrun.
  PRIVATE SECTION.
    METHODS run
      IMPORTING out TYPE REF TO if_oo_adt_classrun_out
      RAISING   cx_static_check cx_dynamic_check.
ENDCLASS.

CLASS {class} IMPLEMENTATION.
  METHOD if_oo_adt_classrun~main.
    out->write( |{START}{run_id}| ).
    TRY.
        run( out ).
        {settle}
      CATCH cx_root INTO DATA(lx_raised).
        ROLLBACK WORK.
        out->write( |{RAISED}{run_id} {{ cl_abap_classdescr=>get_class_name( lx_raised ) }}: {{ lx_raised->get_text( ) }}| ).
    ENDTRY.
  ENDMETHOD.

  METHOD run.
"
    )
}

const START: &str = "fractal-run ";
const RAISED: &str = "fractal-run-raised ";

/// Lines of the generated class above the caller's first line.
fn code_offset() -> usize {
    header("x", "x", "x").lines().count()
}

/// What one run printed: the caller's lines, or what it raised.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Printed {
    /// The output holds no start line for this run.
    NotThisRun,
    Finished(Vec<String>),
    Raised {
        exception: String,
        text: String,
        output: Vec<String>,
    },
}

fn parse_output(output: &str, run_id: &str) -> Printed {
    let start = format!("{START}{run_id}");
    let raised = format!("{RAISED}{run_id} ");
    let mut lines = output.lines();
    if !lines.by_ref().any(|line| line.trim_end() == start) {
        return Printed::NotThisRun;
    }
    let mut printed = Vec::new();
    for line in lines {
        if let Some(rest) = line.strip_prefix(&raised) {
            let (exception, text) = rest.split_once(": ").unwrap_or((rest, ""));
            let exception = exception.rsplit('=').next().unwrap_or(exception);
            return Printed::Raised {
                exception: exception.to_owned(),
                text: text.to_owned(),
                output: printed,
            };
        }
        printed.push(line.to_owned());
    }
    while printed.last().is_some_and(|line| line.trim().is_empty()) {
        printed.pop();
    }
    Printed::Finished(printed)
}

/// Runs `code` in this user's executor class, and commits or rolls back.
///
/// A committed run is recorded in the journal before it runs, and completed
/// with its output after. One whose outcome is unknown — a dump, a lost answer
/// — stays pending, since some of its work may have committed.
///
/// # Errors
///
/// Returns [`RunError`] when the code is empty, does not compile, raises, or
/// the executor cannot be written, locked or run.
pub async fn run_abap(
    sap: &mut SapClient,
    username: &str,
    code: &str,
    mode: RunMode,
    journal: Option<&Journal>,
) -> Result<RunOutcome, RunError> {
    if code.trim().is_empty() {
        return Err(RunError::Empty);
    }
    if mode == RunMode::Rollback {
        refuse_commits(code)?;
    }
    let class = executor_class_name(username);
    let run_id = new_run_id();
    let source = wrap(&class, &run_id, code, mode);

    let executor = lock_executor(sap.base_url(), username).await?;
    let entry = match (journal, mode) {
        (Some(journal), RunMode::Commit) => Some(journal.begin_run(
            ObjectRef {
                name: class.clone(),
                uri: EditableAdtObjectType::Class.object_uri(&class),
            },
            code,
        )?),
        _ => None,
    };

    let output = match run_generated_source(sap, username, source).await {
        Ok(output) => output,
        Err(error @ ExecClassError::Activate(_)) => {
            if let (Some(journal), Some(entry)) = (journal, entry) {
                journal.failed(entry)?;
            }
            return Err(RunError::DoesNotCompile {
                offset: code_offset(),
                source: Box::new(error),
            });
        }
        Err(error) => return Err(error.into()),
    };
    // A 200 without this run's start line is an executor SAP has not yet
    // registered as runnable; table writes see the same, and a new session
    // runs it. Only the run is repeated.
    let printed = match parse_output(&output, &run_id) {
        Printed::NotThisRun => parse_output(&rerun_executor(sap, username).await?, &run_id),
        printed => printed,
    };
    drop(executor);

    match printed {
        Printed::NotThisRun => Err(RunError::NotThisRun),
        Printed::Raised {
            exception,
            text,
            output,
        } => {
            if let (Some(journal), Some(entry)) = (journal, entry) {
                journal.failed(entry)?;
            }
            Err(RunError::Raised {
                exception,
                text,
                output,
            })
        }
        Printed::Finished(output) => {
            let journal_entry = match (journal, entry) {
                (Some(journal), Some(entry)) => {
                    Some(journal.run_succeeded(entry, &output.join("\n"))?.id)
                }
                _ => None,
            };
            Ok(RunOutcome {
                output,
                journal_entry,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_code_is_a_method_of_its_own_so_return_still_settles() {
        let source = wrap(
            "ZCL_FRACTAL_EXEC_DEV",
            "abc",
            "DATA(n) = 1.\n\nRETURN.",
            RunMode::Rollback,
        );
        assert!(source.contains("        run( out ).\n        ROLLBACK WORK."));
        assert!(source.contains("  METHOD run.\n    DATA(n) = 1.\n\n    RETURN.\n  ENDMETHOD."));
        assert!(!source.contains("COMMIT WORK"));
        let first = source
            .lines()
            .position(|line| line == "    DATA(n) = 1.")
            .unwrap();
        assert_eq!(
            first,
            code_offset(),
            "the offset names the line before the code"
        );
    }

    #[test]
    fn a_commit_anywhere_but_a_comment_refuses_a_rollback() {
        assert!(refuse_commits("* COMMIT WORK.\nDATA(x) = 1.").is_ok());
        let error = refuse_commits("DATA(x) = 1.\n  commit   work AND WAIT.").unwrap_err();
        assert!(
            matches!(error, RunError::CommitsInRollback { line: 2, .. }),
            "{error}"
        );
        assert!(refuse_commits("CALL FUNCTION 'BAPI_TRANSACTION_COMMIT'.").is_err());
        assert!(refuse_commits("COMMIT ENTITIES.").is_err());
    }

    #[test]
    fn output_is_what_follows_this_runs_start_line() {
        assert_eq!(
            parse_output("fractal-run abc\none\ntwo\n\n", "abc"),
            Printed::Finished(vec!["one".to_owned(), "two".to_owned()])
        );
        assert_eq!(
            parse_output("fractal-run other\none\n", "abc"),
            Printed::NotThisRun
        );
        assert_eq!(
            parse_output(
                "Error: Class does not implement if_oo_adt_classrun~main method!",
                "abc"
            ),
            Printed::NotThisRun
        );
    }

    #[test]
    fn a_raised_exception_keeps_what_was_printed_before_it() {
        assert_eq!(
            parse_output(
                "fractal-run abc\nbefore\nfractal-run-raised abc \\CLASS=CX_SY_ZERODIVIDE: Division by zero\n",
                "abc"
            ),
            Printed::Raised {
                exception: "CX_SY_ZERODIVIDE".to_owned(),
                text: "Division by zero".to_owned(),
                output: vec!["before".to_owned()],
            }
        );
    }
}
