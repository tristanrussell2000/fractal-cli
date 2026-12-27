use crate::adt_edit_mock::{AdtEditSession, SequentialResponses};
use fractal::reportable_error::ReportableError;
use fractal::source_change::PatchChange;
use fractal::{
    config::Profile,
    sap::{
        client::SapClient,
        edit_session::AdtEditSessionError,
        editable_source::{AdtEditTargetValidationError, EditableAdtObjectType},
        source_patch::{
            AdtSourcePatchError, AdtSourcePatchRequest, patch_adt_source_atomically,
            preview_adt_source_patch,
        },
    },
    source_change::{SourceChangePlanError, source_sha256},
};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{body_string, header, method, path, query_param, query_param_is_missing},
};

const SESSION: AdtEditSession = AdtEditSession {
    sap_client: "903",
    csrf_token: "mock-csrf-token",
    session_cookie: "SAP_SESSIONID=edit-test",
    object_path: "/sap/bc/adt/programs/programs/zsample",
    source_path: "/sap/bc/adt/programs/programs/zsample/source/main",
    lock_handle: "202608211234567890",
};

const OBJECT_PATH: &str = "/sap/bc/adt/programs/programs/zsample";
const SOURCE_PATH: &str = "/sap/bc/adt/programs/programs/zsample/source/main";
const LOCK_HANDLE: &str = "202608211234567890";
const ORIGINAL_SOURCE: &str = "REPORT zsample.\nWRITE 'before'.\n";
const PROPOSED_SOURCE: &str = "REPORT zsample.\nWRITE 'after'.\n";

fn profile(base_url: String) -> Profile {
    SESSION.profile(base_url, &["Z*", "/ACME/*"])
}

fn patch_request() -> AdtSourcePatchRequest {
    AdtSourcePatchRequest {
        object_type: EditableAdtObjectType::Program,
        name: "zsample".to_owned(),
        changes: vec![PatchChange {
            find: "'before'".to_owned(),
            replace: "'after'".to_owned(),
        }],
        expected_sha256: None,
        transport: None,
        staged_edits: fractal::sap::staged_work::StagedEditPolicy::Overwrite,
        include: None,
    }
}

async fn mount_csrf_session(server: &MockServer) {
    SESSION.mount_csrf_session(server).await;
}

async fn mount_successful_lock(server: &MockServer) {
    SESSION.mount_lock(server, None).await;
}

async fn mount_unlock(server: &MockServer, status: u16) {
    SESSION
        .mount_unlock(
            server,
            ResponseTemplate::new(status)
                .set_body_string("<error><message>mock unlock response</message></error>"),
        )
        .await;
}

/// The patched-source PUT under a transport. The exact body is this suite's
/// central assertion: SAP receives the planned source, not the original.
async fn mount_successful_transport_put(server: &MockServer, transport: &'static str) {
    SESSION
        .source_write(Some(transport))
        .and(body_string(PROPOSED_SOURCE))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(server)
        .await;
}

async fn mount_source_read(server: &MockServer, source: &'static str) {
    SESSION
        .source_read("inactive")
        .respond_with(ResponseTemplate::new(200).set_body_bytes(source.as_bytes()))
        .expect(1)
        .mount(server)
        .await;
}

