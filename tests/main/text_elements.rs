//! Text elements written key by key under the pool's lock, activated at once,
//! journaled, and reversed.

use crate::adt_edit_mock::{AdtEditSession, SequentialResponses};
use fractal::config::EditPolicy;
use fractal::journal::entry::{
    EntryRecord, EntryStatus, EntrySystem, ObjectRef, RecordedText, TextState,
};
use fractal::journal::recorder::{AfterImages, Journal};
use fractal::reportable_error::ReportableError;
use fractal::sap::client::SapClient;
use fractal::sap::text_elements::{
    TextChanges, TextOwner, TextSection, TextUndoRequest, set_texts, undo_texts,
};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{body_string, body_string_contains, header, method, path},
};

const POOL: &str = "/sap/bc/adt/textelements/programs/zsample";
const QUERY_PATH: &str = "/sap/bc/adt/datapreview/freestyle";

const SESSION: AdtEditSession = AdtEditSession {
    sap_client: "100",
    csrf_token: "text-token",
    session_cookie: "SAP_SESSIONID=texts",
    object_path: POOL,
    source_path: "",
    lock_handle: "text-lock",
};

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

async fn client(server: &MockServer) -> SapClient {
    SapClient::new(
        &SESSION.profile(server.uri(), &["Z*"]),
        "password".to_owned(),
    )
    .unwrap()
}

