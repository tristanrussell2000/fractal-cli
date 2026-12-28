use std::{
    fmt::Write as _,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use reqwest::{
    Client, Method, RequestBuilder, Response, StatusCode, Url,
    cookie::Jar,
    header::{HeaderMap, HeaderValue},
};
use serde::Serialize;
use thiserror::Error;

use crate::credentials::PasswordSource;
use crate::reportable_error::{Report, ReportableError};
use crate::{config::Profile, suggested_command};

const DISCOVERY_PATH: &str = "/sap/bc/adt/core/discovery";
const LOGOFF_PATH: &str = "/sap/public/bc/icf/logoff";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const LOGOFF_TIMEOUT: Duration = Duration::from_secs(5);
const STATEFUL_HEADER: &str = "X-sap-adt-sessiontype";
const SESSION_LOST_MARKER: &str = "Session not found";
/// Part of every lost answer's message, so a wrapper that hides the error
/// from the cause chain still shows it.
pub const ANSWER_LOST_MESSAGE: &str = "SAP's answer was lost";

/// Advice for a change whose answer was lost, wherever it surfaces.
pub const ANSWER_LOST_HINT: &str =
    "The change may have been made. Check what SAP holds before retrying.";

/// The message of every [`SapHttpErrorKind::SessionLost`], and how a wrapper
/// that only kept the text is still recognised.
pub const SESSION_LOST_MESSAGE: &str =
    "SAP no longer has the stateful session this command was using (Session not found)";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum SapHttpErrorKind {
    AuthenticationFailed,
    Forbidden,
    NotFound,
    ServerError,
    /// SAP answered 400 "Session not found": the stateful session, and any lock
    /// taken in it, is out of this client's reach.
    SessionLost,
    Other,
}

/// Advice for a lost stateful session, wherever it surfaces.
pub const SESSION_LOST_HINT: &str = "SAP dropped this command's stateful session part-way, so the step named failed and later steps did not run. A lock the session held stays until SAP times the session out (30 minutes by default); until then a retry is refused as \"currently editing\". Re-read the object before retrying.";

impl SapHttpErrorKind {
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::AuthenticationFailed => "authentication_failed",
            Self::Forbidden => "forbidden",
            Self::NotFound => "not_found",
            Self::ServerError => "server_error",
            Self::SessionLost => "sap_session_lost",
            Self::Other => "http_error",
        }
    }

    #[must_use]
    pub const fn hint(self) -> &'static str {
        match self {
            Self::AuthenticationFailed => {
                "Check the selected profile, SAP username, password, and client. A password in an environment variable or from a password command takes precedence over the one `fractal auth password` stores; the message names which was used."
            }
            Self::Forbidden => {
                "The credentials were understood but access was refused; check SAP permissions or CSRF/session state."
            }
            Self::NotFound => {
                "Check the SAP endpoint or ADT object path and the selected environment."
            }
            Self::ServerError => {
                "SAP reported a server-side failure; inspect the SAP message and retry if appropriate."
            }
            Self::SessionLost => SESSION_LOST_HINT,
            Self::Other => "Inspect the SAP message and HTTP status for the cause.",
        }
    }
}

#[derive(Debug, Error)]
pub enum SapClientError {
    #[error("could not build SAP HTTP client: {0}")]
    Build(#[source] reqwest::Error),
    #[error("invalid SAP base URL '{url}': {source}")]
    InvalidUrl {
        url: String,
        source: url::ParseError,
    },
    #[error("could not reach SAP at {url}: {message}")]
    Network { url: String, message: String },
    /// A change was sent, and the connection failed before its answer arrived.
    #[error("the request was sent to {url}, but {ANSWER_LOST_MESSAGE}: {message}")]
    AnswerLost { url: String, message: String },
    #[error("SAP returned HTTP {status} from {url}: {message}")]
    Http {
        kind: SapHttpErrorKind,
        status: StatusCode,
        url: String,
        message: String,
    },
}

impl SapClientError {
    /// Whether a change was sent and its answer never came, so it may have
    /// been made.
    #[must_use]
    pub const fn is_answer_lost(&self) -> bool {
        matches!(self, Self::AnswerLost { .. })
    }

    /// `report` led by what this failed request left as it was, unless its
    /// answer was lost and nobody knows.
    #[must_use]
    pub fn unless_answer_lost(&self, report: Report, lead: &str) -> Report {
        if self.is_answer_lost() {
            report
        } else {
            report.led_by(lead)
        }
    }

    /// Whether SAP answered 404, meaning the requested object or endpoint does
    /// not exist rather than that the request itself was refused.
    #[must_use]
    pub const fn is_not_found(&self) -> bool {
        matches!(
            self,
            Self::Http {
                kind: SapHttpErrorKind::NotFound,
                ..
            }
        )
    }