#[tokio::test]
async fn patches_under_lock_and_reports_the_source_sap_actually_stored() {
    let server = MockServer::start().await;
    let normalized_source = "REPORT zsample.\nWRITE 'after'.";
    mount_csrf_session(&server).await;
    mount_successful_lock(&server).await;
    Mock::given(method("GET"))
        .and(path(SOURCE_PATH))
        .and(query_param("version", "inactive"))
        .respond_with(SequentialResponses::sources(&[
            ORIGINAL_SOURCE,
            normalized_source,
        ]))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path(SOURCE_PATH))
        .and(query_param("lockHandle", LOCK_HANDLE))
        .and(header("x-csrf-token", "mock-csrf-token"))
        .and(header("cookie", "SAP_SESSIONID=edit-test"))
        .and(header("x-sap-adt-sessiontype", "stateful"))
        .and(header("content-type", "text/plain; charset=utf-8"))
        .and(body_string(PROPOSED_SOURCE))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    mount_unlock(&server, 200).await;

    let profile = profile(server.uri());
    let mut client = SapClient::new(&profile, "password".to_owned()).unwrap();
    let result = patch_adt_source_atomically(&mut client, &profile.edit_policy(), &patch_request())
        .await
        .unwrap();

    assert_eq!(result.identity.name, "ZSAMPLE");
    assert_eq!(result.original.sha256, source_sha256(ORIGINAL_SOURCE));
    assert_eq!(result.proposed.sha256, source_sha256(PROPOSED_SOURCE));
    assert_eq!(result.stored.sha256, source_sha256(normalized_source));
    assert_eq!(result.original.bytes, ORIGINAL_SOURCE.len());
    assert_eq!(result.proposed.bytes, PROPOSED_SOURCE.len());
    assert_eq!(result.stored.bytes, normalized_source.len());
    assert_eq!(result.replacements, 1);
    assert_eq!(result.stored.source, normalized_source);

    let requests = server.received_requests().await.unwrap();
    let workflow = requests
        .iter()
        .map(|request| {
            let action = request
                .url
                .query_pairs()
                .find(|(name, _)| name == "_action")
                .map(|(_, value)| value.into_owned());
            (request.method.as_str().to_owned(), action)
        })
        .collect::<Vec<_>>();
    assert_eq!(
        workflow,
        [
            ("GET".to_owned(), None),
            ("POST".to_owned(), Some("LOCK".to_owned())),
            ("GET".to_owned(), None),
            ("PUT".to_owned(), None),
            ("POST".to_owned(), Some("UNLOCK".to_owned())),
            ("GET".to_owned(), None),
        ]
    );
    let source_reads = requests
        .iter()
        .filter(|request| request.url.path() == SOURCE_PATH && request.method.as_str() == "GET")
        .collect::<Vec<_>>();
    assert_eq!(
        source_reads[0]
            .headers
            .get("x-sap-adt-sessiontype")
            .unwrap(),
        "stateful"
    );
    assert!(
        source_reads[1]
            .headers
            .get("x-sap-adt-sessiontype")
            .is_none()
    );
    server.verify().await;
}

#[tokio::test]
async fn previews_a_patch_without_csrf_lock_write_or_unlock_requests() {
    let server = MockServer::start().await;
    mount_source_read(&server, ORIGINAL_SOURCE).await;
    let profile = profile(server.uri());
    let client = SapClient::new(&profile, "password".to_owned()).unwrap();
    let mut request = patch_request();
    request.transport = Some(" ab1k900575 ".to_owned());

    let preview = preview_adt_source_patch(&client, &profile.edit_policy(), &request)
        .await
        .unwrap();

    assert_eq!(preview.identity.name, "ZSAMPLE");
    assert_eq!(preview.original.sha256, source_sha256(ORIGINAL_SOURCE));
    assert_eq!(preview.proposed.sha256, source_sha256(PROPOSED_SOURCE));
    assert_eq!(preview.original.bytes, ORIGINAL_SOURCE.len());
    assert_eq!(preview.proposed.bytes, PROPOSED_SOURCE.len());
    assert_eq!(preview.replacements, 1);
    assert_eq!(preview.proposed.source, PROPOSED_SOURCE);
    assert_eq!(preview.transport.as_deref(), Some("AB1K900575"));
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method.as_str(), "GET");
    assert_eq!(requests[0].url.path(), SOURCE_PATH);
    assert!(requests[0].headers.get("x-csrf-token").is_none());
    server.verify().await;
}

#[tokio::test]
async fn the_lock_never_names_the_transport_but_the_write_always_does() {
    let server = MockServer::start().await;
    mount_csrf_session(&server).await;
    // Bare, and the mock asserts the absence: naming a transport here makes
    // SAP check the whole object's task membership and refuse a class whose
    // components sit in several tasks.
    mount_successful_lock(&server).await;
    Mock::given(method("GET"))
        .and(path(SOURCE_PATH))
        .and(query_param("version", "inactive"))
        .respond_with(SequentialResponses::sources(&[
            ORIGINAL_SOURCE,
            PROPOSED_SOURCE,
        ]))
        .expect(2)
        .mount(&server)
        .await;
    mount_successful_transport_put(&server, "AB1K900575").await;
    mount_unlock(&server, 200).await;
    let mut request = patch_request();
    request.transport = Some("ab1k900575".to_owned());

    let profile = profile(server.uri());
    let mut client = SapClient::new(&profile, "password".to_owned()).unwrap();
    let result = patch_adt_source_atomically(&mut client, &profile.edit_policy(), &request)
        .await
        .unwrap();

    assert_eq!(result.transport.as_deref(), Some("AB1K900575"));
    server.verify().await;
}

