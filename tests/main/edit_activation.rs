use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::{Duration, Instant};

use fractal::config::EditPolicy;
use fractal::journal::entry::{EntryStatus, EntrySystem, Stream};
use fractal::journal::recorder::Journal;
use fractal::reportable_error::ReportableError;
use fractal::sap::class_include::ClassInclude;
use fractal::{
    config::Profile,
    sap::{
        adt_message_severity::AdtMessageSeverity,
        client::SapClient,
        editable_source::EditableAdtObjectType,
        source_activation::{
            AdtSourceActivationError, AdtSourceActivationRequest, activate_adt_source,
        },
    },
    source_change::source_sha256,
};
use wiremock::{
    Mock, MockServer, Request, Respond, ResponseTemplate,
    matchers::{body_string, header, method, path, query_param, query_param_is_missing},
};

const OBJECT_URI: &str = "/sap/bc/adt/oo/classes/zcl_sample";
const SOURCE_URI: &str = "/sap/bc/adt/oo/classes/zcl_sample/source/main";
const SOURCE: &str = "CLASS zcl_sample DEFINITION.\nENDCLASS.\n";
const LOCK_HANDLE: &str = "202608231234567890";

fn profile(base_url: String) -> Profile {
    Profile {
        base_url,
        client: "100".to_owned(),
        username: "developer".to_owned(),
        insecure_tls: false,
        password_command: None,
        allow_run: false,
        edit_packages: None,
        allow_temporary_package: true,
        customer_namespaces: vec!["Z*".to_owned()],
    }
}

fn activation_request(transport: Option<&str>) -> AdtSourceActivationRequest {
    AdtSourceActivationRequest {
        object_type: EditableAdtObjectType::Class,
        name: "zcl_sample".to_owned(),
        transport: transport.map(str::to_owned),
    }
}

async fn mount_csrf_session(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path("/sap/bc/adt/core/discovery"))
        .and(query_param("sap-client", "100"))
        .and(header("x-csrf-token", "Fetch"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("x-csrf-token", "activation-csrf")
                .insert_header("set-cookie", "SAP_SESSIONID=activation-test; Path=/"),
        )
        .expect(1)
        .mount(server)
        .await;
}

async fn mount_source_read(server: &MockServer, version: &str, source: &'static str) {
    mount_source_read_response(
        server,
        version,
        ResponseTemplate::new(200).set_body_string(source),
    )
    .await;
}

async fn mount_source_read_response(
    server: &MockServer,
    version: &str,
    response: ResponseTemplate,
) {
    Mock::given(method("GET"))
        .and(path(SOURCE_URI))
        .and(query_param("version", version))
        .and(query_param("sap-client", "100"))
        .respond_with(response)
        .expect(1)
        .mount(server)
        .await;
}

fn checkrun_body() -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><chkrun:checkObjectList xmlns:chkrun=\"http://www.sap.com/adt/checkrun\" xmlns:adtcore=\"http://www.sap.com/adt/core\"><chkrun:checkObject adtcore:uri=\"{SOURCE_URI}\" chkrun:version=\"inactive\"/></chkrun:checkObjectList>"
    )
}

async fn mount_checkrun(server: &MockServer, response: &'static str) {
    mount_checkrun_response(server, ResponseTemplate::new(200).set_body_string(response)).await;
}

async fn mount_checkrun_response(server: &MockServer, response: ResponseTemplate) {
    Mock::given(method("POST"))
        .and(path("/sap/bc/adt/checkruns"))
        .and(query_param("reporters", "abapCheckRun"))
        .and(query_param("sap-client", "100"))
        .and(header("x-csrf-token", "activation-csrf"))
        .and(header("cookie", "SAP_SESSIONID=activation-test"))
        .and(header(
            "content-type",
            "application/vnd.sap.adt.checkobjects+xml",
        ))
        .and(header(
            "accept",
            "application/vnd.sap.adt.checkmessages+xml",
        ))
        .and(body_string(checkrun_body()))
        .respond_with(response)
        .expect(1)
        .mount(server)
        .await;
}

fn activation_body() -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><adtcore:objectReferences xmlns:adtcore=\"http://www.sap.com/adt/core\"><adtcore:objectReference adtcore:uri=\"{OBJECT_URI}\" adtcore:name=\"ZCL_SAMPLE\"/></adtcore:objectReferences>"
    )
}

async fn mount_activation(server: &MockServer, response: ResponseTemplate) {
    Mock::given(method("POST"))
        .and(path("/sap/bc/adt/activation"))
        .and(query_param("method", "activate"))
        .and(query_param("preauditRequested", "true"))
        .and(query_param("sap-client", "100"))
        .and(query_param_is_missing("corrNr"))
        .and(header("x-csrf-token", "activation-csrf"))
        .and(header("cookie", "SAP_SESSIONID=activation-test"))
        .and(header("content-type", "application/xml"))
        .and(header("accept", "application/xml"))
        .and(body_string(activation_body()))
        .respond_with(response)
        .expect(1)
        .mount(server)
        .await;
}

#[derive(Clone)]
struct InactiveObjectSequence {
    calls: Arc<AtomicUsize>,
    remains_after_activation: bool,
    post_activation_delay: Duration,
}

impl Respond for InactiveObjectSequence {
    fn respond(&self, _request: &Request) -> ResponseTemplate {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        let exists = call == 0 || self.remains_after_activation;
        let body = if exists {
            format!("<objects><object uri=\"{OBJECT_URI}\"/></objects>")
        } else {
            "<objects/>".to_owned()
        };
        let response = ResponseTemplate::new(200).set_body_string(body);
        if call > 0 && !self.post_activation_delay.is_zero() {
            response.set_delay(self.post_activation_delay)
        } else {
            response
        }
    }
}

