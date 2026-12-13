//! Recording a `message set` in the journal, and reversing it.
//!
//! A message class has no inactive layer, so the journal entry is the only
//! record of what a message said before. What is pinned here: the entry holds
//! each message on both sides of the write, an undo puts changed messages back
//! and deletes added ones in one request, and a message changed since refuses
//! the undo without a write.

use crate::adt_edit_mock::{AdtEditSession, SequentialResponses};
use fractal::config::EditPolicy;
use fractal::journal::entry::{
    EntryRecord, EntryStatus, EntrySystem, MessageClassRef, MessageState, RecordedMessage,
};
use fractal::journal::recorder::Journal;
use fractal::reportable_error::ReportableError;
use fractal::sap::client::SapClient;
use fractal::sap::message_class::{MessageChange, MessageUndoRequest, set_messages, undo_messages};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{body_string_contains, method, path},
};

const CLASS_PATH: &str = "/sap/bc/adt/messageclass/zsample_msg";
const QUERY_PATH: &str = "/sap/bc/adt/datapreview/freestyle";

fn session() -> AdtEditSession {
    AdtEditSession {
        sap_client: "100",
        csrf_token: "message-undo-token",
        session_cookie: "SAP_SESSIONID=messages",
        object_path: CLASS_PATH,
        source_path: "",
        lock_handle: "message-lock",
    }
}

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

/// The class as SAP serves it, holding these (number, text, self-explanatory).
fn document(messages: &[(&str, &str, bool)]) -> String {
    let mut xml = String::from(
        r#"<?xml version="1.0" encoding="utf-8"?><mc:messageClass xmlns:mc="http://www.sap.com/adt/MessageClass" xmlns:adtcore="http://www.sap.com/adt/core" adtcore:name="ZSAMPLE_MSG" adtcore:language="EN" adtcore:masterLanguage="EN" adtcore:description="Sample messages"><adtcore:packageRef adtcore:name="$TMP"/>"#,
    );
    for (number, text, flag) in messages {
        xml.push_str(&format!(
            r#"<mc:messages mc:msgno="{number}" mc:msgtext="{text}" mc:selfexplainatory="{flag}"/>"#
        ));
    }
    xml.push_str("</mc:messageClass>");
    xml
}

/// Every class read, in order.
async fn mount_reads(server: &MockServer, reads: &[String]) {
    let reads: Vec<&str> = reads.iter().map(String::as_str).collect();
    Mock::given(method("GET"))
        .and(path(CLASS_PATH))
        .respond_with(SequentialResponses::sources(&reads))
        .mount(server)
        .await;
}

/// No long texts anywhere.
async fn mount_no_long_texts(server: &MockServer) {
    Mock::given(method("POST"))
        .and(path(QUERY_PATH))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<dataPreview:tableData xmlns:dataPreview="http://www.sap.com/adt/dataPreview"><dataPreview:totalRows>0</dataPreview:totalRows></dataPreview:tableData>"#,
        ))
        .mount(server)
        .await;
}

fn state(text: &str, self_explanatory: bool) -> MessageState {
    MessageState {
        text: text.to_owned(),
        self_explanatory,
    }
}

async fn client(server: &MockServer) -> SapClient {
    SapClient::new(
        &session().profile(server.uri(), &["Z*"]),
        "password".to_owned(),
    )
    .unwrap()
}

#[tokio::test]
async fn a_message_set_records_each_message_on_both_sides_of_the_write() {
    let server = MockServer::start().await;
    let session = session();
    session.mount_csrf_session(&server).await;
    session.mount_lock(&server, None).await;
    session
        .mount_unlock(&server, ResponseTemplate::new(200))
        .await;
    let before = document(&[("001", "Old text", true)]);
    let after = document(&[("001", "New text", true), ("002", "Added", true)]);
    mount_reads(&server, &[before.clone(), before, after]).await;
    mount_no_long_texts(&server).await;
    Mock::given(method("PUT"))
        .and(path(CLASS_PATH))
        .respond_with(ResponseTemplate::new(200))
        .expect(2)
        .mount(&server)
        .await;

    let dir = tempfile::tempdir().unwrap();
    let journal = journal(&dir);
    set_messages(
        &mut client(&server).await,
        &EditPolicy::namespaces_only(&["Z*"]),
        "zsample_msg",
        &[
            MessageChange {
                number: "001".to_owned(),
                text: Some("New text".to_owned()),
                self_explanatory: None,
            },
            MessageChange {
                number: "002".to_owned(),
                text: Some("Added".to_owned()),
                self_explanatory: None,
            },
        ],
        None,
        Some(&journal),
    )
    .await
    .unwrap();

    let entries = journal.entries().list().unwrap();
    let [entry] = entries.as_slice() else {
        panic!("expected one entry, found {}", entries.len());
    };
    assert_eq!(entry.status, EntryStatus::Succeeded);
    let EntryRecord::MessageWrite { class, messages } = &entry.record else {
        panic!("expected a message write");
    };
    assert_eq!(class.name, "ZSAMPLE_MSG");
    assert_eq!(
        messages,
        &[
            RecordedMessage {
                number: "002".to_owned(),
                before: None,
                after: state("Added", true),
            },
            RecordedMessage {
                number: "001".to_owned(),
                before: Some(state("Old text", true)),
                after: state("New text", true),
            },
        ]
    );
    server.verify().await;
}

