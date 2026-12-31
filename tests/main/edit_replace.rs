use crate::adt_edit_mock::{AdtEditSession, SequentialResponses};
use fractal::reportable_error::ReportableError;
use fractal::{
    config::Profile,
    sap::{
        class_include::ClassInclude,
        client::SapClient,
        edit_session::AdtEditSessionError,
        editable_source::{AdtEditTargetValidationError, EditableAdtObjectType},
        source_replace::{
            AdtSourceReplacementError, AdtSourceReplacementRequest, preview_adt_source_replacement,
            replace_adt_source_atomically,
        },
        staged_work::StagedEditPolicy,
    },
    source_change::{SourceChangePlanError, source_sha256},
};
use wiremock::{
    Mock, MockServer, Request, ResponseTemplate,
    matchers::{body_string, header, method, path, query_param},
};

const SESSION: AdtEditSession = AdtEditSession {
    sap_client: "903",
    csrf_token: "replace-csrf",
    session_cookie: "SAP_SESSIONID=replace-test",
    object_path: "/sap/bc/adt/programs/programs/zsample",
    source_path: "/sap/bc/adt/programs/programs/zsample/source/main",
    lock_handle: "202608251234567890",
};

const OBJECT_PATH: &str = "/sap/bc/adt/programs/programs/zsample";
const SOURCE_PATH: &str = "/sap/bc/adt/programs/programs/zsample/source/main";
const ORIGINAL_SOURCE: &str = "REPORT zsample.\nWRITE 'before'.\n";
const REPLACEMENT_SOURCE: &str = "REPORT zsample.\nWRITE 'after'.\n";

fn profile(base_url: String) -> Profile {
    SESSION.profile(base_url, &["Z*"])
}

fn replacement_request() -> AdtSourceReplacementRequest {
    AdtSourceReplacementRequest {
        object_type: EditableAdtObjectType::Program,
        name: "zsample".to_owned(),
        replacement_source: REPLACEMENT_SOURCE.to_owned(),
        expected_sha256: None,
        transport: None,
        staged_edits: StagedEditPolicy::Protect("developer".to_owned()),
        include: None,
        blank_allowed: false,
    }
}

async fn mount_csrf_session(server: &MockServer) {
    SESSION.mount_csrf_session(server).await;
    // Every replacement asks who has work staged here; nobody, unless a test
    // mounts its own answer first.
    SESSION.mount_no_staged_work(server).await;
}

