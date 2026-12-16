use crate::adt_edit_mock::{AdtEditSession, SequentialResponses};
use fractal::config::EditPolicy;
use fractal::reportable_error::ReportableError;
use fractal::{
    config::Profile,
    sap::{
        class_include::ClassInclude,
        client::SapClient,
        edit_session::AdtEditSessionError,
        editable_source::{AdtEditTargetValidationError, EditableAdtObjectType},
        source_activation::AdtSourceActivationError,
        source_discard::{
            AdtInactiveSourceDiscardError, AdtInactiveSourceDiscardRequest,
            discard_inactive_adt_source,
        },
    },
    source_change::source_sha256,
};
use wiremock::{
    Mock, MockServer, Request, ResponseTemplate,
    matchers::{body_string, header, method, path, query_param, query_param_is_missing},
};

const SESSION: AdtEditSession = AdtEditSession {
    sap_client: "100",
    csrf_token: "discard-csrf",
    session_cookie: "SAP_SESSIONID=discard-test",
    object_path: "/sap/bc/adt/oo/classes/zcl_sample",
    source_path: "/sap/bc/adt/oo/classes/zcl_sample/source/main",
    lock_handle: "202608241234567890",
};

const OBJECT_URI: &str = "/sap/bc/adt/oo/classes/zcl_sample";
const SOURCE_URI: &str = "/sap/bc/adt/oo/classes/zcl_sample/source/main";
const ACTIVE_SOURCE: &str = "CLASS zcl_sample DEFINITION.\nENDCLASS.\n";
const INACTIVE_SOURCE: &str = "CLASS zcl_sample DEFINITION PUBLIC.\nENDCLASS.\n";

fn profile(base_url: String) -> Profile {
    SESSION.profile(base_url, &["Z*"])
}

fn discard_request(transport: Option<&str>) -> AdtInactiveSourceDiscardRequest {
    AdtInactiveSourceDiscardRequest {
        object_type: EditableAdtObjectType::Class,
        name: "zcl_sample".to_owned(),
        transport: transport.map(str::to_owned),
    }
}

async fn mount_csrf_session(server: &MockServer) {
    SESSION.mount_csrf_session(server).await;
}

async fn mount_lock(server: &MockServer) {
    SESSION.mount_lock(server, None).await;
}

async fn mount_lock_with_transport(server: &MockServer, transport: Option<&str>) {
    SESSION.mount_lock(server, transport).await;
}

async fn mount_unlock(server: &MockServer, response: ResponseTemplate) {
    SESSION.mount_unlock(server, response).await;
}

/// The inactive-object worklist, which must report the object as present
/// before the discard and absent after activation.
async fn mount_inactive_sequence(server: &MockServer, visible_calls: usize, calls: u64) {
    let mut responses: Vec<_> = (0..visible_calls)
        .map(|_| {
            ResponseTemplate::new(200)
                .set_body_string(format!("<objects><object uri=\"{OBJECT_URI}\"/></objects>"))
        })
        .collect();
    responses.push(ResponseTemplate::new(200).set_body_string("<objects/>"));
    Mock::given(method("GET"))
        .and(path("/sap/bc/adt/activation/inactiveobjects"))
        .and(query_param("sap-client", "100"))
        .respond_with(SequentialResponses::new(responses))
        .expect(calls)
        .mount(server)
        .await;
}

/// Both source versions read under the lock, then the re-read that proves the
/// active bytes were restored over the inactive version.
async fn mount_locked_source_reads(server: &MockServer, restored_source: &'static str) {
    SESSION
        .source_read("active")
        .and(header("x-sap-adt-sessiontype", "stateful"))
        .respond_with(ResponseTemplate::new(200).set_body_string(ACTIVE_SOURCE))
        .expect(1)
        .mount(server)
        .await;
    SESSION
        .source_read("inactive")
        .and(header("x-sap-adt-sessiontype", "stateful"))
        .respond_with(SequentialResponses::sources(&[
            INACTIVE_SOURCE,
            restored_source,
        ]))
        .expect(2)
        .mount(server)
        .await;
}

async fn mount_initial_locked_source_reads(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path(SOURCE_URI))
        .and(query_param("version", "active"))
        .and(header("x-sap-adt-sessiontype", "stateful"))
        .respond_with(ResponseTemplate::new(200).set_body_string(ACTIVE_SOURCE))
        .expect(1)
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path(SOURCE_URI))
        .and(query_param("version", "inactive"))
        .and(header("x-sap-adt-sessiontype", "stateful"))
        .respond_with(ResponseTemplate::new(200).set_body_string(INACTIVE_SOURCE))
        .expect(1)
        .mount(server)
        .await;
}

