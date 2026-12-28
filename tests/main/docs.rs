//! `fractal docs`: what is asked of the documentation endpoint.

use fractal::{
    config::Profile,
    reportable_error::ReportableError,
    sap::{
        client::SapClient,
        docs::{DocsAnswer, read_docs_page, search_docs},
    },
};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path, query_param},
};

const DOCS: &str = "/sap/bc/adt/docu/abap/langu";

fn client(server: &MockServer) -> SapClient {
    let profile = Profile {
        base_url: server.uri(),
        client: "100".to_owned(),
        username: "developer".to_owned(),
        insecure_tls: false,
        password_command: None,
        allow_run: false,
        edit_packages: None,
        allow_temporary_package: true,
        customer_namespaces: vec!["Z*".to_owned()],
    };
    SapClient::new(&profile, "password".to_owned()).unwrap()
}

#[tokio::test]
async fn a_search_sends_the_words_and_reads_the_hit_list() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(DOCS))
        .and(query_param("query", "loop at"))
        .and(query_param("language", "EN"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<h2>ABAP Programming Language</h2><a href="adtcom:/sap/bc/adt/docu/abap/langu?sap-language=EN&version=X&object=ABAPLOOP_AT_ITAB_VARIANTS">LOOP AT itab, ABAP Statement</a>"#,
        ))
        .expect(1)
        .mount(&server)
        .await;

    let DocsAnswer::Hits(hits) = search_docs(&client(&server), "loop at").await.unwrap() else {
        panic!("expected hits");
    };

    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].page, "ABAPLOOP_AT_ITAB_VARIANTS");
    server.verify().await;
}

#[tokio::test]
async fn a_page_is_read_by_its_name_in_upper_case() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(DOCS))
        .and(query_param("object", "ABENBDL_DETERMINATIONS"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<title>RAP - determination - ABAP Help</title><span class="path"><a href="adtcom:/sap/bc/adt/docu/abap/langu?object=abenabap">ABAP - Help</a>&nbsp;&gt;&nbsp;</span><p>A determination modifies instances.</p>"#,
        ))
        .expect(1)
        .mount(&server)
        .await;

    let page = read_docs_page(&client(&server), "abenbdl_determinations")
        .await
        .unwrap();

    assert_eq!(page.name.as_deref(), Some("ABENBDL_DETERMINATIONS"));
    assert_eq!(page.title, "RAP - determination");
    assert_eq!(page.text, "A determination modifies instances.");
    server.verify().await;
}

#[tokio::test]
async fn a_name_without_a_page_is_not_found() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(DOCS))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<title>No Documentation Found - ABAP Help</title><span class="path"><a href="adtcom:/x?object=abenabap">Entry page</a></span>No help topics found!"#,
        ))
        .mount(&server)
        .await;

    let error = read_docs_page(&client(&server), "ABENNOSUCHPAGE")
        .await
        .unwrap_err();

    assert_eq!(error.code(), "docs_not_found");
}