async fn mount_lock(server: &MockServer, transport: Option<&str>) {
    SESSION.mount_lock(server, transport).await;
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

/// The complete-source PUT. The exact body is this suite's central assertion:
/// SAP must receive the replacement source verbatim.
async fn mount_write(server: &MockServer, transport: Option<&str>, response: ResponseTemplate) {
    SESSION
        .source_write(transport)
        .and(body_string(REPLACEMENT_SOURCE))
        .respond_with(response)
        .expect(1)
        .mount(server)
        .await;
}

async fn mount_single_source_read(server: &MockServer, source: &'static str) {
    mount_single_source_response(server, ResponseTemplate::new(200).set_body_string(source)).await;
}

async fn mount_single_source_response(server: &MockServer, response: ResponseTemplate) {
    SESSION
        .source_read("inactive")
        .respond_with(response)
        .expect(1)
        .mount(server)
        .await;
}

/// The locked read followed by the post-write verification read.
async fn mount_source_sequence(server: &MockServer, stored_source: &'static str) {
    SESSION
        .source_read("inactive")
        .respond_with(SequentialResponses::sources(&[
            ORIGINAL_SOURCE,
            stored_source,
        ]))
        .expect(2)
        .mount(server)
        .await;
}

#[tokio::test]
async fn replaces_complete_source_under_lock_and_reports_sap_normalization() {
    const NORMALIZED_SOURCE: &str = "REPORT ZSAMPLE.\nWRITE 'after'.\n";
    let server = MockServer::start().await;
    mount_csrf_session(&server).await;
    mount_lock(&server, None).await;
    mount_source_sequence(&server, NORMALIZED_SOURCE).await;
    mount_write(&server, None, ResponseTemplate::new(200)).await;
    mount_unlock(&server, 200).await;

    let profile = profile(server.uri());
    let mut client = SapClient::new(&profile, "password".to_owned()).unwrap();
    let result =
        replace_adt_source_atomically(&mut client, &profile.edit_policy(), &replacement_request())
            .await
            .unwrap();

    assert_eq!(result.identity.name, "ZSAMPLE");
    assert_eq!(result.original.sha256, source_sha256(ORIGINAL_SOURCE));
    assert_eq!(result.replacement.sha256, source_sha256(REPLACEMENT_SOURCE));
    assert_eq!(result.stored.sha256, source_sha256(NORMALIZED_SOURCE));
    assert_eq!(result.stored.source, NORMALIZED_SOURCE);
    assert!(result.sap_normalized_source);

    let requests = server.received_requests().await.unwrap();
    let lock = request_position(&requests, OBJECT_PATH, "_action", "LOCK");
    let write = requests
        .iter()
        .position(|request| request.method.as_str() == "PUT")
        .unwrap();
    let unlock = request_position(&requests, OBJECT_PATH, "_action", "UNLOCK");
    let source_reads = requests
        .iter()
        .enumerate()
        .filter(|(_, request)| {
            request.url.path() == SOURCE_PATH && request.method.as_str() == "GET"
        })
        .collect::<Vec<_>>();
    assert_eq!(source_reads.len(), 2);
    assert!(lock < source_reads[0].0);
    assert!(source_reads[0].0 < write);
    assert!(write < unlock);
    assert!(unlock < source_reads[1].0);
    assert_eq!(
        source_reads[0]
            .1
            .headers
            .get("x-sap-adt-sessiontype")
            .unwrap(),
        "stateful"
    );
    assert!(
        source_reads[1]
            .1
            .headers
            .get("x-sap-adt-sessiontype")
            .is_none()
    );
    assert!(
        requests
            .iter()
            .all(|request| request.url.path() != "/sap/bc/adt/activation")
    );
    server.verify().await;
}

#[tokio::test]
async fn previews_complete_source_with_one_read_and_no_mutating_requests() {
    let server = MockServer::start().await;
    mount_single_source_read(&server, ORIGINAL_SOURCE).await;
    let profile = profile(server.uri());
    let client = SapClient::new(&profile, "password".to_owned()).unwrap();
    let mut request = replacement_request();
    request.transport = Some(" ab1k900575 ".to_owned());

    let preview = preview_adt_source_replacement(&client, &profile.edit_policy(), &request)
        .await
        .unwrap();

    assert_eq!(preview.original.sha256, source_sha256(ORIGINAL_SOURCE));
    assert_eq!(
        preview.replacement.sha256,
        source_sha256(REPLACEMENT_SOURCE)
    );
    assert_eq!(preview.transport.as_deref(), Some("AB1K900575"));
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method.as_str(), "GET");
    server.verify().await;
}

#[tokio::test]
async fn a_source_stored_with_crlf_is_written_back_with_crlf() {
    let server = MockServer::start().await;
    mount_csrf_session(&server).await;
    mount_lock(&server, None).await;
    let stored = REPLACEMENT_SOURCE.replace('\n', "\r\n");
    SESSION
        .source_read("inactive")
        .respond_with(SequentialResponses::sources(&[
            &ORIGINAL_SOURCE.replace('\n', "\r\n"),
            &stored,
        ]))
        .expect(2)
        .mount(&server)
        .await;
    SESSION
        .source_write(None)
        .and(body_string(stored))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    mount_unlock(&server, 200).await;
    let mut request = replacement_request();
    // The hash of the LF text a caller saved is the one to assert.
    request.expected_sha256 = Some(source_sha256(ORIGINAL_SOURCE));

    let profile = profile(server.uri());
    let mut client = SapClient::new(&profile, "password".to_owned()).unwrap();
    let result = replace_adt_source_atomically(&mut client, &profile.edit_policy(), &request)
        .await
        .unwrap();

    assert_eq!(result.stored.source, REPLACEMENT_SOURCE);
    assert!(!result.sap_normalized_source);
    server.verify().await;
}