async fn mount_inactive_sequence(server: &MockServer, remains_after_activation: bool) {
    mount_inactive_sequence_with_post_delay(server, remains_after_activation, Duration::ZERO).await;
}

async fn mount_inactive_sequence_with_post_delay(
    server: &MockServer,
    remains_after_activation: bool,
    post_activation_delay: Duration,
) {
    Mock::given(method("GET"))
        .and(path("/sap/bc/adt/activation/inactiveobjects"))
        .and(query_param("sap-client", "100"))
        .respond_with(InactiveObjectSequence {
            calls: Arc::new(AtomicUsize::new(0)),
            remains_after_activation,
            post_activation_delay,
        })
        .expect(2)
        .mount(server)
        .await;
}

async fn mount_clean_preflight(server: &MockServer) {
    mount_inactive_sequence(server, false).await;
    mount_source_read(server, "inactive", SOURCE).await;
    mount_csrf_session(server).await;
    mount_checkrun(
        server,
        r#"<chkrun:checkMessageList xmlns:chkrun="http://www.sap.com/adt/checkrun">
            <chkrun:checkMessage chkrun:type="W" chkrun:shortText="Obsolete statement" chkrun:line="5"/>
        </chkrun:checkMessageList>"#,
    )
    .await;
}

async fn mount_inputs_until_activation(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path("/sap/bc/adt/activation/inactiveobjects"))
        .and(query_param("sap-client", "100"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(format!("<objects><object uri=\"{OBJECT_URI}\"/></objects>")),
        )
        .expect(1)
        .mount(server)
        .await;
    mount_source_read(server, "inactive", SOURCE).await;
    mount_csrf_session(server).await;
    mount_checkrun(server, "<checkMessageList/>").await;
}

#[tokio::test]
async fn activates_and_verifies_the_exact_inactive_source() {
    let server = MockServer::start().await;
    mount_clean_preflight(&server).await;
    mount_activation(
        &server,
        ResponseTemplate::new(200).set_body_string(
            r#"<act:activationResult xmlns:act="http://www.sap.com/adt/activation" act:activationExecuted="true">
                <act:msg act:type="I" act:objDescr="Class ZCL_SAMPLE"><act:shortText><act:txt>Activation completed</act:txt></act:shortText></act:msg>
            </act:activationResult>"#,
        ),
    )
    .await;
    mount_source_read(&server, "active", SOURCE).await;

    let mut client = SapClient::new(&profile(server.uri()), "password".to_owned()).unwrap();
    let result = activate_adt_source(
        &mut client,
        &EditPolicy::namespaces_only(&["Z*"]),
        &activation_request(None),
        None,
    )
    .await
    .unwrap();

    assert_eq!(result.identity.name, "ZCL_SAMPLE");
    assert_eq!(result.identity.object_uri, OBJECT_URI);
    assert_eq!(result.inactive.sha256, source_sha256(SOURCE));
    assert_eq!(result.active.sha256, result.inactive.sha256);
    assert_eq!(result.sap_reported_activation_executed, Some(true));
    assert!(result.activation_response_parsed);
    assert_eq!(result.precheck.warnings, 1);
    assert_eq!(result.activation_messages.len(), 1);
    assert_eq!(
        result.activation_messages[0].severity,
        AdtMessageSeverity::Info
    );
    server.verify().await;
}

#[tokio::test]
async fn reads_inactive_source_and_runs_precheck_concurrently() {
    let server = MockServer::start().await;
    mount_inactive_sequence(&server, false).await;
    mount_source_read_response(
        &server,
        "inactive",
        ResponseTemplate::new(200)
            .set_body_string(SOURCE)
            .set_delay(Duration::from_millis(500)),
    )
    .await;
    mount_csrf_session(&server).await;
    mount_checkrun_response(
        &server,
        ResponseTemplate::new(200)
            .set_body_string("<checkMessageList/>")
            .set_delay(Duration::from_millis(500)),
    )
    .await;
    mount_activation(
        &server,
        ResponseTemplate::new(200)
            .set_body_string(r#"<activationResult activationExecuted="true"/>"#),
    )
    .await;
    mount_source_read(&server, "active", SOURCE).await;

    let mut client = SapClient::new(&profile(server.uri()), "password".to_owned()).unwrap();
    let started = Instant::now();
    activate_adt_source(
        &mut client,
        &EditPolicy::namespaces_only(&["Z*"]),
        &activation_request(None),
        None,
    )
    .await
    .unwrap();

    assert!(started.elapsed() < Duration::from_millis(850));
    server.verify().await;
}

#[tokio::test]
async fn reads_active_source_and_probes_inactive_state_concurrently() {
    let server = MockServer::start().await;
    mount_inactive_sequence_with_post_delay(&server, false, Duration::from_millis(500)).await;
    mount_source_read(&server, "inactive", SOURCE).await;
    mount_csrf_session(&server).await;
    mount_checkrun(&server, "<checkMessageList/>").await;
    mount_activation(
        &server,
        ResponseTemplate::new(200)
            .set_body_string(r#"<activationResult activationExecuted="true"/>"#),
    )
    .await;
    mount_source_read_response(
        &server,
        "active",
        ResponseTemplate::new(200)
            .set_body_string(SOURCE)
            .set_delay(Duration::from_millis(500)),
    )
    .await;

    let mut client = SapClient::new(&profile(server.uri()), "password".to_owned()).unwrap();
    let started = Instant::now();
    activate_adt_source(
        &mut client,
        &EditPolicy::namespaces_only(&["Z*"]),
        &activation_request(None),
        None,
    )
    .await
    .unwrap();

    assert!(started.elapsed() < Duration::from_millis(850));
    server.verify().await;
}

#[tokio::test]
async fn refuses_to_activate_when_no_inactive_version_exists() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/sap/bc/adt/activation/inactiveobjects"))
        .respond_with(ResponseTemplate::new(200).set_body_string("<objects/>"))
        .expect(1)
        .mount(&server)
        .await;

    let mut client = SapClient::new(&profile(server.uri()), "password".to_owned()).unwrap();
    let error = activate_adt_source(
        &mut client,
        &EditPolicy::namespaces_only(&["Z*"]),
        &activation_request(None),
        None,
    )
    .await
    .unwrap_err();

    assert!(matches!(
        error,
        AdtSourceActivationError::NoInactiveVersion { .. }
    ));
    assert_eq!(error.code(), "edit_activation_no_inactive_source");
    assert!(
        error
            .hint()
            .unwrap()
            .contains("fractal edit read --type CLAS --name ZCL_SAMPLE --version active"),
        "hint should name the object to inspect: {}",
        error.hint().unwrap_or_default()
    );
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
    server.verify().await;
}

#[tokio::test]
async fn syntax_errors_stop_before_transport_or_activation() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/sap/bc/adt/activation/inactiveobjects"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(format!("<objects><object uri=\"{OBJECT_URI}\"/></objects>")),
        )
        .expect(1)
        .mount(&server)
        .await;
    mount_source_read(&server, "inactive", SOURCE).await;
    mount_csrf_session(&server).await;
    mount_checkrun(
        &server,
        r#"<chkrun:checkMessageList xmlns:chkrun="http://www.sap.com/adt/checkrun"><chkrun:checkMessage chkrun:type="E" chkrun:shortText="Expected identifier" chkrun:line="3"/></chkrun:checkMessageList>"#,
    )
    .await;

    let mut client = SapClient::new(&profile(server.uri()), "password".to_owned()).unwrap();
    let error = activate_adt_source(
        &mut client,
        &EditPolicy::namespaces_only(&["Z*"]),
        &activation_request(Some("AB1K900575")),
        None,
    )
    .await
    .unwrap_err();

    assert!(
        error
            .hint()
            .unwrap()
            .contains("fractal edit check --type CLAS --name ZCL_SAMPLE --version inactive"),
        "precheck hint should name a runnable check command: {}",
        error.hint().unwrap_or_default()
    );
    let AdtSourceActivationError::PrecheckRejected {
        errors, messages, ..
    } = error
    else {
        panic!("expected rejected precheck");
    };
    assert_eq!(errors, 1);
    assert_eq!(messages[0].text, "Expected identifier");
    assert_eq!(server.received_requests().await.unwrap().len(), 4);
    server.verify().await;
}