#[tokio::test]
async fn a_conflict_with_another_request_is_reported_from_the_write() {
    let server = MockServer::start().await;
    mount_csrf_session(&server).await;
    mount_successful_lock(&server).await;
    // One read only: the write fails, so there is nothing to verify after it.
    Mock::given(method("GET"))
        .and(path(SOURCE_PATH))
        .and(query_param("version", "inactive"))
        .respond_with(SequentialResponses::sources(&[ORIGINAL_SOURCE]))
        .expect(1)
        .mount(&server)
        .await;
    // SAP enforces transport membership on the write instead, and the hint
    // that used to come from the lock still fires here.
    Mock::given(method("PUT"))
        .and(path(SOURCE_PATH))
        .and(query_param("corrNr", "AB1K900575"))
        .respond_with(ResponseTemplate::new(409).set_body_string(
            "<error><message>Object is already locked in request AB1K900999 of user OTHER</message></error>",
        ))
        .expect(1)
        .mount(&server)
        .await;
    mount_unlock(&server, 200).await;
    let mut request = patch_request();
    request.transport = Some("AB1K900575".to_owned());

    let profile = profile(server.uri());
    let mut client = SapClient::new(&profile, "password".to_owned()).unwrap();
    let error = patch_adt_source_atomically(&mut client, &profile.edit_policy(), &request)
        .await
        .unwrap_err();

    assert!(matches!(
        error,
        AdtSourcePatchError::Session(AdtEditSessionError::SourceWriteFailed { .. })
    ));
    let hint = error.hint().unwrap();
    assert!(hint.contains("AB1K900999"), "{hint}");
    assert!(hint.contains("AB1K900575"), "{hint}");
    server.verify().await;
}

#[tokio::test]
async fn rejects_an_invalid_transport_before_any_http_request() {
    let profile = profile("http://127.0.0.1:1".to_owned());
    let mut client = SapClient::new(&profile, "password".to_owned()).unwrap();
    let mut request = patch_request();
    request.transport = Some("AB1 K900575".to_owned());

    let error = patch_adt_source_atomically(&mut client, &profile.edit_policy(), &request)
        .await
        .unwrap_err();

    assert!(matches!(
        error,
        AdtSourcePatchError::Validation(AdtEditTargetValidationError::InvalidTransport(_))
    ));
    assert_eq!(error.code(), "invalid_transport_request");
}

#[tokio::test]
async fn suggests_the_request_named_by_sap_when_transport_was_omitted() {
    let server = MockServer::start().await;
    mount_csrf_session(&server).await;
    mount_successful_lock(&server).await;
    mount_source_read(&server, ORIGINAL_SOURCE).await;
    Mock::given(method("PUT"))
        .and(path(SOURCE_PATH))
        .and(query_param("lockHandle", LOCK_HANDLE))
        .and(query_param_is_missing("corrNr"))
        .respond_with(ResponseTemplate::new(409).set_body_string(
            "<error><message>Object LIMU METH ZSAMPLE is already locked in request AB1K900575 of user DEVELOPER</message></error>",
        ))
        .expect(1)
        .mount(&server)
        .await;
    mount_unlock(&server, 200).await;

    let profile = profile(server.uri());
    let mut client = SapClient::new(&profile, "password".to_owned()).unwrap();
    let error = patch_adt_source_atomically(&mut client, &profile.edit_policy(), &patch_request())
        .await
        .unwrap_err();

    assert!(matches!(
        error,
        AdtSourcePatchError::Session(AdtEditSessionError::SourceWriteFailed { .. })
    ));
    // The unlock succeeded here, so no lock was abandoned.
    assert!(!error.hint().unwrap().contains("still locked"));
    assert!(error.hint().unwrap().contains("--transport AB1K900575"));
    server.verify().await;
}

#[tokio::test]
async fn rejects_an_object_outside_customer_namespaces_before_locking() {
    let profile = profile("http://127.0.0.1:1".to_owned());
    let mut client = SapClient::new(&profile, "password".to_owned()).unwrap();
    let mut request = patch_request();
    request.name = "SAP_STANDARD".to_owned();

    let error = patch_adt_source_atomically(&mut client, &profile.edit_policy(), &request)
        .await
        .unwrap_err();

    assert!(matches!(
        error,
        AdtSourcePatchError::Validation(AdtEditTargetValidationError::Namespace(_))
    ));
    assert_eq!(error.code(), "object_outside_customer_namespaces");
}