async fn mount_restore_write(server: &MockServer, response: ResponseTemplate) {
    mount_restore_write_with_transport(server, None, response).await;
}

/// The restore PUT. The exact body is this suite's central assertion: discard
/// writes the *active* bytes over the inactive version.
async fn mount_restore_write_with_transport(
    server: &MockServer,
    transport: Option<&str>,
    response: ResponseTemplate,
) {
    SESSION
        .source_write(transport)
        .and(body_string(ACTIVE_SOURCE))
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

async fn mount_activation_precheck(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path(SOURCE_URI))
        .and(query_param("version", "inactive"))
        .and(query_param("sap-client", "100"))
        .respond_with(ResponseTemplate::new(200).set_body_string(ACTIVE_SOURCE))
        .expect(1)
        .mount(server)
        .await;
    Mock::given(method("POST"))
        .and(path("/sap/bc/adt/checkruns"))
        .and(query_param("reporters", "abapCheckRun"))
        .and(query_param("sap-client", "100"))
        .and(header("x-csrf-token", "discard-csrf"))
        .and(header("cookie", "SAP_SESSIONID=discard-test"))
        .and(header(
            "content-type",
            "application/vnd.sap.adt.checkobjects+xml",
        ))
        .and(body_string(checkrun_body()))
        .respond_with(ResponseTemplate::new(200).set_body_string("<checkMessageList/>"))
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
        .and(header("content-type", "application/xml"))
        .and(body_string(activation_body()))
        .respond_with(response)
        .expect(1)
        .mount(server)
        .await;
}

async fn mount_post_activation_read(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path(SOURCE_URI))
        .and(query_param("version", "active"))
        .and(query_param("sap-client", "100"))
        .respond_with(ResponseTemplate::new(200).set_body_string(ACTIVE_SOURCE))
        .expect(1)
        .mount(server)
        .await;
}