#[tokio::test]
async fn reports_http_200_activation_refusal_and_messages() {
    let server = MockServer::start().await;
    mount_inactive_sequence(&server, true).await;
    mount_source_read(&server, "inactive", SOURCE).await;
    mount_csrf_session(&server).await;
    mount_checkrun(&server, "<checkMessageList/>").await;
    mount_activation(
        &server,
        ResponseTemplate::new(200).set_body_string(
            r#"<activationResult activationExecuted="false"><msg type="E" objDescr="Class ZCL_SAMPLE"><shortText><txt>Resource is not locked in a transport request</txt></shortText></msg></activationResult>"#,
        ),
    )
    .await;
    Mock::given(method("GET"))
        .and(path(SOURCE_URI))
        .and(query_param("version", "active"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(SOURCE)
                .set_delay(Duration::from_secs(5)),
        )
        .expect(1)
        .mount(&server)
        .await;

    let mut client = SapClient::new(&profile(server.uri()), "password".to_owned()).unwrap();
    let error = tokio::time::timeout(
        Duration::from_secs(2),
        activate_adt_source(
            &mut client,
            &EditPolicy::namespaces_only(&["Z*"]),
            &activation_request(None),
            None,
        ),
    )
    .await
    .expect("inactive refusal should not wait for the delayed active source")
    .unwrap_err();

    let AdtSourceActivationError::ActivationRefused {
        sap_reported_activation_executed,
        messages,
    } = error
    else {
        panic!("expected activation refusal");
    };
    assert_eq!(sap_reported_activation_executed, Some(false));
    assert_eq!(messages.len(), 1);
    assert!(messages[0].text.contains("not locked in a transport"));
    server.verify().await;
}

#[tokio::test]
async fn preserves_activation_http_failures_as_a_distinct_stage() {
    let server = MockServer::start().await;
    mount_inputs_until_activation(&server).await;
    mount_activation(
        &server,
        ResponseTemplate::new(403)
            .set_body_string("<error><message>Activation authorization missing</message></error>"),
    )
    .await;

    let mut client = SapClient::new(&profile(server.uri()), "password".to_owned()).unwrap();
    let error = activate_adt_source(
        &mut client,
        &EditPolicy::namespaces_only(&["Z*"]),
        &activation_request(None),
        None,
    )
    .await
    .unwrap_err();

    assert!(matches!(
        error,
        AdtSourceActivationError::ActivationRequest { .. }
    ));
    assert_eq!(error.code(), "edit_activation_request_failed");
    assert!(
        error
            .to_string()
            .contains("Activation authorization missing")
    );
    server.verify().await;
}

#[tokio::test]
async fn transport_attachment_failure_stops_before_activation() {
    let server = MockServer::start().await;
    mount_inputs_until_activation(&server).await;
    Mock::given(method("POST"))
        .and(path(OBJECT_URI))
        .and(query_param("_action", "LOCK"))
        .and(query_param("corrNr", "AB1K900575"))
        .respond_with(ResponseTemplate::new(409).set_body_string(
            "<error><message>Object is already locked in request AB1K900999</message></error>",
        ))
        .expect(1)
        .up_to_n_times(1)
        .mount(&server)
        .await;

    let mut client = SapClient::new(&profile(server.uri()), "password".to_owned()).unwrap();
    let error = activate_adt_source(
        &mut client,
        &EditPolicy::namespaces_only(&["Z*"]),
        &activation_request(Some("AB1K900575")),
        None,
    )
    .await
    .unwrap_err();

    assert!(matches!(
        error,
        AdtSourceActivationError::TransportAttachment(_)
    ));
    assert_eq!(error.code(), "edit_transport_refused");
    assert!(error.hint().unwrap().contains("AB1K900999"));
    server.verify().await;
}

#[tokio::test]
async fn a_transport_refusal_names_the_request_the_check_reports() {
    let server = MockServer::start().await;
    mount_inputs_until_activation(&server).await;
    Mock::given(method("POST"))
        .and(path(OBJECT_URI))
        .and(query_param("_action", "LOCK"))
        .and(query_param("corrNr", "A4HK900783"))
        .respond_with(ResponseTemplate::new(500).set_body_string(
            "<error><message>Object R3TR CLAS ZCL_SAMPLE is already locked in request A4HK900781 of user DEVUSER2</message></error>",
        ))
        .expect(1)
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/sap/bc/adt/cts/transportchecks"))
        .respond_with(
            ResponseTemplate::new(200).set_body_string(include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/testdata/transport_check/held.xml"
            ))),
        )
        .expect(1)
        .mount(&server)
        .await;

    let mut client = SapClient::new(&profile(server.uri()), "password".to_owned()).unwrap();
    let error = activate_adt_source(
        &mut client,
        &EditPolicy::namespaces_only(&["Z*"]),
        &activation_request(Some("A4HK900783")),
        None,
    )
    .await
    .unwrap_err();

    assert_eq!(error.code(), "edit_transport_refused");
    let hint = error.hint().unwrap();
    assert!(
        hint.starts_with("A4HK900783 is a task of request A4HK900781"),
        "{hint}"
    );
    assert!(hint.contains("someone else's"), "{hint}");
    assert_eq!(
        error.suggested_command().as_deref(),
        Some("fractal transport show A4HK900781")
    );
    server.verify().await;
}