#[tokio::test]
async fn reports_lock_contention_without_reading_or_unlocking() {
    let server = MockServer::start().await;
    mount_csrf_session(&server).await;
    Mock::given(method("POST"))
        .and(path(OBJECT_PATH))
        .and(query_param("_action", "LOCK"))
        .respond_with(
            ResponseTemplate::new(409).set_body_string(
                "<error><message>Object is locked by another user</message></error>",
            ),
        )
        .expect(1)
        .up_to_n_times(1)
        .mount(&server)
        .await;

    let profile = profile(server.uri());
    let mut client = SapClient::new(&profile, "password".to_owned()).unwrap();
    let error = patch_adt_source_atomically(&mut client, &profile.edit_policy(), &patch_request())
        .await
        .unwrap_err();

    assert!(matches!(
        error,
        AdtSourcePatchError::Session(AdtEditSessionError::LockFailed { .. })
    ));
    assert_eq!(error.code(), "edit_lock_failed");
    assert!(error.to_string().contains("locked by another user"));
    server.verify().await;
}

#[tokio::test]
async fn rejects_a_successful_lock_response_that_contains_no_handle() {
    let server = MockServer::start().await;
    mount_csrf_session(&server).await;
    Mock::given(method("POST"))
        .and(path(OBJECT_PATH))
        .and(query_param("_action", "LOCK"))
        .respond_with(ResponseTemplate::new(200).set_body_string("<lockResult/>"))
        .expect(1)
        .up_to_n_times(1)
        .mount(&server)
        .await;

    let profile = profile(server.uri());
    let mut client = SapClient::new(&profile, "password".to_owned()).unwrap();
    let error = patch_adt_source_atomically(&mut client, &profile.edit_policy(), &patch_request())
        .await
        .unwrap_err();

    assert!(matches!(
        error,
        AdtSourcePatchError::Session(AdtEditSessionError::LockHandleMissing { .. })
    ));
    assert_eq!(error.code(), "edit_lock_response_invalid");
    // SAP may have granted a lock this client has no handle for, so the
    // session that holds it is logged off.
    let requests = server.received_requests().await.unwrap();
    assert!(
        requests
            .iter()
            .any(|request| request.url.path() == "/sap/public/bc/icf/logoff")
    );
    server.verify().await;
}

#[tokio::test]
async fn stale_optional_hash_is_checked_under_lock_and_then_unlocked() {
    let server = MockServer::start().await;
    mount_csrf_session(&server).await;
    mount_successful_lock(&server).await;
    mount_source_read(&server, ORIGINAL_SOURCE).await;
    mount_unlock(&server, 200).await;
    let mut request = patch_request();
    request.expected_sha256 = Some(source_sha256("an older source"));

    let profile = profile(server.uri());
    let mut client = SapClient::new(&profile, "password".to_owned()).unwrap();
    let error = patch_adt_source_atomically(&mut client, &profile.edit_policy(), &request)
        .await
        .unwrap_err();

    assert!(matches!(
        error,
        AdtSourcePatchError::Patch {
            source: SourceChangePlanError::SourceHashMismatch { .. },
            ..
        }
    ));
    assert_eq!(error.code(), "source_hash_mismatch");
    assert!(
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .all(|request| request.method.as_str() != "PUT")
    );
    server.verify().await;
}

#[tokio::test]
async fn missing_patch_anchor_is_checked_under_lock_and_then_unlocked() {
    let server = MockServer::start().await;
    mount_csrf_session(&server).await;
    mount_successful_lock(&server).await;
    mount_source_read(&server, ORIGINAL_SOURCE).await;
    mount_unlock(&server, 200).await;
    let mut request = patch_request();
    request.changes[0].find = "not present".to_owned();

    let profile = profile(server.uri());
    let mut client = SapClient::new(&profile, "password".to_owned()).unwrap();
    let error = patch_adt_source_atomically(&mut client, &profile.edit_policy(), &request)
        .await
        .unwrap_err();

    assert!(matches!(
        error,
        AdtSourcePatchError::Patch {
            source: SourceChangePlanError::AnchorNotFound,
            ..
        }
    ));
    // The pure planner cannot name the object; the patch workflow can, so the
    // hint must carry a command the caller can run as-is.
    assert!(
        error
            .hint()
            .unwrap()
            .contains("fractal edit read --type PROG --name ZSAMPLE --version inactive"),
        "anchor hint should name a runnable read command: {}",
        error.hint().unwrap_or_default()
    );
    server.verify().await;
}