#[tokio::test]
async fn the_lock_never_names_the_transport_but_the_write_always_does() {
    const TRANSPORT: &str = "AB1K900575";
    let server = MockServer::start().await;
    mount_csrf_session(&server).await;
    // Bare lock, transport on the write: see `acquire_adt_object_lock`.
    mount_lock(&server, None).await;
    mount_source_sequence(&server, REPLACEMENT_SOURCE).await;
    mount_write(&server, Some(TRANSPORT), ResponseTemplate::new(200)).await;
    mount_unlock(&server, 200).await;
    let mut request = replacement_request();
    request.transport = Some("ab1k900575".to_owned());

    let profile = profile(server.uri());
    let mut client = SapClient::new(&profile, "password".to_owned()).unwrap();
    let result = replace_adt_source_atomically(&mut client, &profile.edit_policy(), &request)
        .await
        .unwrap();

    assert_eq!(result.transport.as_deref(), Some(TRANSPORT));
    assert!(!result.sap_normalized_source);
    server.verify().await;
}

#[tokio::test]
async fn stale_expected_hash_is_checked_under_lock_and_then_unlocked() {
    let server = MockServer::start().await;
    mount_csrf_session(&server).await;
    mount_lock(&server, None).await;
    mount_single_source_read(&server, ORIGINAL_SOURCE).await;
    mount_unlock(&server, 200).await;
    let mut request = replacement_request();
    request.expected_sha256 = Some(source_sha256("older source"));

    let profile = profile(server.uri());
    let mut client = SapClient::new(&profile, "password".to_owned()).unwrap();
    let error = replace_adt_source_atomically(&mut client, &profile.edit_policy(), &request)
        .await
        .unwrap_err();

    assert!(matches!(
        error,
        AdtSourceReplacementError::Replacement {
            source: SourceChangePlanError::SourceHashMismatch { .. },
            ..
        }
    ));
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
async fn unchanged_source_is_rejected_under_lock_without_writing() {
    let server = MockServer::start().await;
    mount_csrf_session(&server).await;
    mount_lock(&server, None).await;
    mount_single_source_read(&server, ORIGINAL_SOURCE).await;
    mount_unlock(&server, 200).await;
    let mut request = replacement_request();
    request.replacement_source = ORIGINAL_SOURCE.to_owned();

    let profile = profile(server.uri());
    let mut client = SapClient::new(&profile, "password".to_owned()).unwrap();
    let error = replace_adt_source_atomically(&mut client, &profile.edit_policy(), &request)
        .await
        .unwrap_err();

    assert!(matches!(
        error,
        AdtSourceReplacementError::Replacement {
            source: SourceChangePlanError::SourceReplacementNoChanges,
            ..
        }
    ));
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
async fn invalid_expected_hash_format_is_rejected_under_lock_without_writing() {
    let server = MockServer::start().await;
    mount_csrf_session(&server).await;
    mount_lock(&server, None).await;
    mount_single_source_read(&server, ORIGINAL_SOURCE).await;
    mount_unlock(&server, 200).await;
    let mut request = replacement_request();
    request.expected_sha256 = Some("not-a-hash".to_owned());

    let profile = profile(server.uri());
    let mut client = SapClient::new(&profile, "password".to_owned()).unwrap();
    let error = replace_adt_source_atomically(&mut client, &profile.edit_policy(), &request)
        .await
        .unwrap_err();

    assert!(matches!(
        error,
        AdtSourceReplacementError::Replacement {
            source: SourceChangePlanError::InvalidExpectedSha256,
            ..
        }
    ));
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
async fn failed_locked_source_read_still_unlocks() {
    let server = MockServer::start().await;
    mount_csrf_session(&server).await;
    mount_lock(&server, None).await;
    Mock::given(method("GET"))
        .and(path(SOURCE_PATH))
        .and(query_param("version", "inactive"))
        .and(header("x-sap-adt-sessiontype", "stateful"))
        .respond_with(
            ResponseTemplate::new(500)
                .set_body_string("<error><message>Locked read failed</message></error>"),
        )
        .expect(1)
        .mount(&server)
        .await;
    mount_unlock(&server, 200).await;

    let profile = profile(server.uri());
    let mut client = SapClient::new(&profile, "password".to_owned()).unwrap();
    let error =
        replace_adt_source_atomically(&mut client, &profile.edit_policy(), &replacement_request())
            .await
            .unwrap_err();

    assert!(matches!(
        error,
        AdtSourceReplacementError::LockedSourceRead(_)
    ));
    let requests = server.received_requests().await.unwrap();
    let read = requests
        .iter()
        .position(|request| request.url.path() == SOURCE_PATH)
        .unwrap();
    let unlock = request_position(&requests, OBJECT_PATH, "_action", "UNLOCK");
    assert!(read < unlock);
    server.verify().await;
}

#[tokio::test]
async fn failed_preview_source_read_maps_to_preview_error_without_mutation() {
    let server = MockServer::start().await;
    mount_single_source_response(
        &server,
        ResponseTemplate::new(500)
            .set_body_string("<error><message>Preview unavailable</message></error>"),
    )
    .await;
    let profile = profile(server.uri());
    let client = SapClient::new(&profile, "password".to_owned()).unwrap();

    let error =
        preview_adt_source_replacement(&client, &profile.edit_policy(), &replacement_request())
            .await
            .unwrap_err();

    assert!(matches!(
        error,
        AdtSourceReplacementError::PreviewSourceRead(_)
    ));
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method.as_str(), "GET");
    server.verify().await;
}

#[tokio::test]
async fn write_failure_wins_even_when_unlock_also_fails() {
    let server = MockServer::start().await;
    mount_csrf_session(&server).await;
    mount_lock(&server, None).await;
    mount_single_source_read(&server, ORIGINAL_SOURCE).await;
    mount_write(
        &server,
        None,
        ResponseTemplate::new(500)
            .set_body_string("<error><message>Complete source rejected</message></error>"),
    )
    .await;
    mount_unlock(&server, 500).await;

    let profile = profile(server.uri());
    let mut client = SapClient::new(&profile, "password".to_owned()).unwrap();
    let error =
        replace_adt_source_atomically(&mut client, &profile.edit_policy(), &replacement_request())
            .await
            .unwrap_err();

    // Both the write and the unlock failed. The write failure stays the
    // reported cause; the abandoned lock is carried, not dropped.
    assert!(matches!(
        &error,
        AdtSourceReplacementError::AbandonedLock(primary)
            if matches!(
                **primary,
                AdtSourceReplacementError::Session(AdtEditSessionError::SourceWriteFailed { .. })
            )
    ));
    assert!(error.hint().unwrap().contains("still locked"));
    assert_eq!(error.code(), "edit_source_replacement_write_failed");
    assert!(error.to_string().contains("Complete source rejected"));
    server.verify().await;
}

#[tokio::test]
async fn a_stuck_lock_after_a_successful_write_is_reported_without_failing_the_write() {
    // The source is written, so this is a success with a caveat. Reporting a
    // failure would misstate the outcome and invite a retry, which would then
    // fail on the very lock that is stuck — but the lock blocks the next edit,
    // so the caller has to be told.
    let server = MockServer::start().await;
    mount_csrf_session(&server).await;
    mount_lock(&server, None).await;
    SESSION
        .source_read("inactive")
        .respond_with(ResponseTemplate::new(200).set_body_bytes(ORIGINAL_SOURCE.as_bytes()))
        .mount(&server)
        .await;
    mount_write(&server, None, ResponseTemplate::new(200)).await;
    mount_unlock(&server, 500).await;

    let profile = profile(server.uri());
    let mut client = SapClient::new(&profile, "password".to_owned()).unwrap();
    let result =
        replace_adt_source_atomically(&mut client, &profile.edit_policy(), &replacement_request())
            .await
            .expect("the write landed, so this is not a failure");

    assert!(
        result.still_locked,
        "a lock that could not be released must reach the caller"
    );
    server.verify().await;
}

#[tokio::test]
async fn failed_post_write_verification_maps_to_stored_source_read_error() {
    let server = MockServer::start().await;
    mount_csrf_session(&server).await;
    mount_lock(&server, None).await;
    SESSION
        .source_read("inactive")
        .respond_with(SequentialResponses::new(vec![
            ResponseTemplate::new(200).set_body_string(ORIGINAL_SOURCE),
            ResponseTemplate::new(500)
                .set_body_string("<error><message>Verification unavailable</message></error>"),
        ]))
        .expect(2)
        .mount(&server)
        .await;
    mount_write(&server, None, ResponseTemplate::new(200)).await;
    mount_unlock(&server, 200).await;

    let profile = profile(server.uri());
    let mut client = SapClient::new(&profile, "password".to_owned()).unwrap();
    let error =
        replace_adt_source_atomically(&mut client, &profile.edit_policy(), &replacement_request())
            .await
            .unwrap_err();

    assert!(matches!(
        error,
        AdtSourceReplacementError::StoredSourceRead { .. }
    ));
    assert_eq!(error.code(), "edit_source_replacement_verification_failed");
    assert!(error.to_string().contains("Verification unavailable"));
    server.verify().await;
}

#[tokio::test]
async fn validates_blank_source_namespace_and_transport_before_http() {
    let profile = profile("http://127.0.0.1:1".to_owned());
    let mut client = SapClient::new(&profile, "password".to_owned()).unwrap();

    let mut blank = replacement_request();
    blank.replacement_source = " \n\t".to_owned();
    let error = replace_adt_source_atomically(&mut client, &profile.edit_policy(), &blank)
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        AdtSourceReplacementError::Replacement {
            source: SourceChangePlanError::BlankReplacementSource,
            ..
        }
    ));

    let mut invalid_transport = replacement_request();
    invalid_transport.transport = Some("AB1 K900575".to_owned());
    let error =
        replace_adt_source_atomically(&mut client, &profile.edit_policy(), &invalid_transport)
            .await
            .unwrap_err();
    assert!(matches!(
        error,
        AdtSourceReplacementError::Validation(AdtEditTargetValidationError::InvalidTransport(_))
    ));

    let mut standard = replacement_request();
    standard.name = "SAP_STANDARD".to_owned();
    let error = replace_adt_source_atomically(&mut client, &profile.edit_policy(), &standard)
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        AdtSourceReplacementError::Validation(AdtEditTargetValidationError::Namespace(_))
    ));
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

