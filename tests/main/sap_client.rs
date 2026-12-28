use std::{
    io::{Read, Write},
    net::TcpListener,
    time::Duration,
};

use fractal::{
    config::Profile,
    credentials::PasswordSource,
    reportable_error::ReportableError,
    sap::client::{
        ANSWER_LOST_MESSAGE, SESSION_LOST_MESSAGE, SapClient, SapClientError, SapHttpErrorKind,
    },
};
use reqwest::header::{HeaderMap, HeaderValue};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{basic_auth, body_string, header, method, path, query_param},
};

fn profile(base_url: String) -> Profile {
    Profile {
        base_url,
        client: "903".to_owned(),
        username: "developer".to_owned(),
        insecure_tls: false,
        password_command: None,
        allow_run: false,
        edit_packages: None,
        allow_temporary_package: true,
        customer_namespaces: vec!["Z*".to_owned(), "Y*".to_owned()],
    }
}

#[tokio::test]
async fn discovery_request_contains_sap_authentication_and_csrf_fetch_header() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/sap/bc/adt/core/discovery"))
        .and(query_param("sap-client", "903"))
        .and(basic_auth("developer", "password"))
        .and(header("x-csrf-token", "Fetch"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("x-csrf-token", "mock-csrf-token")
                .insert_header("set-cookie", "SAP_SESSIONID=first; Path=/"),
        )
        .expect(1)
        .mount(&server)
        .await;

    let mut client = SapClient::new(&profile(server.uri()), "password".to_owned()).unwrap();
    let result = client.test_connection().await.unwrap();

    assert_eq!(result.status.as_u16(), 200);
    assert!(result.csrf_token_received);
    server.verify().await;
}

#[tokio::test]
async fn later_requests_reuse_the_session_cookie() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/sap/bc/adt/core/discovery"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("x-csrf-token", "mock-csrf-token")
                .insert_header("set-cookie", "SAP_SESSIONID=first; Path=/"),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/sap/bc/adt/test-endpoint"))
        .and(header("cookie", "SAP_SESSIONID=first"))
        .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
        .expect(1)
        .mount(&server)
        .await;

    let mut client = SapClient::new(&profile(server.uri()), "password".to_owned()).unwrap();
    client.test_connection().await.unwrap();
    assert_eq!(
        client.get_text("/sap/bc/adt/test-endpoint").await.unwrap(),
        "ok"
    );

    server.verify().await;
}

#[tokio::test]
async fn post_text_fetches_csrf_and_reuses_session_state() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/sap/bc/adt/core/discovery"))
        .and(header("x-csrf-token", "Fetch"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("x-csrf-token", "mock-csrf-token")
                .insert_header("set-cookie", "SAP_SESSIONID=post-test; Path=/"),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/sap/bc/adt/repository/nodestructure"))
        .and(query_param("parent_name", "ZAPP"))
        .and(query_param("sap-client", "903"))
        .and(header("x-csrf-token", "mock-csrf-token"))
        .and(header("cookie", "SAP_SESSIONID=post-test"))
        .and(basic_auth("developer", "password"))
        .and(body_string("request-body"))
        .respond_with(ResponseTemplate::new(200).set_body_string("response-body"))
        .expect(1)
        .mount(&server)
        .await;

    let profile = profile(server.uri());
    let mut client = SapClient::new(&profile, "password".to_owned()).unwrap();
    let mut headers = HeaderMap::new();
    headers.insert("Content-Type", HeaderValue::from_static("text/plain"));
    let result = client
        .post_text(
            "/sap/bc/adt/repository/nodestructure",
            &[("parent_name", "ZAPP")],
            Some("request-body"),
            headers,
        )
        .await
        .unwrap();

    assert_eq!(result, "response-body");
    server.verify().await;
}

#[test]
fn csrf_failures_are_distinguished_from_regular_forbidden_errors() {
    let csrf = SapClientError::Http {
        kind: fractal::sap::client::SapHttpErrorKind::Forbidden,
        status: reqwest::StatusCode::FORBIDDEN,
        url: "http://sap".to_owned(),
        message: "CSRF token validation failed".to_owned(),
    };
    let forbidden = SapClientError::Http {
        kind: fractal::sap::client::SapHttpErrorKind::Forbidden,
        status: reqwest::StatusCode::FORBIDDEN,
        url: "http://sap".to_owned(),
        message: "User is not authorized".to_owned(),
    };
    assert!(csrf.is_csrf_failure());
    assert!(!forbidden.is_csrf_failure());
}

#[tokio::test]
async fn discovery_request_returns_sap_xml_error_message() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/sap/bc/adt/core/discovery"))
        .respond_with(ResponseTemplate::new(401).set_body_string(
            r#"<a:error><a:message>Invalid &amp; expired credentials</a:message></a:error>"#,
        ))
        .mount(&server)
        .await;

    let mut client = SapClient::new(&profile(server.uri()), "wrong-password".to_owned()).unwrap();
    let error = client.test_connection().await.unwrap_err();

    match error {
        SapClientError::Http {
            kind,
            status,
            message,
            ..
        } => {
            assert_eq!(kind.code(), "authentication_failed");
            assert_eq!(status.as_u16(), 401);
            assert_eq!(message, "Invalid & expired credentials");
        }
        other => panic!("expected HTTP error, got {other:?}"),
    }
}