    #[must_use]
    pub fn is_csrf_failure(&self) -> bool {
        match self {
            Self::Http {
                status: StatusCode::FORBIDDEN,
                message,
                ..
            } => {
                let message = message.to_ascii_lowercase();
                message.contains("csrf")
                    || message.contains("cross-site request forgery")
                    || message.contains("token validation")
            }
            _ => false,
        }
    }
}

impl ReportableError for SapClientError {
    fn report(&self) -> Report {
        let (report, advice) = match self {
            Self::Build(_) => (
                Report::new("client_error"),
                "The local HTTP client could not be initialized.",
            ),
            Self::InvalidUrl { .. } => (
                Report::new("invalid_url"),
                "Use a complete SAP URL including http:// or https://.",
            ),
            Self::Network { .. } | Self::AnswerLost { .. } => (
                Report::new("network_error"),
                "Check the VPN, hostname, port, and whether the SAP service is reachable.",
            ),
            Self::Http { kind, status, .. } => (
                Report {
                    status: Some(status.as_u16()),
                    ..Report::new(kind.code())
                },
                kind.hint(),
            ),
        };
        // Only connectivity and authentication failures have a general remedy.
        // A 404 or 403 depends on what the caller was doing, so the operation
        // that wrapped this error supplies the command instead.
        match self {
            Self::Network { .. }
            | Self::AnswerLost { .. }
            | Self::Http {
                kind: SapHttpErrorKind::AuthenticationFailed,
                ..
            } => {
                let command = suggested_command::system_test();
                report
                    .with_hint(format!(
                        "{advice} Run `{command}` to verify the connection."
                    ))
                    .with_command(command)
            }
            _ => report.with_hint(advice),
        }
    }
}

#[derive(Debug)]
pub struct DiscoveryResult {
    pub url: Url,
    pub status: StatusCode,
    pub csrf_token_received: bool,
}

/// A successful response, with what a caller passing it on needs to report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextResponse {
    pub status: u16,
    pub content_type: Option<String>,
    pub body: String,
}

/// A service's answer to a request sent through [`SapClient::send_to_service`],
/// with the headers an OData caller acts on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceResponse {
    pub status: u16,
    pub content_type: Option<String>,
    pub etag: Option<String>,
    pub location: Option<String>,
    /// The `sap-messages` header: messages a write succeeded with.
    pub sap_messages: Option<String>,
    pub body: String,
}

pub struct SapClient {
    session: Arc<Session>,
    base_url: Url,
    client_id: String,
    username: String,
    password: String,
    password_source: Option<PasswordSource>,
    csrf_token: Option<String>,
    insecure_tls: bool,
}

/// One cookie jar, and so one SAP session.
///
/// SAP keeps a session only once a request asks for it to be stateful, and then
/// keeps it, with every lock taken in it, until it is logged off or times out.
struct Session {
    http: Client,
    logoff_url: Url,
    username: String,
    password: String,
    stateful: AtomicBool,
}

/// Every session this process opened, so each stateful one can be logged off
/// before the process ends, however it ends.
static SESSIONS: Mutex<Vec<Arc<Session>>> = Mutex::new(Vec::new());

impl Session {
    fn open(
        insecure_tls: bool,
        logoff_url: Url,
        username: &str,
        password: &str,
    ) -> Result<Arc<Self>, SapClientError> {
        let http = Client::builder()
            .cookie_provider(Arc::new(Jar::default()))
            .danger_accept_invalid_certs(insecure_tls)
            .timeout(REQUEST_TIMEOUT)
            .build()
            .map_err(SapClientError::Build)?;
        let session = Arc::new(Self {
            http,
            logoff_url,
            username: username.to_owned(),
            password: password.to_owned(),
            stateful: AtomicBool::new(false),
        });
        SESSIONS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(Arc::clone(&session));
        Ok(session)
    }

    fn note(&self, headers: HeaderMap) -> HeaderMap {
        if headers
            .get(STATEFUL_HEADER)
            .is_some_and(|value| value.as_bytes().eq_ignore_ascii_case(b"stateful"))
        {
            self.stateful.store(true, Ordering::Relaxed);
        }
        headers
    }