#[tokio::test]
async fn source_write_error_wins_even_when_cleanup_unlock_also_fails() {
    let server = MockServer::start().await;
    mount_csrf_session(&server).await;
    mount_successful_lock(&server).await;
    mount_source_read(&server, ORIGINAL_SOURCE).await;
    Mock::given(method("PUT"))
        .and(path(SOURCE_PATH))
        .and(query_param("lockHandle", LOCK_HANDLE))
        .respond_with(
            ResponseTemplate::new(500)
                .set_body_string("<error><message>Source syntax rejected</message></error>"),
        )
        .expect(1)
        .mount(&server)
        .await;
    mount_unlock(&server, 500).await;

    let profile = profile(server.uri());
    let mut client = SapClient::new(&profile, "password".to_owned()).unwrap();
    let error = patch_adt_source_atomically(&mut client, &profile.edit_policy(), &patch_request())
        .await
        .unwrap_err();

    // Both the write and the unlock failed. The write failure stays the
    // reported cause; the abandoned lock is carried, not dropped.
    assert!(matches!(
        &error,
        AdtSourcePatchError::AbandonedLock(primary)
            if matches!(
                **primary,
                AdtSourcePatchError::Session(AdtEditSessionError::SourceWriteFailed { .. })
            )
    ));
    assert!(error.hint().unwrap().contains("still locked"));
    assert_eq!(error.code(), "edit_source_write_failed");
    assert!(error.to_string().contains("Source syntax rejected"));
    server.verify().await;
}

#[tokio::test]
async fn a_stuck_lock_after_a_successful_write_is_reported_without_failing_the_write() {
    // The write landed, so this is a success with a caveat rather than a
    // failure. Reporting failure would misstate the outcome and invite a retry,
    // which would then fail on the very lock that is stuck — but the lock still
    // blocks the next edit, so it has to be said.
    let server = MockServer::start().await;
    mount_csrf_session(&server).await;
    mount_successful_lock(&server).await;
    SESSION
        .source_read("inactive")
        .respond_with(ResponseTemplate::new(200).set_body_bytes(ORIGINAL_SOURCE.as_bytes()))
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path(SOURCE_PATH))
        .and(query_param("lockHandle", LOCK_HANDLE))
        .and(body_string(PROPOSED_SOURCE))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    mount_unlock(&server, 500).await;

    let profile = profile(server.uri());
    let mut client = SapClient::new(&profile, "password".to_owned()).unwrap();
    let result = patch_adt_source_atomically(&mut client, &profile.edit_policy(), &patch_request())
        .await
        .expect("the write landed, so this is not a failure");

    assert!(
        result.still_locked,
        "a lock that could not be released must reach the caller"
    );
    server.verify().await;
}