async fn mount_successful_discard(server: &MockServer) {
    mount_csrf_session(server).await;
    mount_lock(server).await;
    mount_inactive_sequence(server, 2, 3).await;
    mount_locked_source_reads(server, ACTIVE_SOURCE).await;
    mount_restore_write(server, ResponseTemplate::new(200)).await;
    mount_unlock(server, ResponseTemplate::new(200)).await;
    mount_activation_precheck(server).await;
    mount_activation(
        server,
        ResponseTemplate::new(200)
            .set_body_string(r#"<activationResult activationExecuted="true"/>"#),
    )
    .await;
    mount_post_activation_read(server).await;
}

#[tokio::test]
async fn restores_active_source_under_lock_then_activates_and_verifies_it() {
    let server = MockServer::start().await;
    mount_successful_discard(&server).await;

    let mut client = SapClient::new(&profile(server.uri()), "password".to_owned()).unwrap();
    let result = discard_inactive_adt_source(
        &mut client,
        &EditPolicy::namespaces_only(&["Z*"]),
        &discard_request(None),
    )
    .await
    .unwrap();

    assert_eq!(result.identity.name, "ZCL_SAMPLE");
    // A worklist naming only the class is a discard of `main`.
    let [main] = result.streams.as_slice() else {
        panic!("expected one stream, got {:?}", result.streams);
    };
    assert_eq!(main.include, Some(ClassInclude::Main));
    assert_eq!(main.discarded.sha256, source_sha256(INACTIVE_SOURCE));
    assert_eq!(main.active_before.sha256, source_sha256(ACTIVE_SOURCE));
    assert_eq!(main.restored_inactive.sha256, main.active_before.sha256);
    assert_eq!(main.active_after.sha256, main.active_before.sha256);
    assert!(result.activation_response_parsed);
    assert_eq!(result.sap_reported_activation_executed, Some(true));

    let requests = server.received_requests().await.unwrap();
    let lock = request_position(&requests, OBJECT_URI, "_action", "LOCK");
    let write = requests
        .iter()
        .position(|request| request.method.as_str() == "PUT")
        .unwrap();
    let unlock = request_position(&requests, OBJECT_URI, "_action", "UNLOCK");
    let activation = request_position(&requests, "/sap/bc/adt/activation", "method", "activate");
    assert!(lock < write);
    assert!(write < unlock);
    assert!(unlock < activation);
    server.verify().await;
}

#[tokio::test]
async fn no_inactive_version_is_detected_after_lock_and_still_unlocks() {
    let server = MockServer::start().await;
    mount_csrf_session(&server).await;
    mount_lock(&server).await;
    mount_inactive_sequence(&server, 0, 1).await;
    mount_unlock(&server, ResponseTemplate::new(200)).await;

    let mut client = SapClient::new(&profile(server.uri()), "password".to_owned()).unwrap();
    let error = discard_inactive_adt_source(
        &mut client,
        &EditPolicy::namespaces_only(&["Z*"]),
        &discard_request(None),
    )
    .await
    .unwrap_err();

    assert!(matches!(
        error,
        AdtInactiveSourceDiscardError::NoInactiveVersion { .. }
    ));
    let requests = server.received_requests().await.unwrap();
    assert!(
        request_position(&requests, OBJECT_URI, "_action", "LOCK")
            < request_position(&requests, OBJECT_URI, "_action", "UNLOCK")
    );
    server.verify().await;
}

#[tokio::test]
async fn uses_transport_for_restore_without_relocking_during_activation() {
    const TRANSPORT: &str = "AB1K900575";
    let server = MockServer::start().await;
    mount_csrf_session(&server).await;
    // The lock is bare; the restore write is what names the transport.
    mount_lock_with_transport(&server, None).await;
    mount_inactive_sequence(&server, 2, 3).await;
    mount_locked_source_reads(&server, ACTIVE_SOURCE).await;
    mount_restore_write_with_transport(&server, Some(TRANSPORT), ResponseTemplate::new(200)).await;
    mount_unlock(&server, ResponseTemplate::new(200)).await;
    mount_activation_precheck(&server).await;
    mount_activation(
        &server,
        ResponseTemplate::new(200)
            .set_body_string(r#"<activationResult activationExecuted="true"/>"#),
    )
    .await;
    mount_post_activation_read(&server).await;

    let mut client = SapClient::new(&profile(server.uri()), "password".to_owned()).unwrap();
    let result = discard_inactive_adt_source(
        &mut client,
        &EditPolicy::namespaces_only(&["Z*"]),
        &discard_request(Some(TRANSPORT)),
    )
    .await
    .unwrap();

    assert_eq!(result.transport.as_deref(), Some(TRANSPORT));
    let requests = server.received_requests().await.unwrap();
    assert_eq!(
        requests
            .iter()
            .filter(|request| {
                request.url.path() == OBJECT_URI
                    && request
                        .url
                        .query_pairs()
                        .any(|(key, value)| key == "_action" && value == "LOCK")
            })
            .count(),
        1
    );
    server.verify().await;
}

#[tokio::test]
async fn restore_write_failure_wins_but_unlock_is_still_attempted() {
    let server = MockServer::start().await;
    mount_csrf_session(&server).await;
    mount_lock(&server).await;
    mount_inactive_sequence(&server, 1, 1).await;
    mount_initial_locked_source_reads(&server).await;
    mount_restore_write(
        &server,
        ResponseTemplate::new(409)
            .set_body_string("<error><message>Source is busy</message></error>"),
    )
    .await;
    mount_unlock(&server, ResponseTemplate::new(500)).await;

    let mut client = SapClient::new(&profile(server.uri()), "password".to_owned()).unwrap();
    let error = discard_inactive_adt_source(
        &mut client,
        &EditPolicy::namespaces_only(&["Z*"]),
        &discard_request(None),
    )
    .await
    .unwrap_err();

    // Both the write and the unlock failed here. The write failure stays the
    // reported cause — same code, same message — and the abandoned lock is
    // carried alongside it rather than being dropped.
    assert!(matches!(
        &error,
        AdtInactiveSourceDiscardError::AbandonedLock(primary)
            if matches!(
                **primary,
                AdtInactiveSourceDiscardError::Session(AdtEditSessionError::SourceWriteFailed { .. })
            )
    ));
    assert_eq!(error.code(), "edit_discard_restore_write_failed");
    assert!(error.to_string().contains("Source is busy"));
    assert!(error.hint().unwrap().contains("still locked"));
    server.verify().await;
}

#[tokio::test]
async fn normalization_mismatch_stops_before_unlock_and_activation() {
    const NORMALIZED_SOURCE: &str = "CLASS zcl_sample DEFINITION PUBLIC.\nENDCLASS.\n";
    let server = MockServer::start().await;
    mount_csrf_session(&server).await;
    mount_lock(&server).await;
    mount_inactive_sequence(&server, 1, 1).await;
    mount_locked_source_reads(&server, NORMALIZED_SOURCE).await;
    mount_restore_write(&server, ResponseTemplate::new(200)).await;
    mount_unlock(&server, ResponseTemplate::new(200)).await;

    let mut client = SapClient::new(&profile(server.uri()), "password".to_owned()).unwrap();
    let error = discard_inactive_adt_source(
        &mut client,
        &EditPolicy::namespaces_only(&["Z*"]),
        &discard_request(None),
    )
    .await
    .unwrap_err();

    assert!(matches!(
        error,
        AdtInactiveSourceDiscardError::RestoreVerificationMismatch { .. }
    ));
    assert!(
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .all(|request| {
                !(request.url.path() == "/sap/bc/adt/activation"
                    && request
                        .url
                        .query()
                        .is_some_and(|query| query.contains("method=activate")))
            })
    );
    server.verify().await;
}

#[tokio::test]
async fn activation_failure_is_reported_as_an_incomplete_restored_discard() {
    let server = MockServer::start().await;
    mount_csrf_session(&server).await;
    mount_lock(&server).await;
    mount_inactive_sequence(&server, 2, 2).await;
    mount_locked_source_reads(&server, ACTIVE_SOURCE).await;
    mount_restore_write(&server, ResponseTemplate::new(200)).await;
    mount_unlock(&server, ResponseTemplate::new(200)).await;
    mount_activation_precheck(&server).await;
    mount_activation(
        &server,
        ResponseTemplate::new(409).set_body_string("<error>Activation refused</error>"),
    )
    .await;

    let mut client = SapClient::new(&profile(server.uri()), "password".to_owned()).unwrap();
    let error = discard_inactive_adt_source(
        &mut client,
        &EditPolicy::namespaces_only(&["Z*"]),
        &discard_request(None),
    )
    .await
    .unwrap_err();

    assert!(matches!(
        error,
        AdtInactiveSourceDiscardError::RestoredSourceActivation(
            AdtSourceActivationError::ActivationRequest { .. }
        )
    ));
    assert!(error.hint().unwrap().contains("now contains"));
    server.verify().await;
}

#[tokio::test]
async fn validates_transport_and_namespace_before_any_http_request() {
    let server = MockServer::start().await;
    let mut client = SapClient::new(&profile(server.uri()), "password".to_owned()).unwrap();
    let invalid_transport = discard_inactive_adt_source(
        &mut client,
        &EditPolicy::namespaces_only(&["Z*"]),
        &discard_request(Some("not valid!")),
    )
    .await
    .unwrap_err();
    assert!(matches!(
        invalid_transport,
        AdtInactiveSourceDiscardError::Validation(AdtEditTargetValidationError::InvalidTransport(
            _
        ))
    ));

    let namespace = discard_inactive_adt_source(
        &mut client,
        &EditPolicy::namespaces_only(&["Y*"]),
        &discard_request(None),
    )
    .await
    .unwrap_err();
    assert!(matches!(
        namespace,
        AdtInactiveSourceDiscardError::Validation(AdtEditTargetValidationError::Namespace(_))
    ));
    assert!(server.received_requests().await.unwrap().is_empty());
}

fn request_position(requests: &[Request], request_path: &str, key: &str, value: &str) -> usize {
    requests
        .iter()
        .position(|request| {
            request.url.path() == request_path
                && request
                    .url
                    .query_pairs()
                    .any(|(candidate_key, candidate_value)| {
                        candidate_key == key && candidate_value == value
                    })
        })
        .unwrap()
}

const LOCAL_TYPES_URI: &str = "/sap/bc/adt/oo/classes/zcl_sample/includes/implementations";
const LOCAL_ACTIVE: &str = "CLASS lhc_sample DEFINITION.\nENDCLASS.\n";
const LOCAL_STAGED: &str = "CLASS lhc_sample DEFINITION.\n\" half done\nENDCLASS.\n";

/// The activation at the end of a discard publishes the caller's whole
/// worklist. Restoring only `main` would publish a staged include rather than
/// discard it, and the check on `main` would still call it a success.
#[tokio::test]
async fn discarding_a_class_restores_the_include_the_caller_staged() {
    let server = MockServer::start().await;
    mount_csrf_session(&server).await;
    mount_lock(&server).await;
    mount_unlock(&server, ResponseTemplate::new(200)).await;
    let listed = format!(
        "<objects><object uri=\"{OBJECT_URI}\"/><object uri=\"{LOCAL_TYPES_URI}\"/></objects>"
    );
    Mock::given(method("GET"))
        .and(path("/sap/bc/adt/activation/inactiveobjects"))
        .respond_with(SequentialResponses::new(vec![
            ResponseTemplate::new(200).set_body_string(listed.clone()),
            ResponseTemplate::new(200).set_body_string(listed),
            ResponseTemplate::new(200).set_body_string("<objects/>"),
        ]))
        .expect(3)
        .mount(&server)
        .await;
    // `main` is not staged, so it is never written.
    SESSION
        .source_write(None)
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path(LOCAL_TYPES_URI))
        .and(query_param("lockHandle", SESSION.lock_handle))
        .and(body_string(LOCAL_ACTIVE))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(LOCAL_TYPES_URI))
        .and(query_param("version", "active"))
        .respond_with(ResponseTemplate::new(200).set_body_string(LOCAL_ACTIVE))
        .mount(&server)
        .await;
    // Under the lock, the restored re-read, and the activation's own read.
    Mock::given(method("GET"))
        .and(path(LOCAL_TYPES_URI))
        .and(query_param("version", "inactive"))
        .respond_with(SequentialResponses::sources(&[
            LOCAL_STAGED,
            LOCAL_ACTIVE,
            LOCAL_ACTIVE,
        ]))
        .expect(3)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(SOURCE_URI))
        .respond_with(ResponseTemplate::new(200).set_body_string(ACTIVE_SOURCE))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/sap/bc/adt/checkruns"))
        .respond_with(ResponseTemplate::new(200).set_body_string("<checkMessageList/>"))
        .mount(&server)
        .await;
    mount_activation(
        &server,
        ResponseTemplate::new(200)
            .set_body_string(r#"<activationResult activationExecuted="true"/>"#),
    )
    .await;

    let mut client = SapClient::new(&profile(server.uri()), "password".to_owned()).unwrap();
    let result = discard_inactive_adt_source(
        &mut client,
        &EditPolicy::namespaces_only(&["Z*"]),
        &discard_request(None),
    )
    .await
    .unwrap();

    let [local] = result.streams.as_slice() else {
        panic!("expected one stream, got {:?}", result.streams);
    };
    assert_eq!(local.include, Some(ClassInclude::Implementations));
    assert_eq!(local.discarded.sha256, source_sha256(LOCAL_STAGED));
    assert_eq!(local.active_after.sha256, source_sha256(LOCAL_ACTIVE));
    server.verify().await;
}