#[tokio::test]
async fn distinguishes_post_activation_source_mismatch() {
    const DIFFERENT_ACTIVE: &str = "CLASS zcl_sample DEFINITION PUBLIC.\nENDCLASS.\n";
    let server = MockServer::start().await;
    mount_clean_preflight(&server).await;
    mount_activation(
        &server,
        ResponseTemplate::new(200)
            .set_body_string(r#"<activationResult activationExecuted="true"/>"#),
    )
    .await;
    mount_source_read(&server, "active", DIFFERENT_ACTIVE).await;

    let mut client = SapClient::new(&profile(server.uri()), "password".to_owned()).unwrap();
    let error = activate_adt_source(
        &mut client,
        &EditPolicy::namespaces_only(&["Z*"]),
        &activation_request(None),
        None,
    )
    .await
    .unwrap_err();

    let AdtSourceActivationError::VerificationMismatch {
        inactive_sha256,
        active_sha256,
        ..
    } = error
    else {
        panic!("expected verification mismatch");
    };
    assert_eq!(inactive_sha256, source_sha256(SOURCE));
    assert_eq!(active_sha256, source_sha256(DIFFERENT_ACTIVE));
    server.verify().await;
}

#[tokio::test]
async fn attaches_the_parent_transport_before_activation() {
    let server = MockServer::start().await;
    mount_clean_preflight(&server).await;
    Mock::given(method("POST"))
        .and(path(OBJECT_URI))
        .and(query_param("_action", "LOCK"))
        .and(query_param("accessMode", "MODIFY"))
        .and(query_param("corrNr", "AB1K900575"))
        .and(header("x-sap-adt-sessiontype", "stateful"))
        .respond_with(ResponseTemplate::new(200).set_body_string(format!(
            "<lockResult><LOCK_HANDLE>{LOCK_HANDLE}</LOCK_HANDLE></lockResult>"
        )))
        .expect(1)
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(OBJECT_URI))
        .and(query_param("_action", "UNLOCK"))
        .and(query_param("lockHandle", LOCK_HANDLE))
        .and(query_param_is_missing("corrNr"))
        .and(header("x-sap-adt-sessiontype", "stateful"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    mount_activation(
        &server,
        ResponseTemplate::new(200)
            .set_body_string(r#"<activationResult activationExecuted="true"/>"#),
    )
    .await;
    mount_source_read(&server, "active", SOURCE).await;

    let mut client = SapClient::new(&profile(server.uri()), "password".to_owned()).unwrap();
    let result = activate_adt_source(
        &mut client,
        &EditPolicy::namespaces_only(&["Z*"]),
        &activation_request(Some(" ab1k900575 ")),
        None,
    )
    .await
    .unwrap();

    assert_eq!(result.transport.as_deref(), Some("AB1K900575"));
    let paths = server
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .map(|request| request.url.path().to_owned())
        .collect::<Vec<_>>();
    let lock_position = paths.iter().position(|path| path == OBJECT_URI).unwrap();
    let activation_position = paths
        .iter()
        .position(|path| path == "/sap/bc/adt/activation")
        .unwrap();
    assert!(lock_position < activation_position);
    server.verify().await;
}

#[tokio::test]
async fn verified_activation_survives_an_unparseable_success_body() {
    let server = MockServer::start().await;
    mount_clean_preflight(&server).await;
    mount_activation(
        &server,
        ResponseTemplate::new(200).set_body_string("not XML"),
    )
    .await;
    mount_source_read(&server, "active", SOURCE).await;

    let mut client = SapClient::new(&profile(server.uri()), "password".to_owned()).unwrap();
    let result = activate_adt_source(
        &mut client,
        &EditPolicy::namespaces_only(&["Z*"]),
        &activation_request(None),
        None,
    )
    .await
    .unwrap();

    assert!(!result.activation_response_parsed);
    assert_eq!(result.sap_reported_activation_executed, None);
    assert!(result.activation_messages.is_empty());
    server.verify().await;
}

const PREVIOUS_ACTIVE: &str = "CLASS zcl_sample DEFINITION.\n\" old\nENDCLASS.\n";

/// A journal over a temporary directory, so a test never touches the real
/// journal.
fn journal(dir: &tempfile::TempDir) -> Journal {
    Journal::with_roots(
        dir.path().join("blobs"),
        dir.path().join("journal/qas"),
        EntrySystem {
            base_url: "https://sap.example:8001".to_owned(),
            profile: "dev".to_owned(),
            client: "100".to_owned(),
            user: "developer".to_owned(),
        },
    )
}

/// Journaling adds a read of the active version before the activation, so the
/// same URI answers twice: the previous active source, then the activated one.
async fn mount_active_reads_before_and_after(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path(SOURCE_URI))
        .and(query_param("version", "active"))
        .respond_with(ResponseTemplate::new(200).set_body_string(PREVIOUS_ACTIVE))
        .up_to_n_times(1)
        .expect(1)
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path(SOURCE_URI))
        .and(query_param("version", "active"))
        .respond_with(ResponseTemplate::new(200).set_body_string(SOURCE))
        .mount(server)
        .await;
}

#[tokio::test]
async fn a_journalled_activation_records_the_previous_active_source() {
    let server = MockServer::start().await;
    mount_clean_preflight(&server).await;
    mount_activation(
        &server,
        ResponseTemplate::new(200).set_body_string("<activationResult/>"),
    )
    .await;
    mount_active_reads_before_and_after(&server).await;
    let dir = tempfile::tempdir().unwrap();
    let journal = journal(&dir);

    let mut client = SapClient::new(&profile(server.uri()), "password".to_owned()).unwrap();
    activate_adt_source(
        &mut client,
        &EditPolicy::namespaces_only(&["Z*"]),
        &activation_request(None),
        Some(&journal),
    )
    .await
    .unwrap();

    let entry = journal
        .entries()
        .latest_for(OBJECT_URI)
        .unwrap()
        .expect("an entry was written");

    assert_eq!(entry.status, EntryStatus::Succeeded);
    let images = entry
        .activation_images(Stream::Include(ClassInclude::Main))
        .expect("an activation");
    // The before-image is what nothing read before this feature, and the only
    // thing an undo of this activation could restore.
    let before = images
        .active_before
        .sha256()
        .expect("had an active version");
    assert_eq!(journal.blobs().read(before).unwrap(), PREVIOUS_ACTIVE);
    let after = images.active_after.as_ref().unwrap().sha256().unwrap();
    assert_eq!(journal.blobs().read(after).unwrap(), SOURCE);
}

#[tokio::test]
async fn an_unreadable_active_version_stops_the_activation_before_it_is_sent() {
    // Recorded as "no active version", a 500 would make an undo of this
    // activation treat it as the object's first. A program, because a class
    // reads its includes on a path that already refused.
    const PROGRAM: &str = "/sap/bc/adt/programs/programs/zsample";
    let server = MockServer::start().await;
    mount_csrf_session(&server).await;
    Mock::given(method("GET"))
        .and(path("/sap/bc/adt/activation/inactiveobjects"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(format!("<objects><object uri=\"{PROGRAM}\"/></objects>")),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{PROGRAM}/source/main")))
        .and(query_param("version", "inactive"))
        .respond_with(ResponseTemplate::new(200).set_body_string("REPORT zsample.\n"))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/sap/bc/adt/checkruns"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<chkrun:checkMessageList xmlns:chkrun="http://www.sap.com/adt/checkrun"/>"#,
        ))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{PROGRAM}/source/main")))
        .and(query_param("version", "active"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/sap/bc/adt/activation"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let journal = journal(&dir);

    let mut client = SapClient::new(&profile(server.uri()), "password".to_owned()).unwrap();
    let error = activate_adt_source(
        &mut client,
        &EditPolicy::namespaces_only(&["Z*"]),
        &AdtSourceActivationRequest {
            object_type: EditableAdtObjectType::Program,
            name: "zsample".to_owned(),
            transport: None,
        },
        Some(&journal),
    )
    .await
    .unwrap_err();

    assert_eq!(error.code(), "edit_activation_before_image_unreadable");
}

#[tokio::test]
async fn a_refused_activation_is_recorded_as_failed_with_its_before_image() {
    let server = MockServer::start().await;
    // The inactive version survives the activation, which is how a refusal is
    // detected.
    mount_inactive_sequence(&server, true).await;
    mount_source_read(&server, "inactive", SOURCE).await;
    mount_csrf_session(&server).await;
    mount_checkrun(&server, "<checkMessageList/>").await;
    mount_activation(
        &server,
        ResponseTemplate::new(200).set_body_string("<activationResult/>"),
    )
    .await;
    Mock::given(method("GET"))
        .and(path(SOURCE_URI))
        .and(query_param("version", "active"))
        .respond_with(ResponseTemplate::new(200).set_body_string(PREVIOUS_ACTIVE))
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let journal = journal(&dir);

    let mut client = SapClient::new(&profile(server.uri()), "password".to_owned()).unwrap();
    activate_adt_source(
        &mut client,
        &EditPolicy::namespaces_only(&["Z*"]),
        &activation_request(None),
        Some(&journal),
    )
    .await
    .unwrap_err();

    let entry = journal
        .entries()
        .latest_for(OBJECT_URI)
        .unwrap()
        .expect("an entry was written");

    // Nothing was published, so there is no after-image — but the before-image
    // is still true and the entry is kept rather than deleted.
    assert_eq!(entry.status, EntryStatus::Failed);
    let images = entry
        .activation_images(Stream::Include(ClassInclude::Main))
        .expect("an activation");
    assert_eq!(images.active_after, None);
    assert!(images.active_before.sha256().is_some());
}

#[tokio::test]
async fn without_a_journal_the_extra_active_read_never_happens() {
    let server = MockServer::start().await;
    mount_clean_preflight(&server).await;
    mount_activation(
        &server,
        ResponseTemplate::new(200).set_body_string("<activationResult/>"),
    )
    .await;
    // Exactly one active read: the verification. The before-image read exists
    // only to be recorded, so it must not happen when nothing is journal.
    mount_source_read(&server, "active", SOURCE).await;
    let dir = tempfile::tempdir().unwrap();

    let mut client = SapClient::new(&profile(server.uri()), "password".to_owned()).unwrap();
    activate_adt_source(
        &mut client,
        &EditPolicy::namespaces_only(&["Z*"]),
        &activation_request(None),
        None,
    )
    .await
    .unwrap();

    assert!(!dir.path().join("journal").exists());
    server.verify().await;
}

/// A journal whose directories cannot be written to.
///
/// The blob store is left writable and only the entry directory is sealed, so
/// the failure lands on the *entry* write rather than on storing content —
/// which is what separates the two journal writes this exercises.
#[cfg(unix)]
fn unwritable_journal(dir: &tempfile::TempDir) -> Journal {
    use std::os::unix::fs::PermissionsExt as _;

    let entries = dir.path().join("journal/qas");
    std::fs::create_dir_all(&entries).unwrap();
    std::fs::set_permissions(&entries, std::fs::Permissions::from_mode(0o500)).unwrap();
    Journal::with_roots(
        dir.path().join("blobs"),
        entries,
        EntrySystem {
            base_url: "https://sap.example:8001".to_owned(),
            profile: "dev".to_owned(),
            client: "100".to_owned(),
            user: "developer".to_owned(),
        },
    )
}

#[tokio::test]
#[cfg(unix)]
async fn a_journal_that_cannot_be_written_blocks_the_activation_before_sap_sees_it() {
    // Write 1, before the mutation. Nothing has happened yet, so refusing costs
    // a retry and no work — and an activation with no before-image has no
    // recovery at all.
    let server = MockServer::start().await;
    // Probed once only: the journal blocks before the activation, so the
    // post-activation probe never happens.
    Mock::given(method("GET"))
        .and(path("/sap/bc/adt/activation/inactiveobjects"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(format!("<objects><object uri=\"{OBJECT_URI}\"/></objects>")),
        )
        .expect(1)
        .mount(&server)
        .await;
    mount_source_read(&server, "inactive", SOURCE).await;
    mount_csrf_session(&server).await;
    mount_checkrun(&server, "<checkMessageList/>").await;
    Mock::given(method("GET"))
        .and(path(SOURCE_URI))
        .and(query_param("version", "active"))
        .respond_with(ResponseTemplate::new(200).set_body_string(PREVIOUS_ACTIVE))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/sap/bc/adt/activation"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let journal = unwritable_journal(&dir);

    let mut client = SapClient::new(&profile(server.uri()), "password".to_owned()).unwrap();
    let error = activate_adt_source(
        &mut client,
        &EditPolicy::namespaces_only(&["Z*"]),
        &activation_request(None),
        Some(&journal),
    )
    .await
    .unwrap_err();

    assert_eq!(error.code(), "journal_write_error");
    server.verify().await;
}

/// Seals a directory as a side effect of answering, then responds.
///
/// The activation POST is the one point that runs after the journal's first
/// write and before its resolution, which makes it the seam this needs — and a
/// deterministic one, unlike racing a background thread against the write.
#[cfg(unix)]
struct SealOnRequest {
    directory: std::path::PathBuf,
    response: ResponseTemplate,
}

#[cfg(unix)]
impl Respond for SealOnRequest {
    fn respond(&self, _request: &Request) -> ResponseTemplate {
        use std::os::unix::fs::PermissionsExt as _;

        for object in std::fs::read_dir(&self.directory).into_iter().flatten() {
            let path = object.expect("an object directory").path();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o500))
                .expect("seal the object directory");
        }
        self.response.clone()
    }
}

#[tokio::test]
#[cfg(unix)]
async fn an_activation_that_landed_is_reported_as_success_even_if_its_entry_cannot_be_resolved() {
    use std::os::unix::fs::PermissionsExt as _;

    // Write 2, after the mutation. The activation is done and SAP will not undo
    // it, so reporting failure would state something untrue about the object
    // and invite a retry that cannot succeed.
    let server = MockServer::start().await;
    mount_clean_preflight(&server).await;
    mount_active_reads_before_and_after(&server).await;
    let dir = tempfile::tempdir().unwrap();
    let journal = journal(&dir);
    let entries = journal.entries().root().to_path_buf();
    Mock::given(method("POST"))
        .and(path("/sap/bc/adt/activation"))
        .respond_with(SealOnRequest {
            directory: entries.clone(),
            response: ResponseTemplate::new(200).set_body_string("<activationResult/>"),
        })
        .expect(1)
        .mount(&server)
        .await;

    let mut client = SapClient::new(&profile(server.uri()), "password".to_owned()).unwrap();
    let result = activate_adt_source(
        &mut client,
        &EditPolicy::namespaces_only(&["Z*"]),
        &activation_request(None),
        Some(&journal),
    )
    .await
    .expect("the activation landed, so it must be reported as success");

    // The object is activated. Saying otherwise would be false, and the entry
    // still holds the before-image, so it is named rather than hidden.
    assert!(
        result.journal_entry_incomplete.is_some(),
        "a stuck entry must be named"
    );

    for object in std::fs::read_dir(&entries).unwrap() {
        let path = object.unwrap().path();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    // Degraded but not useless: the before-image survived at `pending`.
    let entry = journal.entries().list().unwrap().pop().expect("an entry");
    assert_eq!(entry.status, EntryStatus::Pending);
    assert_eq!(
        journal
            .blobs()
            .read(
                entry
                    .activation_images(Stream::Include(ClassInclude::Main))
                    .unwrap()
                    .active_before
                    .sha256()
                    .unwrap(),
            )
            .unwrap(),
        PREVIOUS_ACTIVE
    );
    server.verify().await;
}

#[tokio::test]
#[cfg(unix)]
async fn a_refused_activation_reports_the_sap_cause_not_the_journal_failure() {
    // The rule this codebase states twice elsewhere: a cleanup failure must not
    // replace the failure that caused it. Here the activation was refused *and*
    // the entry could not be resolved, and the caller needs to be told why SAP
    // said no — not that a local file could not be written.
    let server = MockServer::start().await;
    mount_inactive_sequence(&server, true).await;
    mount_source_read(&server, "inactive", SOURCE).await;
    mount_csrf_session(&server).await;
    mount_checkrun(&server, "<checkMessageList/>").await;
    Mock::given(method("GET"))
        .and(path(SOURCE_URI))
        .and(query_param("version", "active"))
        .respond_with(ResponseTemplate::new(200).set_body_string(PREVIOUS_ACTIVE))
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let journal = journal(&dir);
    Mock::given(method("POST"))
        .and(path("/sap/bc/adt/activation"))
        .respond_with(SealOnRequest {
            directory: journal.entries().root().to_path_buf(),
            response: ResponseTemplate::new(200).set_body_string("<activationResult/>"),
        })
        .expect(1)
        .mount(&server)
        .await;

    let mut client = SapClient::new(&profile(server.uri()), "password".to_owned()).unwrap();
    let error = activate_adt_source(
        &mut client,
        &EditPolicy::namespaces_only(&["Z*"]),
        &activation_request(None),
        Some(&journal),
    )
    .await
    .unwrap_err();

    assert_eq!(error.code(), "edit_activation_refused");
    server.verify().await;
}

const LOCAL_TYPES_URI: &str = "/sap/bc/adt/oo/classes/zcl_sample/includes/implementations";
const LOCAL_TYPES_BEFORE: &str = "CLASS lhc_sample DEFINITION.\nENDCLASS.\n";
const LOCAL_TYPES_STAGED: &str = "CLASS lhc_sample DEFINITION.\n\" staged\nENDCLASS.\n";

/// The activation publishes what the caller's worklist holds, and a class's
/// worklist names each staged include. Recording only `main` here is the
/// silent partial undo this whole shape exists to prevent.
#[tokio::test]
async fn a_class_activation_records_the_include_it_publishes() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/sap/bc/adt/activation/inactiveobjects"))
        .respond_with(ResponseTemplate::new(200).set_body_string(format!(
            "<objects><object uri=\"{OBJECT_URI}\"/><object uri=\"{LOCAL_TYPES_URI}\"/></objects>"
        )))
        .up_to_n_times(1)
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/sap/bc/adt/activation/inactiveobjects"))
        .respond_with(ResponseTemplate::new(200).set_body_string("<objects/>"))
        .mount(&server)
        .await;
    mount_source_read(&server, "inactive", SOURCE).await;
    mount_csrf_session(&server).await;
    mount_checkrun(&server, "<checkMessageList/>").await;
    mount_activation(
        &server,
        ResponseTemplate::new(200).set_body_string("<activationResult/>"),
    )
    .await;
    mount_active_reads_before_and_after(&server).await;
    Mock::given(method("GET"))
        .and(path(LOCAL_TYPES_URI))
        .and(query_param("version", "active"))
        .respond_with(ResponseTemplate::new(200).set_body_string(LOCAL_TYPES_BEFORE))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(LOCAL_TYPES_URI))
        .and(query_param("version", "active"))
        .respond_with(ResponseTemplate::new(200).set_body_string(LOCAL_TYPES_STAGED))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(LOCAL_TYPES_URI))
        .and(query_param("version", "inactive"))
        .respond_with(ResponseTemplate::new(200).set_body_string(LOCAL_TYPES_STAGED))
        .expect(1)
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let journal = journal(&dir);

    let mut client = SapClient::new(&profile(server.uri()), "password".to_owned()).unwrap();
    activate_adt_source(
        &mut client,
        &EditPolicy::namespaces_only(&["Z*"]),
        &activation_request(None),
        Some(&journal),
    )
    .await
    .unwrap();

    let entry = journal.entries().latest_for(OBJECT_URI).unwrap().unwrap();
    let read = |reference: &fractal::journal::entry::ContentRef| {
        journal.blobs().read(reference.sha256().unwrap()).unwrap()
    };

    let local = entry
        .activation_images(Stream::Include(ClassInclude::Implementations))
        .unwrap();
    assert_eq!(read(&local.active_before), LOCAL_TYPES_BEFORE);
    assert_eq!(
        read(local.inactive_before.as_ref().unwrap()),
        LOCAL_TYPES_STAGED
    );
    assert_eq!(
        read(local.active_after.as_ref().unwrap()),
        LOCAL_TYPES_STAGED
    );

    // An include the class does not have is recorded as absent on both sides,
    // and one it has but nobody staged has no pending work recorded.
    let tests = entry
        .activation_images(Stream::Include(ClassInclude::Testclasses))
        .unwrap();
    assert_eq!(
        tests.active_before,
        fractal::journal::entry::ContentRef::Absent
    );
    assert_eq!(
        tests.active_after,
        Some(fractal::journal::entry::ContentRef::Absent)
    );
    let main = entry
        .activation_images(Stream::Include(ClassInclude::Main))
        .unwrap();
    assert_eq!(main.inactive_before, None);
    server.verify().await;
}