    /// Logs the session off when it was made stateful, which also releases
    /// every lock held in it. True when there was nothing to end or SAP
    /// confirmed the logoff.
    ///
    /// A session whose logoff failed stays marked stateful, so
    /// [`end_open_sessions`] tries it again at exit: it is the one most likely
    /// to still hold a lock.
    async fn log_off(&self) -> bool {
        if !self.stateful.swap(false, Ordering::Relaxed) {
            return true;
        }
        let ended = self
            .http
            .get(self.logoff_url.clone())
            .basic_auth(&self.username, Some(&self.password))
            .timeout(LOGOFF_TIMEOUT)
            .send()
            .await
            .is_ok_and(|response| response.status().is_success());
        if !ended {
            self.stateful.store(true, Ordering::Relaxed);
        }
        ended
    }
}

/// Logs off every stateful session this process still has open.
///
/// For the end of a command, normal or interrupted: a session left open keeps
/// its locks until SAP times it out.
pub async fn end_open_sessions() {
    let sessions = std::mem::take(
        &mut *SESSIONS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    );
    futures::future::join_all(sessions.iter().map(|session| session.log_off())).await;
}

impl SapClient {
    /// Creates an authenticated SAP HTTP client for a saved profile.
    ///
    /// # Errors
    ///
    /// Returns an error when the profile URL is invalid or the HTTP client
    /// cannot be initialized.
    pub fn new(profile: &Profile, password: String) -> Result<Self, SapClientError> {
        let base_url = Url::parse(profile.base_url.trim_end_matches('/')).map_err(|source| {
            SapClientError::InvalidUrl {
                url: profile.base_url.clone(),
                source,
            }
        })?;
        let mut logoff_url =
            base_url
                .join(LOGOFF_PATH)
                .map_err(|source| SapClientError::InvalidUrl {
                    url: profile.base_url.clone(),
                    source,
                })?;
        logoff_url
            .query_pairs_mut()
            .append_pair("sap-client", &profile.client);
        Ok(Self {
            session: Session::open(
                profile.insecure_tls,
                logoff_url,
                &profile.username,
                &password,
            )?,
            base_url,
            client_id: profile.client.clone(),
            username: profile.username.clone(),
            password,
            password_source: None,
            csrf_token: None,
            insecure_tls: profile.insecure_tls,
        })
    }

    /// The SAP user this client logs on as.
    #[must_use]
    pub fn username(&self) -> &str {
        &self.username
    }

    #[must_use]
    pub fn base_url(&self) -> &str {
        self.base_url.as_str()
    }

    /// Records where the password came from, so a 401 can name it: a stale
    /// environment variable outranks the keychain without saying so.
    #[must_use]
    pub fn with_password_source(mut self, source: PasswordSource) -> Self {
        self.password_source = Some(source);
        self
    }

    async fn http_error(&self, url: Url, response: Response) -> SapClientError {
        let mut error = http_error(url, response).await;
        if let (
            SapClientError::Http {
                kind: SapHttpErrorKind::AuthenticationFailed,
                message,
                ..
            },
            Some(source),
        ) = (&mut error, &self.password_source)
        {
            name_password_source(message, source);
        }
        error
    }

    /// Logs the SAP session off and opens a new one. True when SAP confirmed
    /// the logoff, or the session was never made stateful.
    ///
    /// Stronger than [`Self::refresh_csrf`], which keeps the session cookie and
    /// so stays in the same SAP session. Logging off releases every lock the
    /// session held. Some ADT state is per-session and cannot be cleared any
    /// other way: a class created in one session is not runnable through the
    /// console endpoint in that same session, while a new one runs it
    /// immediately.
    ///
    /// # Errors
    ///
    /// Returns [`SapClientError`] when the client cannot be rebuilt or the new
    /// session's handshake fails.
    pub async fn restart_session(&mut self) -> Result<bool, SapClientError> {
        let logged_off = self.session.log_off().await;
        self.session = Session::open(
            self.insecure_tls,
            self.session.logoff_url.clone(),
            &self.username,
            &self.password,
        )?;
        self.csrf_token = None;
        self.ensure_csrf().await?;
        Ok(logged_off)
    }

    /// Fetches a text response from a SAP path.
    ///
    /// # Errors
    ///
    /// Returns [`SapClientError`] for URL, network, HTTP, or response-body failures.
    pub async fn get_text(&self, path: &str) -> Result<String, SapClientError> {
        self.get_text_with_query(path, &[]).await
    }

    /// Fetches a text response with additional query parameters.
    ///
    /// This does not mutate CSRF state and can be called concurrently through
    /// shared references.
    ///
    /// # Errors
    ///
    /// Returns [`SapClientError`] for URL, network, HTTP, or response-body failures.
    pub async fn get_text_with_query(
        &self,
        path: &str,
        query: &[(&str, &str)],
    ) -> Result<String, SapClientError> {
        let (_, response) = self.get_read_only(path, query, HeaderMap::new()).await?;
        response
            .text()
            .await
            .map_err(|error| body_failure(Sent::Read, &self.base_url, &error))
    }