fn recorded_write(journal: &Journal) -> fractal::journal::entry::JournalEntry {
    let entry = journal
        .begin_message_write(
            MessageClassRef {
                name: "ZSAMPLE_MSG".to_owned(),
                uri: CLASS_PATH.to_owned(),
            },
            vec![
                RecordedMessage {
                    number: "001".to_owned(),
                    before: Some(state("Old text", false)),
                    after: state("New text", true),
                },
                RecordedMessage {
                    number: "002".to_owned(),
                    before: None,
                    after: state("Added", true),
                },
            ],
            None,
        )
        .unwrap();
    journal
        .succeeded(entry, &fractal::journal::recorder::AfterImages::new())
        .unwrap()
}

#[tokio::test]
async fn an_undo_restores_changed_messages_and_deletes_added_ones_in_one_request() {
    let server = MockServer::start().await;
    let session = session();
    session.mount_csrf_session(&server).await;
    session.mount_lock(&server, None).await;
    session
        .mount_unlock(&server, ResponseTemplate::new(200))
        .await;
    let written = document(&[("001", "New text", true), ("002", "Added", true)]);
    let reverted = document(&[("001", "Old text", false)]);
    mount_reads(&server, &[written.clone(), written, reverted]).await;
    mount_no_long_texts(&server).await;
    Mock::given(method("PUT"))
        .and(path(CLASS_PATH))
        .and(body_string_contains(
            r#"mc:msgno="001" mc:msgtext="Old text" mc:selfexplainatory="false""#,
        ))
        .and(body_string_contains(r#"mc:lockhandle="message-lock""#))
        .and(body_string_contains(
            r#"<mc:deletedmessages mc:msgno="002"/>"#,
        ))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;

    let dir = tempfile::tempdir().unwrap();
    let journal = journal(&dir);
    let entry = recorded_write(&journal);
    let result = undo_messages(
        &mut client(&server).await,
        &EditPolicy::namespaces_only(&["Z*"]),
        &journal,
        MessageUndoRequest {
            entry: &entry,
            transport: None,
            force: false,
            dry_run: false,
        },
    )
    .await
    .unwrap();

    assert_eq!(result.restored.len(), 1);
    assert_eq!(result.deleted, ["002"]);
    assert_eq!(
        journal.entries().find(&entry.id).unwrap().status,
        EntryStatus::Undone
    );
    server.verify().await;
}

#[tokio::test]
async fn a_message_changed_since_refuses_the_undo_without_writing() {
    let server = MockServer::start().await;
    session()
        .lock_request(None)
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;
    mount_reads(
        &server,
        &[document(&[
            ("001", "Someone else's text", true),
            ("002", "Added", true),
        ])],
    )
    .await;
    Mock::given(method("PUT"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;

    let dir = tempfile::tempdir().unwrap();
    let journal = journal(&dir);
    let entry = recorded_write(&journal);
    let error = undo_messages(
        &mut client(&server).await,
        &EditPolicy::namespaces_only(&["Z*"]),
        &journal,
        MessageUndoRequest {
            entry: &entry,
            transport: None,
            force: false,
            dry_run: false,
        },
    )
    .await
    .unwrap_err();

    assert_eq!(error.code(), "undo_messages_changed_since");
    assert!(error.to_string().contains("001"), "{error}");
    assert_eq!(
        journal.entries().find(&entry.id).unwrap().status,
        EntryStatus::Succeeded
    );
    server.verify().await;
}
