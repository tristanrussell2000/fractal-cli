//! The reporting contract every Fractal error implements.
//!
//! This is the whole of what the CLI boundary consumes: a stable machine code,
//! a message, an optional HTTP status, optional advice, and an optional
//! runnable command. Errors are otherwise inspected in two places only: one
//! site matches a concrete type to change behaviour, and the boundary walks the
//! source chain for a lost SAP session, which outranks whatever step it broke.
//! So a trait is a truer description of the boundary than an enum that has to
//! name every error family.
//!
//! It lives in the library because the library legitimately authors remedial
//! advice: the code that knows which operation failed at which stage is the
//! only code that knows the remedy.

use crate::sap::client::SapClientError;

/// An error that can render itself as Fractal's structured error output.
///
/// `Display` is the message, and `Error` gives the boundary the source chain.
pub trait ReportableError: std::error::Error {
    /// The stable machine-readable code. This is an agent-facing contract:
    /// changing one is a breaking change.
    fn code(&self) -> &'static str;

    /// The human-readable explanation. `Display` is the message.
    fn message(&self) -> String {
        self.to_string()
    }

    /// The HTTP status, when this failure came from a SAP response.
    fn status(&self) -> Option<u16> {
        None
    }

    /// Actionable recovery advice.
    fn hint(&self) -> Option<String> {
        None
    }

    /// A command that diagnoses this failure, if one can be derived.
    ///
    /// **Read-only by construction.** A caller may execute this value
    /// directly, so it must never contain a mutation: a write appearing here
    /// would defeat the save-only, activate-explicitly discipline the edit
    /// design rests on. Retry-the-write advice stays in `hint`.
    fn suggested_command(&self) -> Option<String> {
        None
    }

    /// All of it at once, to report a failure as its cause does.
    fn report(&self) -> Report {
        Report {
            code: self.code(),
            status: self.status(),
            hint: self.hint(),
            suggested_command: self.suggested_command(),
        }
    }
}

/// What the boundary prints about an error besides its message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub code: &'static str,
    pub status: Option<u16>,
    pub hint: Option<String>,
    pub suggested_command: Option<String>,
}

impl Report {
    #[must_use]
    pub const fn new(code: &'static str) -> Self {
        Self {
            code,
            status: None,
            hint: None,
            suggested_command: None,
        }
    }

    #[must_use]
    pub const fn with_code(mut self, code: &'static str) -> Self {
        self.code = code;
        self
    }

    #[must_use]
    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    /// Puts what this step knows ahead of the cause's own advice.
    #[must_use]
    pub fn led_by(self, lead: &str) -> Self {
        let hint = self
            .hint
            .as_ref()
            .map_or_else(|| lead.to_owned(), |hint| format!("{lead} {hint}"));
        self.with_hint(hint)
    }

    #[must_use]
    pub fn with_command(mut self, command: String) -> Self {
        self.suggested_command = Some(command);
        self
    }

    /// For a cause whose command would mislead here: it names something the
    /// caller never asked about, or contradicts this step's hint.
    #[must_use]
    pub fn without_command(mut self) -> Self {
        self.suggested_command = None;
        self
    }
}

/// An error that answers its whole report in one place, one arm per variant.
///
/// A cause's suggested command comes along with its report. Keep it only where
/// it diagnoses this failure too.
pub trait Reports: std::error::Error {
    fn to_report(&self) -> Report;
}

impl<T: Reports> ReportableError for T {
    fn code(&self) -> &'static str {
        self.to_report().code
    }

    fn status(&self) -> Option<u16> {
        self.to_report().status
    }

    fn hint(&self) -> Option<String> {
        self.to_report().hint
    }

    fn suggested_command(&self) -> Option<String> {
        self.to_report().suggested_command
    }

    fn report(&self) -> Report {
        self.to_report()
    }
}

/// Extracts the HTTP status from an optional underlying transport failure.
///
/// Keeps the `status()` implementation of every SAP-backed error to one line
/// without putting a `sap_error()` accessor into the public contract.
#[must_use]
pub const fn sap_http_status(error: Option<&SapClientError>) -> Option<u16> {
    match error {
        Some(SapClientError::Http { status, .. }) => Some(status.as_u16()),
        _ => None,
    }
}