/// Recording an include as absent because SAP failed to answer would let an
/// undo write it back empty. A failed read stops the activation instead, before
/// anything is published.
#[tokio::test]
async fn an_include_that_cannot_be_read_stops_a_journalled_activation() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/sap/bc/adt/activation/inactiveobjects"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(format!("<objects><object uri=\"{OBJECT_URI}\"/></objects>")),
        )
        .mount(&server)
        .await;
    mount_source_read(&server, "inactive", SOURCE).await;
    mount_csrf_session(&server).await;
    mount_checkrun(&server, "<checkMessageList/>").await;
    Mock::given(method("GET"))
        .and(path(SOURCE_URI))
        .and(query_param("version", "active"))
        .respond_with(ResponseTemplate::new(200).set_body_string(PREVIOUS_ACTIVE))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(LOCAL_TYPES_URI))
        .and(query_param("version", "active"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/sap/bc/adt/activation"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let journal = journal(&dir);

    let mut client = SapClient::new(&profile(server.uri()), "password".to_owned()).unwrap();
    let error = activate_adt_source(
        &mut client,
        &EditPolicy::namespaces_only(&["Z*"]),
        &activation_request(None),
        Some(&journal),
    )
    .await
    .unwrap_err();

    assert_eq!(error.code(), "edit_activation_before_image_unreadable");
    assert!(journal.entries().list().unwrap().is_empty());
    server.verify().await;
}

const COLLEAGUE_MAIN: &str =
    "CLASS zcl_sample DEFINITION.\n\" colleague's half-done edit\nENDCLASS.\n";

/// The cross-user case: a colleague has `main` staged and the caller has the
/// local types staged. Activation publishes only the caller's include, so
/// `main` stays inactive with the colleague's content. Comparing `main` would
/// report a failure for an activation that worked; reproduced live with two
/// logons before this was changed.
async fn mount_cross_user_activation(server: &MockServer, local_after: &'static str) {
    Mock::given(method("GET"))
        .and(path("/sap/bc/adt/activation/inactiveobjects"))
        .respond_with(ResponseTemplate::new(200).set_body_string(format!(
            "<objects><object uri=\"{OBJECT_URI}\"/><object uri=\"{LOCAL_TYPES_URI}\"/></objects>"
        )))
        .up_to_n_times(1)
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/sap/bc/adt/activation/inactiveobjects"))
        .respond_with(ResponseTemplate::new(200).set_body_string("<objects/>"))
        .mount(server)
        .await;
    // `main`'s inactive layer is the colleague's, and its active is untouched.
    mount_source_read(server, "inactive", COLLEAGUE_MAIN).await;
    Mock::given(method("GET"))
        .and(path(SOURCE_URI))
        .and(query_param("version", "active"))
        .respond_with(ResponseTemplate::new(200).set_body_string(PREVIOUS_ACTIVE))
        .mount(server)
        .await;
    mount_csrf_session(server).await;
    mount_checkrun(server, "<checkMessageList/>").await;
    mount_activation(
        server,
        ResponseTemplate::new(200).set_body_string("<activationResult/>"),
    )
    .await;
    Mock::given(method("GET"))
        .and(path(LOCAL_TYPES_URI))
        .and(query_param("version", "inactive"))
        .respond_with(ResponseTemplate::new(200).set_body_string(LOCAL_TYPES_STAGED))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path(LOCAL_TYPES_URI))
        .and(query_param("version", "active"))
        .respond_with(ResponseTemplate::new(200).set_body_string(local_after))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path(OBJECT_URI))
        .and(query_param("version", "inactive"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<class:abapClass xmlns:class="http://www.sap.com/adt/oo/classes" xmlns:adtcore="http://www.sap.com/adt/core" adtcore:name="ZCL_SAMPLE" adtcore:version="inactive"><class:include class:includeType="implementations" adtcore:version="active" adtcore:changedBy="DEVELOPER"/><class:include class:includeType="main" adtcore:version="inactive" adtcore:changedBy="COLLEAGUE"/></class:abapClass>"#,
        ))
        .mount(server)
        .await;
}