#[tokio::test]
async fn a_replacement_over_another_users_staged_edit_is_refused_before_the_lock() {
    let server = MockServer::start().await;
    // No CSRF session, no lock and no write are mounted: the refusal lands
    // before any of them, which is what makes it cheap and leaves nothing to
    // clean up.
    SESSION.mount_staged_work(&server, "COLLEAGUE").await;
    SESSION
        .lock_request(None)
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .up_to_n_times(1)
        .mount(&server)
        .await;
    SESSION
        .source_write(None)
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;

    let profile = profile(server.uri());
    let mut client = SapClient::new(&profile, "password".to_owned()).unwrap();
    let error =
        replace_adt_source_atomically(&mut client, &profile.edit_policy(), &replacement_request())
            .await
            .unwrap_err();

    assert_eq!(error.code(), "edit_staged_by_another_user");
    assert!(error.message().contains("COLLEAGUE"), "{}", error.message());
    // The remedy is read-only and names the version that holds their work.
    assert!(
        error
            .suggested_command()
            .unwrap()
            .contains("--version inactive"),
        "{:?}",
        error.suggested_command()
    );
    server.verify().await;
}

#[tokio::test]
async fn asserting_a_hash_skips_the_staged_check_entirely() {
    let server = MockServer::start().await;
    // The session mock only; the local wrapper would also mount a permissive
    // staged-work answer and absorb the request this test forbids.
    SESSION.mount_csrf_session(&server).await;
    // Deliberately answered as somebody else's staged edit, and deliberately
    // never requested: a caller who passes --expected-sha256 has said they know
    // what is there, so the check is skipped rather than satisfied.
    Mock::given(method("GET"))
        .and(path(SESSION.object_path))
        .and(query_param("version", "inactive"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<?xml version="1.0"?><o:d xmlns:o="urn:o" xmlns:adtcore="http://www.sap.com/adt/core" adtcore:version="inactive" adtcore:changedBy="COLLEAGUE"/>"#,
        ))
        .expect(0)
        .mount(&server)
        .await;
    SESSION.mount_lock(&server, None).await;
    SESSION
        .mount_unlock(&server, ResponseTemplate::new(200))
        .await;
    SESSION
        .source_read("inactive")
        .respond_with(ResponseTemplate::new(200).set_body_string(ORIGINAL_SOURCE))
        .mount(&server)
        .await;
    SESSION
        .source_write(None)
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    SESSION
        .source_read("inactive")
        .respond_with(ResponseTemplate::new(200).set_body_string(REPLACEMENT_SOURCE))
        .mount(&server)
        .await;

    let mut request = replacement_request();
    request.expected_sha256 = Some(source_sha256(ORIGINAL_SOURCE));
    let profile = profile(server.uri());
    let mut client = SapClient::new(&profile, "password".to_owned()).unwrap();
    let result = replace_adt_source_atomically(&mut client, &profile.edit_policy(), &request).await;

    assert!(result.is_ok(), "{:?}", result.err());
    // Enforces the expect(0) above: the staged check is skipped, not answered.
    server.verify().await;
}