    /// Fetches a text response together with its status and content type.
    ///
    /// For callers that pass a response on rather than parse it, and so have to
    /// say what it was.
    ///
    /// # Errors
    ///
    /// Returns [`SapClientError`] for URL, network, HTTP, or response-body failures.
    pub async fn get_text_response(
        &self,
        path: &str,
        query: &[(&str, &str)],
    ) -> Result<TextResponse, SapClientError> {
        let (_, response) = self.get_read_only(path, query, HeaderMap::new()).await?;
        let status = response.status().as_u16();
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let body = response
            .text()
            .await
            .map_err(|error| body_failure(Sent::Read, &self.base_url, &error))?;
        Ok(TextResponse {
            status,
            content_type,
            body,
        })
    }

    /// Fetches response bytes with caller-provided headers.
    ///
    /// This is kept inside the SAP layer for workflows, such as ADT editing,
    /// that must keep a read in the same explicitly stateful session as a lock.
    pub(crate) async fn get_bytes_with_query_and_headers(
        &self,
        path: &str,
        query: &[(&str, &str)],
        headers: HeaderMap,
    ) -> Result<Vec<u8>, SapClientError> {
        let (_, response) = self.get_read_only(path, query, headers).await?;
        response
            .bytes()
            .await
            .map(|bytes| bytes.to_vec())
            .map_err(|error| body_failure(Sent::Read, &self.base_url, &error))
    }

    /// Sends a text PUT request using the SAP session and CSRF token.
    ///
    /// The CSRF token is fetched through ADT discovery when this client does not
    /// already have one. Caller-provided headers are preserved.
    ///
    /// # Errors
    ///
    /// Returns [`SapClientError`] when the CSRF handshake, request, or response fails.
    pub async fn put_text(
        &mut self,
        path: &str,
        query: &[(&str, &str)],
        body: &str,
        headers: HeaderMap,
    ) -> Result<String, SapClientError> {
        self.ensure_csrf().await?;
        let url = self.request_url(path, query)?;
        let request = self
            .session
            .http
            .put(url.clone())
            .headers(self.session.note(headers))
            .basic_auth(&self.username, Some(&self.password))
            .body(body.to_owned());
        let response = self
            .apply_session_headers(request, true)
            .send()
            .await
            .map_err(|error| send_failure(Sent::Change, &url, &error))?;
        if !response.status().is_success() {
            return Err(self.http_error(url, response).await);
        }
        self.capture_csrf_token(&response);
        response
            .text()
            .await
            .map_err(|error| body_failure(Sent::Change, &self.base_url, &error))
    }

    /// Sends a DELETE request using the SAP session and CSRF token.
    ///
    /// # Errors
    ///
    /// Returns [`SapClientError`] when the CSRF handshake, request, or response fails.
    pub async fn delete(
        &mut self,
        path: &str,
        query: &[(&str, &str)],
        headers: HeaderMap,
    ) -> Result<(), SapClientError> {
        self.ensure_csrf().await?;
        let url = self.request_url(path, query)?;
        let request = self
            .session
            .http
            .delete(url.clone())
            .headers(self.session.note(headers))
            .basic_auth(&self.username, Some(&self.password));
        let response = self
            .apply_session_headers(request, true)
            .send()
            .await
            .map_err(|error| send_failure(Sent::Change, &url, &error))?;
        if !response.status().is_success() {
            return Err(self.http_error(url, response).await);
        }
        self.capture_csrf_token(&response);
        Ok(())
    }

    /// Sends a text POST request using the SAP session and CSRF token.
    ///
    /// The CSRF token is fetched through ADT discovery when this client does not
    /// already have one. The optional body is sent as text and caller-provided
    /// headers are preserved.
    ///
    /// # Errors
    ///
    /// Returns [`SapClientError`] when the CSRF handshake, request, or response fails.
    pub async fn post_text(
        &mut self,
        path: &str,
        query: &[(&str, &str)],
        body: Option<&str>,
        headers: HeaderMap,
    ) -> Result<String, SapClientError> {
        let (body, _) = self
            .post_text_with_location(path, query, body, headers)
            .await?;
        Ok(body)
    }

    /// Sends a text POST and also reports the `Location` of what it created.
    ///
    /// Some ADT creations answer with an empty body and name the new object
    /// only in this header, so a caller that reads the body alone cannot tell
    /// what it just made.
    ///
    /// # Errors
    ///
    /// Returns [`SapClientError`] when the CSRF handshake, request, or response fails.
    pub async fn post_text_with_location(
        &mut self,
        path: &str,
        query: &[(&str, &str)],
        body: Option<&str>,
        headers: HeaderMap,
    ) -> Result<(String, Option<String>), SapClientError> {
        self.post_text_within(path, query, body, headers, None)
            .await
    }