#[tokio::test]
async fn a_rejected_password_names_where_it_came_from() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/sap/bc/adt/core/discovery"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&server)
        .await;

    let mut client = SapClient::new(&profile(server.uri()), "stale".to_owned())
        .unwrap()
        .with_password_source(PasswordSource::Environment(
            "FRACTAL_PASSWORD_DEV".to_owned(),
        ));
    let error = client.test_connection().await.unwrap_err();

    let SapClientError::Http { message, .. } = &error else {
        panic!("expected HTTP error, got {error:?}");
    };
    assert_eq!(
        message,
        "Unauthorized. The password came from the FRACTAL_PASSWORD_DEV environment variable."
    );
}

#[tokio::test]
async fn only_a_rejected_password_names_its_source() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/sap/bc/adt/core/discovery"))
        .respond_with(ResponseTemplate::new(403))
        .mount(&server)
        .await;

    let mut client = SapClient::new(&profile(server.uri()), "password".to_owned())
        .unwrap()
        .with_password_source(PasswordSource::Keychain);
    let error = client.test_connection().await.unwrap_err();

    assert!(!error.to_string().contains("password came from"), "{error}");
}

#[tokio::test]
async fn discovery_http_statuses_are_classified() {
    for (status, expected_code) in [
        (401, "authentication_failed"),
        (403, "forbidden"),
        (404, "not_found"),
        (500, "server_error"),
    ] {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/sap/bc/adt/core/discovery"))
            .respond_with(ResponseTemplate::new(status))
            .mount(&server)
            .await;

        let mut client = SapClient::new(&profile(server.uri()), "password".to_owned()).unwrap();
        let error = client.test_connection().await.unwrap_err();

        match error {
            SapClientError::Http {
                kind,
                status: actual,
                ..
            } => {
                assert_eq!(actual.as_u16(), status);
                assert_eq!(kind.code(), expected_code);
                assert!(!kind.hint().is_empty());
            }
            other => panic!("expected HTTP error, got {other:?}"),
        }
    }
}

#[tokio::test]
async fn a_session_sap_no_longer_has_is_its_own_error() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/sap/bc/adt/programs/programs/zsample"))
        .respond_with(ResponseTemplate::new(400).set_body_string(
            "<html><head><title>Service cannot be reached</title></head><body><p>400 Session not found</p></body></html>",
        ))
        .mount(&server)
        .await;

    let client = SapClient::new(&profile(server.uri()), "password".to_owned()).unwrap();
    let error = client
        .get_text("/sap/bc/adt/programs/programs/zsample")
        .await
        .unwrap_err();

    assert!(matches!(
        error,
        SapClientError::Http {
            kind: SapHttpErrorKind::SessionLost,
            ..
        }
    ));
    assert_eq!(error.code(), "sap_session_lost");
    assert!(error.to_string().contains(SESSION_LOST_MESSAGE));
}

