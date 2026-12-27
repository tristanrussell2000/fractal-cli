use std::{
    future::Future,
    io::{ErrorKind, Write as _},
    sync::atomic::{AtomicBool, Ordering},
};

use clap::ValueEnum;
use serde::Serialize;

use crate::reported::Reported;
use fractal::selected_system::SelectedSystem;

/// Set once stdout can no longer be written, so the rest of the output is
/// dropped rather than failing again.
static STDOUT_CLOSED: AtomicBool = AtomicBool::new(false);

/// Writes to stdout. A reader that has gone, such as `head`, ends the output
/// quietly: `print!` would panic, and the panic would skip the SAP logoff at
/// the end of `main`. Any other write failure is said once on stderr.
pub fn write_stdout(text: std::fmt::Arguments<'_>) {
    if STDOUT_CLOSED.load(Ordering::Relaxed) {
        return;
    }
    if let Err(error) = std::io::stdout().lock().write_fmt(text) {
        STDOUT_CLOSED.store(true, Ordering::Relaxed);
        if error.kind() != ErrorKind::BrokenPipe {
            eprintln!("could not write the output: {error}");
        }
    }
}

/// `print!` through [`write_stdout`].
macro_rules! out {
    ($($arg:tt)*) => {
        $crate::output::write_stdout(format_args!($($arg)*))
    };
}

/// `println!` through [`write_stdout`].
macro_rules! outln {
    () => {
        $crate::output::write_stdout(format_args!("\n"))
    };
    ($($arg:tt)*) => {
        $crate::output::write_stdout(format_args!("{}\n", format_args!($($arg)*)))
    };
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum OutputFormat {
    Json,
    Readable,
    /// Only the source, document or rows on stdout: what `--raw` selects.
    #[value(skip)]
    Raw,
}

impl OutputFormat {
    pub const fn or_raw(self, raw: bool) -> Self {
        if raw { Self::Raw } else { self }
    }
}

pub fn default_output_format() -> OutputFormat {
    if std::io::IsTerminal::is_terminal(&std::io::stdout()) {
        OutputFormat::Readable
    } else {
        OutputFormat::Json
    }
}

pub fn run_and_print_with<T, F, P>(operation: F, print: P, output: OutputFormat) -> i32
where
    T: Serialize,
    F: FnOnce() -> Result<T, Reported>,
    P: FnOnce(&T, OutputFormat),
{
    match operation() {
        Ok(result) => {
            print(&result, output);
            0
        }
        Err(error) => {
            print_error(&error, output);
            2
        }
    }
}

pub async fn run_and_print_with_async<T, F, Fut, P>(
    operation: F,
    print: P,
    output: OutputFormat,
) -> i32
where
    T: Serialize,
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<T, Reported>>,
    P: FnOnce(&T, OutputFormat),
{
    // Boxed so `main`'s dispatch holds a pointer, not every command's future.
    match Box::pin(operation()).await {
        Ok(result) => {
            print(&result, output);
            0
        }
        Err(error) => {
            print_error(&error, output);
            2
        }
    }
}

/// [`run_and_print_with_async`] for a command whose successful result still
/// decides the exit code, such as a test run that ran and was not green.
pub async fn run_and_print_with_exit_async<T, F, Fut, P, E>(
    operation: F,
    print: P,
    exit_code: E,
    output: OutputFormat,
) -> i32
where
    T: Serialize,
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<T, Reported>>,
    P: FnOnce(&T, OutputFormat),
    E: FnOnce(&T) -> i32,
{
    // Boxed so `main`'s dispatch holds a pointer, not every command's future.
    match Box::pin(operation()).await {
        Ok(result) => {
            print(&result, output);
            exit_code(&result)
        }
        Err(error) => {
            print_error(&error, output);
            2
        }
    }
}

pub fn print_json<T: Serialize>(result: &T) {
    outln!(
        "{}",
        serde_json::to_string_pretty(result).expect("result serializes")
    );
}

/// Prints `text` exactly, and what a reader should know about it on stderr.
pub fn print_raw(text: &str, note: Option<&str>) {
    out!("{text}");
    if let Some(note) = note {
        eprintln!("note: {note}");
    }
}

fn print_error(error: &Reported, output: OutputFormat) {
    let result = ErrorResult {
        ok: false,
        code: error.code(),
        status: error.status(),
        system: SelectedSystem::current(),
        message: error.message(),
        hint: error.hint(),
        suggested_command: error.suggested_command(),
    };
    match output {
        OutputFormat::Json => print_json(&result),
        OutputFormat::Readable | OutputFormat::Raw => {
            // The error goes last, where `tail -1` keeps it.
            if let Some(command) = &result.suggested_command {
                eprintln!("try: {command}");
            }
            if let Some(hint) = &result.hint {
                eprintln!("hint: {hint}");
            }
            eprintln!("{}", result.headline());
        }
    }
}

#[derive(Debug, Serialize)]
struct ErrorResult<'a> {
    ok: bool,
    code: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<u16>,
    /// Absent when the command failed before it had a profile.
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    system: Option<&'a SelectedSystem>,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    hint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    suggested_command: Option<String>,
}