    /// Sends a text POST that may take longer than the client's usual
    /// request timeout, such as a test run, which SAP answers only when every
    /// test has finished.
    ///
    /// # Errors
    ///
    /// Returns [`SapClientError`] when the CSRF handshake, request, or response
    /// fails, including a [`SapClientError::AnswerLost`] when `timeout` passes.
    pub async fn post_text_with_timeout(
        &mut self,
        path: &str,
        query: &[(&str, &str)],
        body: Option<&str>,
        headers: HeaderMap,
        timeout: Duration,
    ) -> Result<String, SapClientError> {
        let (body, _) = self
            .post_text_within(path, query, body, headers, Some(timeout))
            .await?;
        Ok(body)
    }

    async fn post_text_within(
        &mut self,
        path: &str,
        query: &[(&str, &str)],
        body: Option<&str>,
        headers: HeaderMap,
        timeout: Option<Duration>,
    ) -> Result<(String, Option<String>), SapClientError> {
        self.ensure_csrf().await?;
        let url = self.request_url(path, query)?;
        let mut request = self
            .session
            .http
            .post(url.clone())
            .headers(self.session.note(headers))
            .basic_auth(&self.username, Some(&self.password));
        if let Some(timeout) = timeout {
            // Overrides the client's timeout for this request only.
            request = request.timeout(timeout);
        }
        if let Some(body) = body {
            request = request.body(body.to_owned());
        }
        let response = self
            .apply_session_headers(request, true)
            .send()
            .await
            .map_err(|error| send_failure(Sent::Change, &url, &error))?;
        if !response.status().is_success() {
            return Err(self.http_error(url, response).await);
        }
        self.capture_csrf_token(&response);
        let location = response
            .headers()
            .get("location")
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let body = response
            .text()
            .await
            .map_err(|error| body_failure(Sent::Change, &self.base_url, &error))?;
        Ok((body, location))
    }