// --- Class includes -----------------------------------------------------------

const CLASS: AdtEditSession = AdtEditSession {
    sap_client: "903",
    csrf_token: "replace-csrf",
    session_cookie: "SAP_SESSIONID=replace-test",
    object_path: "/sap/bc/adt/oo/classes/zcl_sample",
    source_path: "/sap/bc/adt/oo/classes/zcl_sample/source/main",
    lock_handle: "202608251234567890",
};
const LOCAL_TYPES_PATH: &str = "/sap/bc/adt/oo/classes/zcl_sample/includes/implementations";
const TEST_CLASSES_PATH: &str = "/sap/bc/adt/oo/classes/zcl_sample/includes/testclasses";
const LOCAL_TYPES: &str = "CLASS lhc_sample DEFINITION.\nENDCLASS.\n";
const TESTS: &str = "CLASS ltc_sample DEFINITION FOR TESTING.\nENDCLASS.\n";

fn class_request(include: ClassInclude, source: &str) -> AdtSourceReplacementRequest {
    AdtSourceReplacementRequest {
        object_type: EditableAdtObjectType::Class,
        name: "zcl_sample".to_owned(),
        replacement_source: source.to_owned(),
        expected_sha256: None,
        transport: None,
        staged_edits: StagedEditPolicy::Protect("developer".to_owned()),
        include: Some(include),
        blank_allowed: false,
    }
}