/// Seen live: SAP drops the trailing line break when a class include's
/// generated template is written back. That is not a reason to refuse.
#[tokio::test]
async fn a_dropped_trailing_line_break_is_not_a_restore_mismatch() {
    const ACTIVE_WITH_BREAK: &str = "CLASS zcl_sample DEFINITION.\r\nENDCLASS.\r\n";
    const STORED_WITHOUT: &str = "CLASS zcl_sample DEFINITION.\r\nENDCLASS.";
    let server = MockServer::start().await;
    mount_csrf_session(&server).await;
    mount_lock(&server).await;
    mount_unlock(&server, ResponseTemplate::new(200)).await;
    mount_inactive_sequence(&server, 2, 3).await;
    Mock::given(method("GET"))
        .and(path(SOURCE_URI))
        .and(query_param("version", "active"))
        .and(header("x-sap-adt-sessiontype", "stateful"))
        .respond_with(ResponseTemplate::new(200).set_body_string(ACTIVE_WITH_BREAK))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(SOURCE_URI))
        .and(query_param("version", "inactive"))
        .and(header("x-sap-adt-sessiontype", "stateful"))
        .respond_with(SequentialResponses::sources(&[
            INACTIVE_SOURCE,
            STORED_WITHOUT,
        ]))
        .mount(&server)
        .await;
    SESSION
        .source_write(None)
        .and(body_string(ACTIVE_WITH_BREAK))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    // The activation reads what is pending and, afterwards, what is active:
    // both are the stored form, without the break.
    Mock::given(method("GET"))
        .and(path(SOURCE_URI))
        .respond_with(ResponseTemplate::new(200).set_body_string(STORED_WITHOUT))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/sap/bc/adt/checkruns"))
        .respond_with(ResponseTemplate::new(200).set_body_string("<checkMessageList/>"))
        .mount(&server)
        .await;
    mount_activation(
        &server,
        ResponseTemplate::new(200)
            .set_body_string(r#"<activationResult activationExecuted="true"/>"#),
    )
    .await;

    let mut client = SapClient::new(&profile(server.uri()), "password".to_owned()).unwrap();
    let result = discard_inactive_adt_source(
        &mut client,
        &EditPolicy::namespaces_only(&["Z*"]),
        &discard_request(None),
    )
    .await
    .unwrap();

    assert_eq!(result.streams.len(), 1);
    server.verify().await;
}