#[tokio::test]
async fn any_other_bad_request_is_not_a_lost_session() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/sap/bc/adt/programs/programs/zsample"))
        .respond_with(
            ResponseTemplate::new(400)
                .set_body_string("<error><message>Bad name</message></error>"),
        )
        .mount(&server)
        .await;

    let client = SapClient::new(&profile(server.uri()), "password".to_owned()).unwrap();
    let error = client
        .get_text("/sap/bc/adt/programs/programs/zsample")
        .await
        .unwrap_err();

    assert_eq!(error.code(), "http_error");
}

async fn mount_discovery_and_logoff(server: &MockServer, logoffs: u64) {
    Mock::given(method("GET"))
        .and(path("/sap/bc/adt/core/discovery"))
        .respond_with(ResponseTemplate::new(200).insert_header("x-csrf-token", "token"))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/sap/public/bc/icf/logoff"))
        .and(query_param("sap-client", "903"))
        .and(basic_auth("developer", "password"))
        .respond_with(ResponseTemplate::new(200))
        .expect(logoffs)
        .mount(server)
        .await;
    Mock::given(method("POST"))
        .and(path("/sap/bc/adt/programs/programs/zsample"))
        .respond_with(ResponseTemplate::new(200))
        .mount(server)
        .await;
}

#[tokio::test]
async fn restarting_a_stateful_session_logs_it_off() {
    let server = MockServer::start().await;
    mount_discovery_and_logoff(&server, 1).await;

    let mut client = SapClient::new(&profile(server.uri()), "password".to_owned()).unwrap();
    let mut headers = HeaderMap::new();
    headers.insert(
        "X-sap-adt-sessiontype",
        HeaderValue::from_static("stateful"),
    );
    client
        .post_text("/sap/bc/adt/programs/programs/zsample", &[], None, headers)
        .await
        .unwrap();

    assert!(client.restart_session().await.unwrap());
    server.verify().await;
}

#[tokio::test]
async fn a_session_never_made_stateful_is_not_logged_off() {
    let server = MockServer::start().await;
    mount_discovery_and_logoff(&server, 0).await;

    let mut client = SapClient::new(&profile(server.uri()), "password".to_owned()).unwrap();
    client
        .post_text(
            "/sap/bc/adt/programs/programs/zsample",
            &[],
            None,
            HeaderMap::new(),
        )
        .await
        .unwrap();

    assert!(client.restart_session().await.unwrap());
    server.verify().await;
}

/// Answers the CSRF handshake, then every other request too late.
async fn slow_server() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(path("/sap/bc/adt/core/discovery"))
        .respond_with(ResponseTemplate::new(200).insert_header("x-csrf-token", "token"))
        .mount(&server)
        .await;
    Mock::given(path("/sap/bc/adt/slow"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(5)))
        .mount(&server)
        .await;
    server
}

#[tokio::test]
async fn a_change_whose_answer_is_lost_may_have_been_made() {
    let server = slow_server().await;
    let mut client = SapClient::new(&profile(server.uri()), "password".to_owned()).unwrap();

    let error = client
        .post_text_with_timeout(
            "/sap/bc/adt/slow",
            &[],
            None,
            HeaderMap::new(),
            Duration::from_millis(50),
        )
        .await
        .unwrap_err();

    assert!(error.is_answer_lost());
    assert!(error.to_string().contains(ANSWER_LOST_MESSAGE), "{error}");
}

#[tokio::test]
async fn a_change_that_never_connected_was_not_made() {
    // Answers the CSRF handshake and stops listening.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let _ = stream.read(&mut [0; 4096]).unwrap();
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nx-csrf-token: token\r\nconnection: close\r\ncontent-length: 0\r\n\r\n")
            .unwrap();
    });
    let mut client = SapClient::new(&profile(url), "password".to_owned()).unwrap();
    client.establish_csrf_session().await.unwrap();
    server.join().unwrap();

    let error = client
        .put_text("/sap/bc/adt/slow", &[], "", HeaderMap::new())
        .await
        .unwrap_err();

    assert!(matches!(error, SapClientError::Network { .. }), "{error:?}");
}