/// A session whose unlock SAP refuses once: the logoff, the new session's
/// handshake, and the check lock that follows are all mounted.
async fn mount_refused_unlock_then_logoff(server: &MockServer, check_lock: ResponseTemplate) {
    mount_csrf_session(server).await;
    mount_successful_lock(server).await;
    SESSION
        .source_read("inactive")
        .respond_with(ResponseTemplate::new(200).set_body_bytes(ORIGINAL_SOURCE.as_bytes()))
        .mount(server)
        .await;
    Mock::given(method("PUT"))
        .and(path(SOURCE_PATH))
        .and(query_param("lockHandle", LOCK_HANDLE))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(server)
        .await;
    SESSION
        .unlock_request()
        .respond_with(ResponseTemplate::new(500))
        .up_to_n_times(1)
        .expect(1)
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/sap/public/bc/icf/logoff"))
        .and(query_param("sap-client", "903"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/sap/bc/adt/core/discovery"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("x-csrf-token", "mock-csrf-token")
                .insert_header("set-cookie", "SAP_SESSIONID=edit-test; Path=/"),
        )
        .expect(1)
        .mount(server)
        .await;
    SESSION
        .lock_request(None)
        .respond_with(check_lock)
        .expect(1)
        .mount(server)
        .await;
}

#[tokio::test]
async fn a_refused_unlock_is_released_by_logging_the_session_off() {
    let server = MockServer::start().await;
    mount_refused_unlock_then_logoff(
        &server,
        ResponseTemplate::new(200).set_body_string(SESSION.lock_result_body()),
    )
    .await;
    SESSION
        .unlock_request()
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;

    let profile = profile(server.uri());
    let mut client = SapClient::new(&profile, "password".to_owned()).unwrap();
    let result = patch_adt_source_atomically(&mut client, &profile.edit_policy(), &patch_request())
        .await
        .unwrap();

    // The new session could take the lock, so the logoff released it.
    assert!(!result.still_locked);
    server.verify().await;
}

#[tokio::test]
async fn a_lock_that_outlives_the_logoff_is_still_reported() {
    let server = MockServer::start().await;
    mount_refused_unlock_then_logoff(
        &server,
        ResponseTemplate::new(403).set_body_string(
            "<error><message>User DEVUSER1 is currently editing ZSAMPLE</message></error>",
        ),
    )
    .await;

    let profile = profile(server.uri());
    let mut client = SapClient::new(&profile, "password".to_owned()).unwrap();
    let result = patch_adt_source_atomically(&mut client, &profile.edit_policy(), &patch_request())
        .await
        .unwrap();

    assert!(result.still_locked);
    server.verify().await;
}

#[tokio::test]
async fn reports_when_a_completed_write_cannot_be_verified() {
    let server = MockServer::start().await;
    mount_csrf_session(&server).await;
    mount_successful_lock(&server).await;
    Mock::given(method("GET"))
        .and(path(SOURCE_PATH))
        .and(query_param("version", "inactive"))
        .respond_with(SequentialResponses::new(vec![
            ResponseTemplate::new(200).set_body_bytes(ORIGINAL_SOURCE.as_bytes()),
            ResponseTemplate::new(500)
                .set_body_string("<error><message>Verification unavailable</message></error>"),
        ]))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path(SOURCE_PATH))
        .and(query_param("lockHandle", LOCK_HANDLE))
        .and(body_string(PROPOSED_SOURCE))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    mount_unlock(&server, 200).await;

    let profile = profile(server.uri());
    let mut client = SapClient::new(&profile, "password".to_owned()).unwrap();
    let error = patch_adt_source_atomically(&mut client, &profile.edit_policy(), &patch_request())
        .await
        .unwrap_err();

    assert!(matches!(
        error,
        AdtSourcePatchError::StoredSourceRead { .. }
    ));
    assert_eq!(error.code(), "edit_source_verification_failed");
    assert!(error.to_string().contains("Verification unavailable"));
    assert!(error.hint().unwrap().contains("write and unlock succeeded"));
    server.verify().await;
}

const CLASS: AdtEditSession = AdtEditSession {
    sap_client: "903",
    csrf_token: "mock-csrf-token",
    session_cookie: "SAP_SESSIONID=edit-test",
    object_path: "/sap/bc/adt/oo/classes/zcl_sample",
    source_path: "/sap/bc/adt/oo/classes/zcl_sample/source/main",
    lock_handle: "202608211234567890",
};
const LOCAL_TYPES_PATH: &str = "/sap/bc/adt/oo/classes/zcl_sample/includes/implementations";

fn class_patch(include: fractal::sap::class_include::ClassInclude) -> AdtSourcePatchRequest {
    AdtSourcePatchRequest {
        object_type: EditableAdtObjectType::Class,
        name: "zcl_sample".to_owned(),
        changes: vec![PatchChange {
            find: "'before'".to_owned(),
            replace: "'after'".to_owned(),
        }],
        expected_sha256: None,
        transport: None,
        staged_edits: fractal::sap::staged_work::StagedEditPolicy::Overwrite,
        include: Some(include),
    }
}