async fn mount_pool(server: &MockServer, staged_by: Option<&str>) {
    Mock::given(method("GET"))
        .and(path(POOL))
        .and(header("accept", "application/vnd.sap.adt.textelements.v1+xml"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<?xml version="1.0" encoding="utf-8"?><rept:textElement xmlns:rept="http://www.sap.com/adt/textelements" xmlns:adtcore="http://www.sap.com/adt/core" adtcore:name="ZSAMPLE" adtcore:type="PROG/PX" adtcore:version="active"><adtcore:packageRef adtcore:name="$TMP"/></rept:textElement>"#,
        ))
        .mount(server)
        .await;
    let rows = staged_by.map_or_else(
        || "<dataPreview:totalRows>0</dataPreview:totalRows>".to_owned(),
        |user| format!(r#"<dataPreview:totalRows>1</dataPreview:totalRows><dataPreview:columns><dataPreview:metadata dataPreview:name="UNAME"/><dataPreview:dataSet><dataPreview:data>{user}</dataPreview:data></dataPreview:dataSet></dataPreview:columns>"#),
    );
    Mock::given(method("POST"))
        .and(path(QUERY_PATH))
        .and(body_string_contains("dwinactiv"))
        .and(body_string_contains("'ZSAMPLE'"))
        .respond_with(ResponseTemplate::new(200).set_body_string(format!(
            r#"<dataPreview:tableData xmlns:dataPreview="http://www.sap.com/adt/dataPreview">{rows}</dataPreview:tableData>"#
        )))
        .mount(server)
        .await;
}

async fn mount_section(server: &MockServer, section: &str, reads: &[&str]) {
    Mock::given(method("GET"))
        .and(path(format!("{POOL}/source/{section}")))
        .respond_with(SequentialResponses::sources(reads))
        .mount(server)
        .await;
}

fn activation() -> Mock {
    activation_answering(
        r#"<?xml version="1.0" encoding="utf-8"?><chkl:messages xmlns:chkl="http://www.sap.com/abapxml/checklist"/>"#,
    )
}

fn activation_answering(body: &str) -> Mock {
    Mock::given(method("POST"))
        .and(path("/sap/bc/adt/activation"))
        .and(body_string_contains(format!(r#"adtcore:uri="{POOL}""#)))
        .respond_with(ResponseTemplate::new(200).set_body_string(body.to_owned()))
}

/// The caller's worklist after the activation: empty, or still holding the pool.
async fn mount_worklist(server: &MockServer, pool_staged: bool) {
    let entry = if pool_staged {
        format!(
            r#"<ioc:entry><ioc:object><ioc:ref adtcore:uri="{POOL}" adtcore:type="PROG/PX" adtcore:name="ZSAMPLE"/></ioc:object></ioc:entry>"#
        )
    } else {
        String::new()
    };
    Mock::given(method("GET"))
        .and(path("/sap/bc/adt/activation/inactiveobjects"))
        .respond_with(ResponseTemplate::new(200).set_body_string(format!(
            r#"<ioc:inactiveObjects xmlns:ioc="http://www.sap.com/abapxml/inactiveCtsObjects" xmlns:adtcore="http://www.sap.com/adt/core">{entry}</ioc:inactiveObjects>"#
        )))
        .mount(server)
        .await;
}

const SYMBOLS: &str = "@MaxLength:20\r\n001=Open items\r\n\r\n@MaxLength:10\r\n002=Keep me";
const WRITTEN: &str = "@MaxLength:20\r\n001=Closed items\r\n\r\n@MaxLength:10\r\n002=Keep me";
const SELECTIONS: &str = "P_TEST  =?...";
const HEADINGS: &str =
    "listHeader=\r\n\r\ncolumnHeader_1=\r\ncolumnHeader_2=\r\ncolumnHeader_3=\r\ncolumnHeader_4=";

fn state(text: &str, max_length: usize) -> TextState {
    TextState {
        text: text.to_owned(),
        max_length: Some(max_length),
        dictionary_reference: false,
    }
}

#[tokio::test]
async fn a_write_carries_every_other_text_over_activates_the_pool_and_records_both_sides() {
    let server = MockServer::start().await;
    SESSION.mount_csrf_session(&server).await;
    mount_pool(&server, None).await;
    // Read before the lock, under it, and active after the activation.
    mount_section(&server, "symbols", &[SYMBOLS, SYMBOLS, WRITTEN]).await;
    mount_section(&server, "selections", &[SELECTIONS, SELECTIONS]).await;
    mount_section(&server, "headings", &[HEADINGS, HEADINGS]).await;
    SESSION.mount_lock(&server, None).await;
    SESSION
        .mount_unlock(&server, ResponseTemplate::new(200))
        .await;
    Mock::given(method("PUT"))
        .and(path(format!("{POOL}/source/symbols")))
        .and(query_param_lock())
        .and(header(
            "content-type",
            "application/vnd.sap.adt.textelements.symbols.v1; charset=utf-8",
        ))
        .and(body_string(WRITTEN))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path(format!("{POOL}/source/selections")))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;
    activation().expect(1).mount(&server).await;
    mount_worklist(&server, false).await;

    let dir = tempfile::tempdir().unwrap();
    let journal = journal(&dir);
    let result = set_texts(
        &mut client(&server).await,
        &EditPolicy::namespaces_only(&["Z*"]),
        TextOwner::Program,
        "zsample",
        &TextChanges {
            symbols: vec![("001".to_owned(), "Closed items".to_owned())],
            ..TextChanges::default()
        },
        None,
        Some(&journal),
    )
    .await
    .unwrap();

    let expected = RecordedText {
        section: TextSection::Symbols,
        key: "001".to_owned(),
        before: Some(state("Open items", 20)),
        after: Some(state("Closed items", 20)),
    };
    assert_eq!(result.changed, std::slice::from_ref(&expected));
    let entries = journal.entries().list().unwrap();
    let [entry] = entries.as_slice() else {
        panic!("expected one entry, found {}", entries.len());
    };
    assert_eq!(entry.status, EntryStatus::Succeeded);
    let EntryRecord::TextWrite { owner, pool, texts } = &entry.record else {
        panic!("expected a text write");
    };
    assert_eq!((*owner, pool.uri.as_str()), (TextOwner::Program, POOL));
    assert_eq!(texts, &[expected]);
    server.verify().await;
}

fn query_param_lock() -> wiremock::matchers::QueryParamExactMatcher {
    wiremock::matchers::query_param("lockHandle", "text-lock")
}

#[tokio::test]
async fn another_users_staged_texts_refuse_the_write_before_the_lock() {
    let server = MockServer::start().await;
    SESSION.mount_csrf_session(&server).await;
    mount_pool(&server, Some("COLLEAGUE")).await;
    SESSION
        .lock_request(None)
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;

    let error = set_texts(
        &mut client(&server).await,
        &EditPolicy::namespaces_only(&["Z*"]),
        TextOwner::Program,
        "zsample",
        &TextChanges {
            symbols: vec![("001".to_owned(), "Closed items".to_owned())],
            ..TextChanges::default()
        },
        None,
        None,
    )
    .await
    .unwrap_err();

    assert_eq!(error.report().code, "text_elements_staged_by_another");
    assert!(error.to_string().contains("COLLEAGUE"));
    server.verify().await;
}

#[tokio::test]
async fn an_undo_writes_back_what_the_entry_recorded_and_marks_it_undone() {
    let server = MockServer::start().await;
    SESSION.mount_csrf_session(&server).await;
    mount_pool(&server, None).await;
    mount_section(&server, "symbols", &[WRITTEN, WRITTEN, SYMBOLS]).await;
    mount_section(&server, "selections", &[SELECTIONS, SELECTIONS]).await;
    mount_section(&server, "headings", &[HEADINGS, HEADINGS]).await;
    SESSION.mount_lock(&server, None).await;
    SESSION
        .mount_unlock(&server, ResponseTemplate::new(200))
        .await;
    Mock::given(method("PUT"))
        .and(path(format!("{POOL}/source/symbols")))
        .and(body_string(SYMBOLS))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    activation().expect(1).mount(&server).await;
    mount_worklist(&server, false).await;

    let dir = tempfile::tempdir().unwrap();
    let journal = journal(&dir);
    let entry = journal
        .begin_text_write(
            TextOwner::Program,
            ObjectRef {
                name: "ZSAMPLE".to_owned(),
                uri: POOL.to_owned(),
            },
            vec![RecordedText {
                section: TextSection::Symbols,
                key: "001".to_owned(),
                before: Some(state("Open items", 20)),
                after: Some(state("Closed items", 20)),
            }],
            None,
        )
        .unwrap();
    let entry = journal.succeeded(entry, &AfterImages::new()).unwrap();

    let result = undo_texts(
        &mut client(&server).await,
        &EditPolicy::namespaces_only(&["Z*"]),
        &journal,
        TextUndoRequest {
            entry: &entry,
            transport: None,
            force: false,
            dry_run: false,
        },
    )
    .await
    .unwrap();

    assert_eq!(result.restored[0].after, Some(state("Open items", 20)));
    assert!(result.overridden.is_empty());
    assert_eq!(
        journal.entries().list().unwrap()[0].status,
        EntryStatus::Undone
    );
    server.verify().await;
}

/// A write whose activation answers `reply`, with the worklist afterwards
/// still holding the pool or not.
async fn write_with_activation(reply: &str, pool_staged: bool) -> Result<(), String> {
    let server = MockServer::start().await;
    SESSION.mount_csrf_session(&server).await;
    mount_pool(&server, None).await;
    mount_section(&server, "symbols", &[SYMBOLS, SYMBOLS, WRITTEN]).await;
    mount_section(&server, "selections", &[SELECTIONS, SELECTIONS]).await;
    mount_section(&server, "headings", &[HEADINGS, HEADINGS]).await;
    SESSION.mount_lock(&server, None).await;
    SESSION
        .mount_unlock(&server, ResponseTemplate::new(200))
        .await;
    Mock::given(method("PUT"))
        .and(path(format!("{POOL}/source/symbols")))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    activation_answering(reply).expect(1).mount(&server).await;
    mount_worklist(&server, pool_staged).await;

    set_texts(
        &mut client(&server).await,
        &EditPolicy::namespaces_only(&["Z*"]),
        TextOwner::Program,
        "zsample",
        &TextChanges {
            symbols: vec![("001".to_owned(), "Closed items".to_owned())],
            ..TextChanges::default()
        },
        None,
        None,
    )
    .await
    .map(|_| ())
    .map_err(|error| format!("{} {error}", error.report().code))
}

#[tokio::test]
async fn the_worklist_decides_whether_the_texts_activated_not_the_reply() {
    let refused = r#"<?xml version="1.0" encoding="utf-8"?><chkl:messages xmlns:chkl="http://www.sap.com/abapxml/checklist"><chkl:properties activationExecuted="false"/><msg type="E"><shortText><txt>Text pool is locked</txt></shortText></msg></chkl:messages>"#;

    assert_eq!(write_with_activation(refused, false).await, Ok(()));
    let error = write_with_activation(refused, true).await.unwrap_err();
    assert!(error.starts_with("text_elements_not_activated"), "{error}");
    assert!(error.contains("Text pool is locked"), "{error}");
}
