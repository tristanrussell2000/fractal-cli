use fractal::reportable_error::ReportableError;
use fractal::sap::client::{
    ANSWER_LOST_HINT, ANSWER_LOST_MESSAGE, SESSION_LOST_HINT, SESSION_LOST_MESSAGE, SapClientError,
    SapHttpErrorKind,
};

/// One failure on its way to the CLI's structured error output.
///
/// This is an envelope, not a taxonomy. The boundary consumes exactly five
/// things — code, status, message, hint, and suggested command — so it holds
/// any error that can report them, plus the one piece of context an operation
/// cannot know: the command the caller actually typed.
///
/// Two client failures anywhere in the cause chain change what the caller has
/// to do, whichever step they broke. A lost SAP session takes over the code and
/// leads the hint. A lost answer leads the hint only: the step's code still
/// says which request it was.
#[derive(Debug)]
pub struct Reported {
    error: Box<dyn ReportableError>,
    session_lost: bool,
    answer_lost: bool,
}

impl<E: ReportableError + 'static> From<E> for Reported {
    fn from(error: E) -> Self {
        let session_lost = in_chain(&error, SESSION_LOST_MESSAGE, |error| {
            matches!(
                error,
                SapClientError::Http {
                    kind: SapHttpErrorKind::SessionLost,
                    ..
                }
            )
        });
        let answer_lost = in_chain(&error, ANSWER_LOST_MESSAGE, SapClientError::is_answer_lost);
        Self {
            error: Box::new(error),
            session_lost,
            answer_lost,
        }
    }
}

fn in_chain(
    error: &(dyn std::error::Error + 'static),
    message: &str,
    is: impl Fn(&SapClientError) -> bool,
) -> bool {
    let mut next = Some(error);
    while let Some(error) = next {
        let found = error.downcast_ref::<SapClientError>().map_or_else(
            // A transparent wrapper hides the client error from the chain but
            // keeps its text.
            || error.to_string().contains(message),
            &is,
        );
        if found {
            return true;
        }
        next = error.source();
    }
    false
}

impl Reported {
    pub(crate) fn code(&self) -> &'static str {
        if self.session_lost {
            return SapHttpErrorKind::SessionLost.code();
        }
        self.error.code()
    }

    pub(crate) fn status(&self) -> Option<u16> {
        self.error.status()
    }

    pub(crate) fn message(&self) -> String {
        self.error.message()
    }

    pub(crate) fn hint(&self) -> Option<String> {
        let mut hint = self.error.hint();
        for (applies, lead) in [
            (self.answer_lost, ANSWER_LOST_HINT),
            (self.session_lost, SESSION_LOST_HINT),
        ] {
            if applies {
                hint = Some(match hint {
                    Some(hint) if !hint.starts_with(lead) => format!("{lead} {hint}"),
                    Some(hint) => hint,
                    None => lead.to_owned(),
                });
            }
        }
        hint
    }

    pub(crate) fn suggested_command(&self) -> Option<String> {
        self.error.suggested_command()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fractal::sap::edit_session::AdtEditSessionError;

    #[test]
    fn reports_the_inner_errors_fields() {
        let reported = Reported::from(SapClientError::Http {
            kind: SapHttpErrorKind::AuthenticationFailed,
            status: reqwest::StatusCode::UNAUTHORIZED,
            url: "https://sap.example/sap/bc/adt/core/discovery".to_owned(),
            message: "Invalid credentials".to_owned(),
        });

        assert_eq!(reported.code(), "authentication_failed");
        assert_eq!(reported.status(), Some(401));
        assert!(reported.message().contains("Invalid credentials"));
        assert_eq!(
            reported.suggested_command().as_deref(),
            Some("fractal system test")
        );
    }

    #[test]
    fn a_lost_session_under_another_error_takes_over_its_code_and_leads_its_hint() {
        let reported = Reported::from(AdtEditSessionError::UnlockFailed(SapClientError::Http {
            kind: SapHttpErrorKind::SessionLost,
            status: reqwest::StatusCode::BAD_REQUEST,
            url: "https://sap.example/sap/bc/adt/programs/programs/zsample".to_owned(),
            message: SESSION_LOST_MESSAGE.to_owned(),
        }));

        assert_eq!(reported.code(), "sap_session_lost");
        assert_eq!(reported.status(), Some(400));
        assert!(reported.hint().unwrap().starts_with(SESSION_LOST_HINT));
        // The step that broke stays the message.
        assert!(reported.message().contains("could not be released"));
    }

    #[test]
    fn a_lost_answer_under_another_error_leads_its_hint_and_keeps_its_code() {
        let reported = Reported::from(AdtEditSessionError::SourceWriteFailed {
            transport: None,
            refusal: None,
            source: SapClientError::AnswerLost {
                url: "https://sap.example/sap/bc/adt/programs/programs/zsample".to_owned(),
                message: "request timed out".to_owned(),
            },
        });

        assert_eq!(reported.code(), "edit_source_write_failed");
        let hint = reported.hint().unwrap();
        assert!(hint.starts_with(ANSWER_LOST_HINT), "{hint}");
        assert!(!hint.contains("not written"), "{hint}");
    }

    #[test]
    fn any_error_that_can_report_itself_crosses_the_boundary() {
        // `?` converts through the blanket impl with no `map_err`, which is
        // what keeps handlers free of error plumbing.
        fn handler() -> Result<(), Reported> {
            Err(SapClientError::Network {
                url: "https://sap.example".to_owned(),
                message: "connection refused".to_owned(),
            })?
        }

        let reported = handler().unwrap_err();
        assert_eq!(reported.code(), "network_error");
        assert!(reported.hint().unwrap().contains("VPN"));
    }
}