impl ErrorResult<'_> {
    fn headline(&self) -> String {
        self.system.map_or_else(
            || format!("error [{}]: {}", self.code, self.message),
            |system| format!("error [{}] on {system}: {}", self.code, self.message),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{ErrorResult, SelectedSystem};

    #[test]
    fn an_error_names_the_profile_and_system_it_ran_against() {
        let system = SelectedSystem {
            profile: "DEV".to_owned(),
            is_default_profile: true,
            base_url: "https://sap.example:8001/".to_owned(),
            client: "100".to_owned(),
        };
        let named = SelectedSystem {
            is_default_profile: false,
            ..system.clone()
        };
        let error = |system| ErrorResult {
            ok: false,
            code: "not_found",
            status: Some(404),
            system,
            message: "no such object".to_owned(),
            hint: None,
            suggested_command: None,
        };

        assert_eq!(
            error(Some(&system)).headline(),
            "error [not_found] on DEV (default profile; sap.example:8001, client 100): no such object"
        );
        assert_eq!(
            error(Some(&named)).headline(),
            "error [not_found] on DEV (sap.example:8001, client 100): no such object"
        );
        assert_eq!(error(None).headline(), "error [not_found]: no such object");

        let json = serde_json::to_value(error(Some(&system))).unwrap();
        assert_eq!(json["profile"], "DEV");
        assert_eq!(json["is_default_profile"], true);
        assert_eq!(json["base_url"], "https://sap.example:8001/");
        assert_eq!(json["client"], "100");
        assert!(
            serde_json::to_value(error(None))
                .unwrap()
                .get("profile")
                .is_none()
        );
    }

    #[test]
    fn omits_the_suggested_command_when_no_remedy_is_derivable() {
        // The field is additive: an existing consumer must not start seeing a
        // new key on error paths that have no runnable remedy.
        let json = serde_json::to_value(ErrorResult {
            ok: false,
            code: "patch_no_change",
            status: None,
            system: None,
            message: "the patch would not change the source".to_owned(),
            hint: Some("Use replacement text that differs from the anchor.".to_owned()),
            suggested_command: None,
        })
        .unwrap();

        assert_eq!(json["code"], "patch_no_change");
        assert!(json.get("suggested_command").is_none());
        assert!(json.get("status").is_none());
    }

    #[test]
    fn serializes_a_derivable_remedy_alongside_the_prose_hint() {
        let json = serde_json::to_value(ErrorResult {
            ok: false,
            code: "patch_anchor_not_found",
            status: None,
            system: None,
            message: "patch find text was not found in the source".to_owned(),
            hint: Some("Copy the exact anchor.".to_owned()),
            suggested_command: Some(
                "fractal edit read --type CLAS --name ZCL_SAMPLE --version inactive".to_owned(),
            ),
        })
        .unwrap();

        assert_eq!(
            json["suggested_command"],
            "fractal edit read --type CLAS --name ZCL_SAMPLE --version inactive"
        );
        assert_eq!(json["hint"], "Copy the exact anchor.");
    }
}