#[tokio::test]
async fn a_colleagues_staged_main_does_not_fail_the_callers_activation() {
    let server = MockServer::start().await;
    mount_cross_user_activation(&server, LOCAL_TYPES_STAGED).await;

    let mut client = SapClient::new(&profile(server.uri()), "password".to_owned()).unwrap();
    let result = activate_adt_source(
        &mut client,
        &EditPolicy::namespaces_only(&["Z*"]),
        &activation_request(None),
        None,
    )
    .await
    .unwrap();

    let published: Vec<ClassInclude> = result.published.iter().map(|p| p.include).collect();
    assert_eq!(published, vec![ClassInclude::Implementations]);
    let others = result
        .staged_by_others
        .expect("the class document was read");
    assert_eq!(others.len(), 1);
    assert_eq!(others[0].include, ClassInclude::Main);
    assert_eq!(others[0].author.as_deref(), Some("COLLEAGUE"));
}

#[tokio::test]
async fn an_include_that_did_not_publish_what_was_pending_is_a_mismatch() {
    let server = MockServer::start().await;
    mount_cross_user_activation(&server, LOCAL_TYPES_BEFORE).await;

    let mut client = SapClient::new(&profile(server.uri()), "password".to_owned()).unwrap();
    let error = activate_adt_source(
        &mut client,
        &EditPolicy::namespaces_only(&["Z*"]),
        &activation_request(None),
        None,
    )
    .await
    .unwrap_err();

    assert_eq!(error.code(), "edit_activation_verification_mismatch");
    let AdtSourceActivationError::VerificationMismatch { identity, .. } = error else {
        panic!("expected a mismatch");
    };
    assert_eq!(identity.include, Some(ClassInclude::Implementations));
}
