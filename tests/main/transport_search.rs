//! Finding requests in the transport tables.

use fractal::{
    config::Profile,
    sap::{
        client::SapClient,
        transport_search::{RequestSearch, StatusFilter, read_table_keys, search_requests},
    },
};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{body_string_contains, header, method, path},
};

use super::transport_tables::{FREESTYLE_PATH, mount_no_details, preview, request_query};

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

async fn client(server: &MockServer) -> SapClient {
    Mock::given(method("GET"))
        .and(path("/sap/bc/adt/core/discovery"))
        .and(header("x-csrf-token", "Fetch"))
        .respond_with(ResponseTemplate::new(200).insert_header("x-csrf-token", "token"))
        .mount(server)
        .await;
    SapClient::new(&profile(server.uri()), "password".to_owned()).unwrap()
}

fn search() -> RequestSearch {
    RequestSearch {
        owner: None,
        object: None,
        text: None,
        request_type: None,
        status: StatusFilter::Any,
        limit: 50,
    }
}

const REQUEST_COLUMNS: [&str; 8] = [
    "TRKORR",
    "TRFUNCTION",
    "TRSTATUS",
    "TARSYSTEM",
    "AS4USER",
    "AS4DATE",
    "AS4TIME",
    "AS4TEXT",
];

async fn mount(
    server: &MockServer,
    matcher: wiremock::matchers::BodyContainsMatcher,
    body: String,
) {
    Mock::given(method("POST"))
        .and(path(FREESTYLE_PATH))
        .and(matcher)
        .respond_with(ResponseTemplate::new(200).set_body_string(body))
        .mount(server)
        .await;
}

#[tokio::test]
async fn reads_each_request_with_its_tasks() {
    let server = MockServer::start().await;
    mount(
        &server,
        request_query(),
        preview(
            &REQUEST_COLUMNS,
            &[
                vec![
                    "AB1K900010",
                    "W",
                    "R",
                    "QA1",
                    "OTHER",
                    "20261201",
                    "093000",
                    "Settings",
                ],
                // A second text for the same request, in another language.
                vec![
                    "AB1K900010",
                    "W",
                    "R",
                    "QA1",
                    "OTHER",
                    "20261201",
                    "093000",
                    "Einstellungen",
                ],
                vec![
                    "AB1K900001",
                    "K",
                    "D",
                    "",
                    "DEVELOPER",
                    "20261114",
                    "211512",
                    "",
                ],
            ],
        ),
    )
    .await;
    mount(
        &server,
        body_string_contains("'AB1K900010', 'AB1K900001'"),
        preview(
            &[
                "TRKORR",
                "STRKORR",
                "TRFUNCTION",
                "TRSTATUS",
                "AS4USER",
                "AS4TEXT",
            ],
            &[
                vec![
                    "AB1K900002",
                    "AB1K900001",
                    "S",
                    "D",
                    "DEVELOPER",
                    "First task",
                ],
                vec!["AB1K900011", "AB1K900010", "Q", "R", "OTHER", ""],
            ],
        ),
    )
    .await;

    let result = search_requests(&mut client(&server).await, &search())
        .await
        .unwrap();

    assert!(!result.more);
    let [settings, local] = result.requests.as_slice() else {
        panic!("expected two requests: {:?}", result.requests);
    };
    assert_eq!(settings.request_type, "customizing");
    assert_eq!(settings.status, "released");
    assert_eq!(settings.description.as_deref(), Some("Settings"));
    assert_eq!(settings.changed_at, "2026-12-01 09:30:00");
    assert_eq!(settings.tasks[0].task_type, "customizing task");
    assert_eq!(local.request_type, "workbench");
    assert_eq!(local.status, "modifiable");
    assert_eq!(local.target, None);
    assert_eq!(local.description, None);
    assert_eq!(local.tasks[0].number, "AB1K900002");
    assert_eq!(local.tasks[0].description.as_deref(), Some("First task"));
}

#[tokio::test]
async fn an_object_search_names_where_each_entry_is_recorded() {
    let server = MockServer::start().await;
    mount(
        &server,
        request_query(),
        preview(
            &REQUEST_COLUMNS,
            &[vec![
                "AB1K900001",
                "K",
                "D",
                "QA1",
                "DEVELOPER",
                "20261114",
                "211512",
                "Work",
            ]],
        ),
    )
    .await;
    mount(
        &server,
        body_string_contains("e~as4pos"),
        preview(
            &["TRKORR", "STRKORR", "PGMID", "OBJECT", "OBJ_NAME"],
            &[vec![
                "AB1K900002",
                "AB1K900001",
                "LIMU",
                "METH",
                "ZCL_SAMPLE                    RUN",
            ]],
        ),
    )
    .await;
    mount_no_details(&server).await;

    let result = search_requests(
        &mut client(&server).await,
        &RequestSearch {
            object: Some("CLAS:ZCL_SAMPLE".to_owned()),
            ..search()
        },
    )
    .await
    .unwrap();

    let objects = &result.requests[0].objects;
    assert_eq!(objects.len(), 1);
    assert_eq!(objects[0].recorded_in, "AB1K900002");
    assert_eq!(objects[0].object_type, "METH");
}

#[tokio::test]
async fn says_when_more_requests_match_than_the_limit() {
    let server = MockServer::start().await;
    mount(
        &server,
        request_query(),
        preview(
            &REQUEST_COLUMNS,
            &[
                vec![
                    "AB1K900003",
                    "K",
                    "D",
                    "QA1",
                    "DEVELOPER",
                    "20261114",
                    "211512",
                    "B",
                ],
                vec![
                    "AB1K900001",
                    "K",
                    "D",
                    "QA1",
                    "DEVELOPER",
                    "20261113",
                    "211512",
                    "A",
                ],
            ],
        ),
    )
    .await;
    mount_no_details(&server).await;

    let result = search_requests(
        &mut client(&server).await,
        &RequestSearch {
            limit: 1,
            ..search()
        },
    )
    .await
    .unwrap();

    assert!(result.more);
    assert_eq!(result.requests.len(), 1);
}

#[tokio::test]
async fn nothing_found_reads_nothing_more() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(FREESTYLE_PATH))
        .respond_with(ResponseTemplate::new(200).set_body_string(preview(&REQUEST_COLUMNS, &[])))
        .expect(1)
        .mount(&server)
        .await;

    let result = search_requests(&mut client(&server).await, &search())
        .await
        .unwrap();

    assert!(result.requests.is_empty());
    server.verify().await;
}

#[tokio::test]
async fn a_table_key_keeps_its_inner_spacing() {
    let server = MockServer::start().await;
    mount(
        &server,
        body_string_contains("e071k"),
        preview(
            &["TRKORR", "MASTERTYPE", "MASTERNAME", "OBJNAME", "TABKEY"],
            &[vec![
                "AB1K900011",
                "TABU",
                "ZSAMPLE_T",
                "ZSAMPLE_T",
                "100A  B   ",
            ]],
        ),
    )
    .await;

    let keys = read_table_keys(&mut client(&server).await, "AB1K900010")
        .await
        .unwrap();

    assert_eq!(keys[0].key, "100A  B");
    assert_eq!(keys[0].object_type, "TABU");
    assert_eq!(keys[0].table, "ZSAMPLE_T");
}