    /// Sends one request to an application service, such as an OData service.
    ///
    /// For a method other than GET, a CSRF token is first fetched from
    /// `token_path`, the service's own root: the token ADT discovery hands out
    /// is not one every service accepts.
    ///
    /// # Errors
    ///
    /// Returns [`SapClientError`] when the token fetch, the request or its
    /// body fails, or the service answers with an error, carrying its message.
    pub async fn send_to_service(
        &mut self,
        method: Method,
        path: &str,
        token_path: &str,
        body: Option<&str>,
        headers: HeaderMap,
    ) -> Result<ServiceResponse, SapClientError> {
        let mutating = method != Method::GET;
        if mutating {
            self.csrf_token = None;
            let mut fetch = HeaderMap::new();
            fetch.insert("X-CSRF-Token", HeaderValue::from_static("Fetch"));
            let _ = self.get(token_path, &[], fetch).await?;
        }
        let url = self.request_url(path, &[])?;
        let mut request = self
            .session
            .http
            .request(method, url.clone())
            .headers(self.session.note(headers))
            .basic_auth(&self.username, Some(&self.password));
        if let Some(body) = body {
            request = request.body(body.to_owned());
        }
        let sent = if mutating { Sent::Change } else { Sent::Read };
        let response = self
            .apply_session_headers(request, mutating)
            .send()
            .await
            .map_err(|error| send_failure(sent, &url, &error))?;
        if !response.status().is_success() {
            return Err(self.http_error(url, response).await);
        }
        let header = |name: &str| {
            response
                .headers()
                .get(name)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned)
        };
        let (content_type, etag, location, sap_messages) = (
            header("content-type"),
            header("etag"),
            header("location"),
            header("sap-messages"),
        );
        let status = response.status().as_u16();
        let body = response
            .text()
            .await
            .map_err(|error| body_failure(sent, &self.base_url, &error))?;
        Ok(ServiceResponse {
            status,
            content_type,
            etag,
            location,
            sap_messages,
            body,
        })
    }

    /// Ensures that a CSRF token and session are available for read-only POSTs.
    ///
    /// Call this before issuing concurrent requests through
    /// [`Self::post_text_read_only`]. If the client already has a token, this is
    /// a no-op.
    ///
    /// # Errors
    ///
    /// Returns [`SapClientError`] when the discovery handshake fails.
    pub async fn establish_csrf_session(&mut self) -> Result<(), SapClientError> {
        self.ensure_csrf().await
    }

    /// Sends a text POST that changes nothing SAP stores, such as a search or
    /// a lock, so losing its answer leaves no doubt about the object.
    ///
    /// # Errors
    ///
    /// Returns [`SapClientError`] when the CSRF handshake, request, or response fails.
    pub async fn post_text_without_change(
        &mut self,
        path: &str,
        query: &[(&str, &str)],
        body: Option<&str>,
        headers: HeaderMap,
    ) -> Result<String, SapClientError> {
        self.ensure_csrf().await?;
        self.post_text_read_only(path, query, body, headers).await
    }

    /// Sends a text POST using an already-established CSRF/session state.
    ///
    /// This method does not perform a CSRF handshake or mutate client state, so
    /// it can be used for concurrent read-only POST requests after
    /// [`Self::establish_csrf_session`] has established the session.
    ///
    /// # Errors
    ///
    /// Returns [`SapClientError`] when the request or response fails.
    pub async fn post_text_read_only(
        &self,
        path: &str,
        query: &[(&str, &str)],
        body: Option<&str>,
        headers: HeaderMap,
    ) -> Result<String, SapClientError> {
        let url = self.request_url(path, query)?;
        let mut request = self
            .session
            .http
            .post(url.clone())
            .headers(self.session.note(headers))
            .basic_auth(&self.username, Some(&self.password));
        if let Some(body) = body {
            request = request.body(body.to_owned());
        }
        let response = self
            .apply_session_headers(request, true)
            .send()
            .await
            .map_err(|error| send_failure(Sent::Read, &url, &error))?;
        if !response.status().is_success() {
            return Err(self.http_error(url, response).await);
        }
        response
            .text()
            .await
            .map_err(|error| body_failure(Sent::Read, &self.base_url, &error))
    }

    /// Refreshes the CSRF token and session state through ADT discovery.
    ///
    /// # Errors
    ///
    /// Returns [`SapClientError`] when the discovery handshake fails.
    pub async fn refresh_csrf(&mut self) -> Result<(), SapClientError> {
        self.csrf_token = None;
        let mut headers = HeaderMap::new();
        headers.insert("X-CSRF-Token", HeaderValue::from_static("Fetch"));
        let _ = self.get(DISCOVERY_PATH, &[], headers).await?;
        Ok(())
    }

    /// Fetches SAP ADT discovery metadata to verify the connection and credentials.
    ///
    /// # Errors
    ///
    /// Returns [`SapClientError`] when discovery cannot be reached or SAP rejects the request.
    pub async fn test_connection(&mut self) -> Result<DiscoveryResult, SapClientError> {
        let mut headers = HeaderMap::new();
        headers.insert("X-CSRF-Token", HeaderValue::from_static("Fetch"));

        let (url, response) = self.get(DISCOVERY_PATH, &[], headers).await?;
        let status = response.status();

        Ok(DiscoveryResult {
            url,
            status,
            csrf_token_received: self.csrf_token.is_some(),
        })
    }

    async fn ensure_csrf(&mut self) -> Result<(), SapClientError> {
        if self.csrf_token.is_some() {
            return Ok(());
        }
        let mut headers = HeaderMap::new();
        headers.insert("X-CSRF-Token", HeaderValue::from_static("Fetch"));
        let _ = self.get(DISCOVERY_PATH, &[], headers).await?;
        Ok(())
    }

    async fn get_read_only(
        &self,
        path: &str,
        query: &[(&str, &str)],
        headers: HeaderMap,
    ) -> Result<(Url, Response), SapClientError> {
        let url = self.request_url(path, query)?;
        let request = self
            .session
            .http
            .get(url.clone())
            .headers(self.session.note(headers))
            .basic_auth(&self.username, Some(&self.password));
        let response = self
            .apply_session_headers(request, false)
            .send()
            .await
            .map_err(|error| send_failure(Sent::Read, &url, &error))?;

        if !response.status().is_success() {
            return Err(self.http_error(url, response).await);
        }

        Ok((url, response))
    }

    async fn get(
        &mut self,
        path: &str,
        query: &[(&str, &str)],
        headers: HeaderMap,
    ) -> Result<(Url, Response), SapClientError> {
        let url = self.request_url(path, query)?;
        let request = self
            .session
            .http
            .get(url.clone())
            .headers(self.session.note(headers))
            .basic_auth(&self.username, Some(&self.password));
        let response = self
            .apply_session_headers(request, false)
            .send()
            .await
            .map_err(|error| send_failure(Sent::Read, &url, &error))?;

        if !response.status().is_success() {
            return Err(self.http_error(url, response).await);
        }

        self.capture_csrf_token(&response);
        Ok((url, response))
    }

    fn apply_session_headers(&self, mut request: RequestBuilder, mutating: bool) -> RequestBuilder {
        if mutating && let Some(token) = &self.csrf_token {
            request = request.header("X-CSRF-Token", token);
        }
        request
    }

    fn capture_csrf_token(&mut self, response: &Response) {
        if let Some(token) = response.headers().get("x-csrf-token")
            && let Ok(token) = token.to_str()
        {
            self.csrf_token = Some(token.to_owned());
        }
    }

    fn request_url(&self, path: &str, query: &[(&str, &str)]) -> Result<Url, SapClientError> {
        let mut url = self
            .base_url
            .join(path)
            .map_err(|source| SapClientError::InvalidUrl {
                url: self.base_url.to_string(),
                source,
            })?;
        {
            let mut pairs = url.query_pairs_mut();
            pairs.append_pair("sap-client", &self.client_id);
            for (name, value) in query {
                pairs.append_pair(name, value);
            }
        }
        Ok(url)
    }
}