#[tokio::test]
async fn a_patch_to_local_types_reads_and_writes_the_include() {
    let server = MockServer::start().await;
    CLASS.mount_csrf_session(&server).await;
    CLASS.mount_lock(&server, None).await;
    CLASS
        .mount_unlock(&server, ResponseTemplate::new(200))
        .await;
    Mock::given(method("GET"))
        .and(path(LOCAL_TYPES_PATH))
        .and(query_param("version", "inactive"))
        .respond_with(SequentialResponses::sources(&[
            ORIGINAL_SOURCE,
            PROPOSED_SOURCE,
        ]))
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path(LOCAL_TYPES_PATH))
        .and(body_string(PROPOSED_SOURCE))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    CLASS
        .source_write(None)
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;

    let profile = CLASS.profile(server.uri(), &["Z*"]);
    let mut client = SapClient::new(&profile, "password".to_owned()).unwrap();
    let result = patch_adt_source_atomically(
        &mut client,
        &profile.edit_policy(),
        &class_patch(fractal::sap::class_include::ClassInclude::Implementations),
    )
    .await
    .unwrap();

    assert_eq!(result.stored.sha256, source_sha256(PROPOSED_SOURCE));
    server.verify().await;
}

#[tokio::test]
async fn a_missing_anchor_in_an_include_suggests_reading_that_include() {
    let server = MockServer::start().await;
    CLASS.mount_csrf_session(&server).await;
    CLASS.mount_lock(&server, None).await;
    CLASS
        .mount_unlock(&server, ResponseTemplate::new(200))
        .await;
    Mock::given(method("GET"))
        .and(path(LOCAL_TYPES_PATH))
        .and(query_param("version", "inactive"))
        .respond_with(ResponseTemplate::new(200).set_body_string(ORIGINAL_SOURCE))
        .mount(&server)
        .await;

    let profile = CLASS.profile(server.uri(), &["Z*"]);
    let mut client = SapClient::new(&profile, "password".to_owned()).unwrap();
    let mut request = class_patch(fractal::sap::class_include::ClassInclude::Implementations);
    request.changes[0].find = "not present".to_owned();
    let error = patch_adt_source_atomically(&mut client, &profile.edit_policy(), &request)
        .await
        .unwrap_err();

    assert_eq!(error.code(), "patch_anchor_not_found");
    assert_eq!(
        error.suggested_command().as_deref(),
        Some(
            "fractal edit read --type CLAS --name ZCL_SAMPLE --include implementations --version inactive"
        )
    );
    server.verify().await;
}