/// The class document as SAP serves it at `?version=inactive`: one element per
/// include, each with its own layer and author.
async fn mount_class_document(server: &MockServer, includes: &[(&str, &str, &str)]) {
    let elements: String = includes
        .iter()
        .map(|(include, version, author)| {
            format!(
                r#"<class:include class:includeType="{include}" adtcore:version="{version}" adtcore:changedBy="{author}"/>"#
            )
        })
        .collect();
    Mock::given(method("GET"))
        .and(path(CLASS.object_path))
        .and(query_param("version", "inactive"))
        .respond_with(ResponseTemplate::new(200).set_body_string(format!(
            r#"<class:abapClass xmlns:class="http://www.sap.com/adt/oo/classes" xmlns:adtcore="http://www.sap.com/adt/core" adtcore:name="ZCL_SAMPLE" adtcore:version="inactive" adtcore:changedBy="COLLEAGUE">{elements}</class:abapClass>"#
        )))
        .mount(server)
        .await;
}

async fn run(
    server: &MockServer,
    request: &AdtSourceReplacementRequest,
) -> Result<fractal::sap::source_replace::AdtSourceReplacementWriteResult, AdtSourceReplacementError>
{
    let profile = CLASS.profile(server.uri(), &["Z*"]);
    let mut client = SapClient::new(&profile, "password".to_owned()).unwrap();
    replace_adt_source_atomically(&mut client, &profile.edit_policy(), request).await
}

#[tokio::test]
async fn a_colleagues_staged_include_refuses_a_write_to_that_include() {
    let server = MockServer::start().await;
    mount_class_document(
        &server,
        &[
            ("implementations", "inactive", "COLLEAGUE"),
            ("main", "active", "DEVELOPER"),
        ],
    )
    .await;
    CLASS
        .lock_request(None)
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .up_to_n_times(1)
        .mount(&server)
        .await;

    let error = run(
        &server,
        &class_request(ClassInclude::Implementations, LOCAL_TYPES),
    )
    .await
    .unwrap_err();

    assert_eq!(error.code(), "edit_staged_by_another_user");
    assert!(
        error.message().contains("implementations include"),
        "{}",
        error.message()
    );
    assert_eq!(
        error.suggested_command().as_deref(),
        Some(
            "fractal edit read --type CLAS --name ZCL_SAMPLE --include implementations --version inactive"
        )
    );
    server.verify().await;
}