fn classify_http_status(status: StatusCode) -> SapHttpErrorKind {
    match status {
        StatusCode::UNAUTHORIZED => SapHttpErrorKind::AuthenticationFailed,
        StatusCode::FORBIDDEN => SapHttpErrorKind::Forbidden,
        StatusCode::NOT_FOUND => SapHttpErrorKind::NotFound,
        status if status.is_server_error() => SapHttpErrorKind::ServerError,
        _ => SapHttpErrorKind::Other,
    }
}

fn name_password_source(message: &mut String, source: &PasswordSource) {
    let message_end = if message.ends_with('.') { "" } else { "." };
    let _ = write!(
        message,
        "{message_end} The password came from {}.",
        source.describe()
    );
}

async fn http_error(url: Url, response: Response) -> SapClientError {
    let status = response.status();
    let body = response.text().await.ok();
    if status == StatusCode::BAD_REQUEST
        && body
            .as_deref()
            .is_some_and(|body| body.contains(SESSION_LOST_MARKER))
    {
        return SapClientError::Http {
            kind: SapHttpErrorKind::SessionLost,
            status,
            url: url.to_string(),
            message: SESSION_LOST_MESSAGE.to_owned(),
        };
    }
    let message = body
        .as_deref()
        .and_then(extract_sap_message)
        .unwrap_or_else(|| {
            status
                .canonical_reason()
                .unwrap_or("request failed")
                .to_owned()
        });
    SapClientError::Http {
        kind: classify_http_status(status),
        status,
        url: url.to_string(),
        message,
    }
}

/// Whether the request could have changed something SAP stores.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sent {
    Read,
    Change,
}

fn send_failure(sent: Sent, url: &Url, error: &reqwest::Error) -> SapClientError {
    let url = url.to_string();
    let message = describe_network_error(error);
    if sent == Sent::Read || error.is_connect() || error.is_builder() {
        SapClientError::Network { url, message }
    } else {
        SapClientError::AnswerLost { url, message }
    }
}

fn body_failure(sent: Sent, url: &Url, error: &reqwest::Error) -> SapClientError {
    let url = url.to_string();
    let message = format!("could not read SAP response body: {error}");
    match sent {
        Sent::Read => SapClientError::Network { url, message },
        Sent::Change => SapClientError::AnswerLost { url, message },
    }
}

fn describe_network_error(error: &reqwest::Error) -> String {
    if error.is_timeout() {
        "request timed out; check that the VPN is connected and SAP is reachable".to_owned()
    } else if error.is_builder() {
        error.to_string()
    } else {
        format!("{error}; check the VPN and SAP host")
    }
}

fn extract_sap_message(body: &str) -> Option<String> {
    if let Some(message) = extract_odata_json_message(body) {
        return Some(message);
    }
    let message =
        find_xml_text(body, "message").or_else(|| find_xml_text(body, "localizedMessage"))?;
    let message = decode_xml_entities(message.trim());
    (!message.is_empty()).then_some(message)
}

/// The message of an OData JSON error: `error.message` as a string in V4, or
/// `error.message.value` in V2. The XML extraction never sees these, so a bad
/// `$filter` would otherwise read as just "Bad Request".
fn extract_odata_json_message(body: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(body.trim_start()).ok()?;
    let message = value.get("error")?.get("message")?;
    let text = message
        .as_str()
        .or_else(|| message.get("value").and_then(serde_json::Value::as_str))?
        .trim();
    (!text.is_empty()).then(|| text.to_owned())
}