/// A patch needs something to anchor in, so it never creates an include.
#[tokio::test]
async fn a_patch_to_missing_test_classes_says_the_include_is_missing() {
    let server = MockServer::start().await;
    CLASS.mount_csrf_session(&server).await;
    CLASS.mount_lock(&server, None).await;
    CLASS
        .mount_unlock(&server, ResponseTemplate::new(200))
        .await;
    Mock::given(method("GET"))
        .and(path(
            "/sap/bc/adt/oo/classes/zcl_sample/includes/testclasses",
        ))
        .respond_with(
            ResponseTemplate::new(404)
                .set_body_string("ZCL_SAMPLE=========CCAU does not have any inactive version"),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/sap/bc/adt/oo/classes/zcl_sample/includes"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;

    let profile = CLASS.profile(server.uri(), &["Z*"]);
    let mut client = SapClient::new(&profile, "password".to_owned()).unwrap();
    let error = patch_adt_source_atomically(
        &mut client,
        &profile.edit_policy(),
        &class_patch(fractal::sap::class_include::ClassInclude::Testclasses),
    )
    .await
    .unwrap_err();

    assert_eq!(error.code(), "edit_include_not_found");
    assert!(
        error.message().contains("no testclasses include"),
        "{}",
        error.message()
    );
    server.verify().await;
}

/// ABAP source as SAP serves it: CRLF on every line.
const CRLF_ORIGINAL: &str = "REPORT zsample.\r\nWRITE 'before'.\r\nWRITE 'end'.\r\n";
const CRLF_PROPOSED: &str =
    "REPORT zsample.\r\nWRITE 'before'.\r\nWRITE 'middle'.\r\nWRITE 'end'.\r\n";

#[tokio::test]
async fn a_multi_line_lf_anchor_patches_crlf_source_and_writes_crlf() {
    let server = MockServer::start().await;
    mount_csrf_session(&server).await;
    mount_successful_lock(&server).await;
    Mock::given(method("GET"))
        .and(path(SOURCE_PATH))
        .and(query_param("version", "inactive"))
        .respond_with(SequentialResponses::sources(&[
            CRLF_ORIGINAL,
            CRLF_PROPOSED,
        ]))
        .expect(2)
        .mount(&server)
        .await;
    // The central assertion: SAP receives CRLF throughout, not a source with
    // two LF lines spliced into it.
    Mock::given(method("PUT"))
        .and(path(SOURCE_PATH))
        .and(body_string(CRLF_PROPOSED))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    mount_unlock(&server, 200).await;

    let profile = profile(server.uri());
    let mut client = SapClient::new(&profile, "password".to_owned()).unwrap();
    let request = AdtSourcePatchRequest {
        changes: vec![PatchChange {
            find: "WRITE 'before'.\nWRITE 'end'.".to_owned(),
            replace: "WRITE 'before'.\nWRITE 'middle'.\nWRITE 'end'.".to_owned(),
        }],
        ..patch_request()
    };
    let result = patch_adt_source_atomically(&mut client, &profile.edit_policy(), &request)
        .await
        .unwrap();

    assert_eq!(result.proposed.source, CRLF_PROPOSED.replace("\r\n", "\n"));
    assert_eq!(result.stored, result.proposed);
    server.verify().await;
}

#[tokio::test]
async fn a_patch_over_another_users_staged_edit_is_refused_before_the_lock() {
    // Patching their staged version would make their change the caller's, to
    // be published by the caller's next activation.
    let server = MockServer::start().await;
    SESSION.mount_staged_work(&server, "COLLEAGUE").await;
    SESSION
        .lock_request(None)
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;

    let profile = profile(server.uri());
    let mut client = SapClient::new(&profile, "password".to_owned()).unwrap();
    let request = AdtSourcePatchRequest {
        staged_edits: fractal::sap::staged_work::StagedEditPolicy::Protect("DEVELOPER".to_owned()),
        ..patch_request()
    };
    let error = patch_adt_source_atomically(&mut client, &profile.edit_policy(), &request)
        .await
        .unwrap_err();

    assert_eq!(error.code(), "edit_staged_by_another_user");
    assert!(error.message().contains("COLLEAGUE"), "{}", error.message());
    server.verify().await;
}

fn two_changes(second_find: &str) -> AdtSourcePatchRequest {
    let mut request = patch_request();
    request.changes.push(PatchChange {
        find: second_find.to_owned(),
        replace: "REPORT zsample.\n* two changes\n".to_owned(),
    });
    request
}

#[tokio::test]
async fn several_changes_are_one_locked_write() {
    let combined = "REPORT zsample.\n* two changes\nWRITE 'after'.\n";
    let server = MockServer::start().await;
    mount_csrf_session(&server).await;
    mount_successful_lock(&server).await;
    Mock::given(method("GET"))
        .and(path(SOURCE_PATH))
        .and(query_param("version", "inactive"))
        .respond_with(SequentialResponses::sources(&[ORIGINAL_SOURCE, combined]))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path(SOURCE_PATH))
        .and(body_string(combined))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    mount_unlock(&server, 200).await;

    let profile = profile(server.uri());
    let mut client = SapClient::new(&profile, "password".to_owned()).unwrap();
    let result = patch_adt_source_atomically(
        &mut client,
        &profile.edit_policy(),
        &two_changes("REPORT zsample.\n"),
    )
    .await
    .unwrap();

    assert_eq!(result.replacements, 2);
    assert_eq!(result.stored.source, combined);
    server.verify().await;
}

#[tokio::test]
async fn a_failing_second_change_writes_nothing_and_names_its_pair() {
    let server = MockServer::start().await;
    mount_csrf_session(&server).await;
    mount_successful_lock(&server).await;
    mount_source_read(&server, ORIGINAL_SOURCE).await;
    mount_unlock(&server, 200).await;

    let profile = profile(server.uri());
    let mut client = SapClient::new(&profile, "password".to_owned()).unwrap();
    let error = patch_adt_source_atomically(
        &mut client,
        &profile.edit_policy(),
        &two_changes("not present"),
    )
    .await
    .unwrap_err();

    assert_eq!(error.code(), "patch_anchor_not_found");
    assert!(error.to_string().starts_with("find 2:"), "{error}");
    let hint = error.hint().unwrap();
    assert!(hint.contains("Pair 2"), "{hint}");
    assert!(
        hint.contains("fractal edit read --type PROG --name ZSAMPLE --version inactive"),
        "{hint}"
    );
    assert!(
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .all(|request| request.method.as_str() != "PUT")
    );
    server.verify().await;
}