/// The class-level marker says "inactive" whenever any include is staged, but a
/// write to `main` replaces `main` alone and cannot touch the colleague's local
/// types. Refusing on the class marker blocked work that was never at risk.
#[tokio::test]
async fn a_colleagues_staged_local_types_do_not_block_a_write_to_main() {
    let server = MockServer::start().await;
    CLASS.mount_csrf_session(&server).await;
    mount_class_document(
        &server,
        &[
            ("implementations", "inactive", "COLLEAGUE"),
            ("main", "active", "DEVELOPER"),
        ],
    )
    .await;
    CLASS.mount_lock(&server, None).await;
    CLASS
        .mount_unlock(&server, ResponseTemplate::new(200))
        .await;
    CLASS
        .source_read("inactive")
        .respond_with(SequentialResponses::sources(&[
            ORIGINAL_SOURCE,
            REPLACEMENT_SOURCE,
        ]))
        .mount(&server)
        .await;
    CLASS
        .source_write(None)
        .and(body_string(REPLACEMENT_SOURCE))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;

    run(
        &server,
        &class_request(ClassInclude::Main, REPLACEMENT_SOURCE),
    )
    .await
    .unwrap();
    server.verify().await;
}

/// A class has no test-classes include until one is created, and writing to it
/// before then is a 500. It is created under the same lock, then written.
#[tokio::test]
async fn writing_test_classes_creates_the_include_first() {
    let server = MockServer::start().await;
    CLASS.mount_csrf_session(&server).await;
    mount_class_document(&server, &[("main", "active", "DEVELOPER")]).await;
    CLASS.mount_lock(&server, None).await;
    CLASS
        .mount_unlock(&server, ResponseTemplate::new(200))
        .await;
    Mock::given(method("POST"))
        .and(path(format!("{}/includes", CLASS.object_path)))
        .and(query_param("lockHandle", CLASS.lock_handle))
        .and(header("content-type", "application/vnd.sap.adt.oo.classincludes+xml"))
        .and(body_string(
            r#"<?xml version="1.0" encoding="UTF-8"?><class:abapClassInclude xmlns:class="http://www.sap.com/adt/oo/classes" xmlns:adtcore="http://www.sap.com/adt/core" adtcore:name="dummy" class:includeType="testclasses"/>"#,
        ))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path(TEST_CLASSES_PATH))
        .and(query_param("lockHandle", CLASS.lock_handle))
        .and(body_string(TESTS))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(TEST_CLASSES_PATH))
        .and(query_param("version", "inactive"))
        .respond_with(ResponseTemplate::new(200).set_body_string(TESTS))
        .mount(&server)
        .await;

    let result = run(&server, &class_request(ClassInclude::Testclasses, TESTS))
        .await
        .unwrap();

    assert!(result.created_include);
    assert_eq!(result.original.bytes, 0);
    let requests = server.received_requests().await.unwrap();
    let position = |method: &str, path: &str| {
        requests
            .iter()
            .position(|request| request.method.as_str() == method && request.url.path() == path)
            .unwrap()
    };
    assert!(
        position("POST", &format!("{}/includes", CLASS.object_path))
            < position("PUT", TEST_CLASSES_PATH)
    );
    server.verify().await;
}

#[tokio::test]
async fn a_dry_run_says_it_would_create_test_classes_and_writes_nothing() {
    let server = MockServer::start().await;
    mount_class_document(&server, &[("main", "active", "DEVELOPER")]).await;
    for verb in ["POST", "PUT"] {
        Mock::given(method(verb))
            .respond_with(ResponseTemplate::new(500))
            .expect(0)
            .mount(&server)
            .await;
    }

    let profile = CLASS.profile(server.uri(), &["Z*"]);
    let client = SapClient::new(&profile, "password".to_owned()).unwrap();
    let preview = preview_adt_source_replacement(
        &client,
        &profile.edit_policy(),
        &class_request(ClassInclude::Testclasses, TESTS),
    )
    .await
    .unwrap();

    assert!(preview.creates_include);
    assert_eq!(preview.original.bytes, 0);
    server.verify().await;
}