fn find_xml_text<'a>(body: &'a str, element: &str) -> Option<&'a str> {
    let mut search_from = 0;
    while let Some(relative) = body[search_from..].find('<') {
        let open = search_from + relative;
        let after_open = &body[open + 1..];
        let name_end = after_open.find([' ', '>', '/'])?;
        let qualified_name = &after_open[..name_end];
        if qualified_name.rsplit(':').next() != Some(element) {
            search_from = open + 1;
            continue;
        }

        let start = body[open..].find('>')? + open + 1;
        let closing = format!("</{qualified_name}>");
        let close = body[start..].find(&closing)? + start;
        return Some(&body[start..close]);
    }
    None
}

fn decode_xml_entities(value: &str) -> String {
    value
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
}

#[cfg(test)]
mod tests {
    use reqwest::StatusCode;
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{method, path},
    };

    use super::{
        HeaderMap, HeaderValue, Ordering, STATEFUL_HEADER, SapHttpErrorKind, Session, Url,
        classify_http_status, decode_xml_entities, extract_sap_message,
    };

    async fn stateful_session(server: &MockServer, logoff_status: u16) -> std::sync::Arc<Session> {
        Mock::given(method("GET"))
            .and(path("/sap/public/bc/icf/logoff"))
            .respond_with(ResponseTemplate::new(logoff_status))
            .mount(server)
            .await;
        let logoff_url = Url::parse(&format!("{}/sap/public/bc/icf/logoff", server.uri())).unwrap();
        let session = Session::open(false, logoff_url, "developer", "password").unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(STATEFUL_HEADER, HeaderValue::from_static("stateful"));
        let _ = session.note(headers);
        session
    }

    #[tokio::test]
    async fn a_failed_logoff_is_left_for_the_exit_to_retry() {
        let server = MockServer::start().await;
        let session = stateful_session(&server, 500).await;

        assert!(!session.log_off().await);
        assert!(session.stateful.load(Ordering::Relaxed));
    }

    #[tokio::test]
    async fn a_confirmed_logoff_is_not_repeated() {
        let server = MockServer::start().await;
        let session = stateful_session(&server, 200).await;

        assert!(session.log_off().await);
        assert!(!session.stateful.load(Ordering::Relaxed));
        assert!(session.log_off().await);
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }

    #[test]
    fn extracts_sap_message_from_xml() {
        let body = r#"<error><message>Invalid &amp; expired credentials</message></error>"#;
        assert_eq!(
            extract_sap_message(body).as_deref(),
            Some("Invalid & expired credentials")
        );
    }

    #[test]
    fn extracts_namespaced_sap_message() {
        let body = r#"<a:error><a:message>Not authorized</a:message></a:error>"#;
        assert_eq!(extract_sap_message(body).as_deref(), Some("Not authorized"));
    }

    #[test]
    fn prefers_message_over_localized_message() {
        let body = r#"<error><localizedMessage>Localized</localizedMessage><message>Primary</message></error>"#;
        assert_eq!(extract_sap_message(body).as_deref(), Some("Primary"));
    }

    #[test]
    fn extracts_the_message_of_an_odata_json_error() {
        let v4 = r#"{"error":{"code":"/IWBEP/CM_V4_RUNTIME/021","message":"Property 'Nope' is unknown","details":[]}}"#;
        assert_eq!(
            extract_sap_message(v4).as_deref(),
            Some("Property 'Nope' is unknown")
        );
        let v2 = r#"{"error":{"code":"005056A509B11EE1B9A8FEC11C21578E","message":{"lang":"en","value":"Invalid filter expression"}}}"#;
        assert_eq!(
            extract_sap_message(v2).as_deref(),
            Some("Invalid filter expression")
        );
    }

    #[test]
    fn decodes_xml_entities() {
        assert_eq!(decode_xml_entities("a &lt; b &amp; c"), "a < b & c");
    }

    #[test]
    fn classifies_http_statuses_for_agents() {
        assert_eq!(
            classify_http_status(StatusCode::UNAUTHORIZED),
            SapHttpErrorKind::AuthenticationFailed
        );
        assert_eq!(
            classify_http_status(StatusCode::FORBIDDEN),
            SapHttpErrorKind::Forbidden
        );
        assert_eq!(
            classify_http_status(StatusCode::NOT_FOUND),
            SapHttpErrorKind::NotFound
        );
        assert_eq!(
            classify_http_status(StatusCode::INTERNAL_SERVER_ERROR),
            SapHttpErrorKind::ServerError
        );
        assert_eq!(
            classify_http_status(StatusCode::BAD_REQUEST),
            SapHttpErrorKind::Other
        );
    }

    #[test]
    fn error_kinds_have_stable_codes_and_hints() {
        assert_eq!(
            SapHttpErrorKind::AuthenticationFailed.code(),
            "authentication_failed"
        );
        assert!(!SapHttpErrorKind::Forbidden.hint().is_empty());
    }
}