#[tokio::test]
async fn a_local_types_write_goes_to_the_include_not_main() {
    let server = MockServer::start().await;
    CLASS.mount_csrf_session(&server).await;
    mount_class_document(&server, &[("implementations", "active", "DEVELOPER")]).await;
    CLASS.mount_lock(&server, None).await;
    CLASS
        .mount_unlock(&server, ResponseTemplate::new(200))
        .await;
    CLASS
        .source_write(None)
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(LOCAL_TYPES_PATH))
        .and(query_param("version", "inactive"))
        .respond_with(SequentialResponses::sources(&["", LOCAL_TYPES]))
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path(LOCAL_TYPES_PATH))
        .and(body_string(LOCAL_TYPES))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;

    let result = run(
        &server,
        &class_request(ClassInclude::Implementations, LOCAL_TYPES),
    )
    .await
    .unwrap();

    assert!(!result.created_include);
    assert_eq!(result.identity.source_uri, LOCAL_TYPES_PATH);
    server.verify().await;
}

#[tokio::test]
/// Asking for a module's inactive version under its lock when it has none
/// makes SAP drop the lock, so the read under the lock names no version.
async fn a_function_module_is_found_in_its_group_and_written_there() {
    const FM: AdtEditSession = AdtEditSession {
        object_path: "/sap/bc/adt/functions/groups/zsample_g/fmodules/z_sample_fm",
        source_path: "/sap/bc/adt/functions/groups/zsample_g/fmodules/z_sample_fm/source/main",
        ..SESSION
    };
    const BEFORE: &str = "FUNCTION z_sample_fm.\nENDFUNCTION.\n";
    const AFTER: &str = "FUNCTION z_sample_fm\n  IMPORTING iv_in TYPE i.\nENDFUNCTION.\n";
    let server = MockServer::start().await;
    FM.mount_csrf_session(&server).await;
    FM.mount_no_staged_work(&server).await;
    Mock::given(method("GET"))
        .and(path("/sap/bc/adt/repository/informationsystem/search"))
        .and(query_param("query", "Z_SAMPLE_FM"))
        .and(query_param("objectType", "FUGR/FF"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<r:objectReferences xmlns:r="urn:test"><r:objectReference name="Z_SAMPLE_FM" type="FUGR/FF" packageName="ZAPP" uri="/sap/bc/adt/functions/groups/zsample_g/fmodules/z_sample_fm"/></r:objectReferences>"#,
        ))
        .expect(1)
        .mount(&server)
        .await;
    FM.mount_lock(&server, None).await;
    Mock::given(method("GET"))
        .and(path(FM.source_path))
        .and(header("x-sap-adt-sessiontype", "stateful"))
        .respond_with(ResponseTemplate::new(200).set_body_string(BEFORE))
        .expect(1)
        .mount(&server)
        .await;
    FM.source_read("inactive")
        .respond_with(ResponseTemplate::new(200).set_body_string(AFTER))
        .expect(1)
        .mount(&server)
        .await;
    FM.source_write(None)
        .and(body_string(AFTER))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    FM.mount_unlock(&server, ResponseTemplate::new(200)).await;

    let profile = FM.profile(server.uri(), &["Z*"]);
    let mut client = SapClient::new(&profile, "password".to_owned()).unwrap();
    let request = AdtSourceReplacementRequest {
        object_type: EditableAdtObjectType::FunctionModule,
        name: "z_sample_fm".to_owned(),
        replacement_source: AFTER.to_owned(),
        ..replacement_request()
    };
    let result = replace_adt_source_atomically(&mut client, &profile.edit_policy(), &request)
        .await
        .unwrap();

    assert_eq!(result.identity.name, "Z_SAMPLE_FM");
    assert_eq!(result.identity.object_uri, FM.object_path);
    assert_eq!(result.stored.source, AFTER);
    let requests = server.received_requests().await.unwrap();
    let locked_read = requests
        .iter()
        .find(|request| {
            request.url.path() == FM.source_path
                && request.method.as_str() == "GET"
                && request.headers.contains_key("x-sap-adt-sessiontype")
        })
        .unwrap();
    assert!(
        locked_read
            .url
            .query_pairs()
            .all(|(key, _)| key != "version")
    );
    server.verify().await;
}
