//! Naming an object by its URI, `TYPE:NAME` or name.

use fractal::{
    config::Profile,
    reportable_error::ReportableError,
    sap::{client::SapClient, object_address::object_uri},
};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path, query_param},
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

/// SAP's answer for an exact-name search, with the kinds of noise it carries:
/// a longer name, a customizing entry, and a CDS entity's structure object.
const HITS: &str = r#"<r:objectReferences xmlns:r="urn:test">
    <r:objectReference name="ZSAMPLE" type="CLAS/OC" packageName="ZAPP" uri="/sap/bc/adt/oo/classes/zsample"/>
    <r:objectReference name="ZSAMPLE" type="DDLS/DF" packageName="ZAPP" uri="/sap/bc/adt/ddic/ddl/sources/zsample"/>
    <r:objectReference name="ZSAMPLE" type="STOB/DO" packageName="ZAPP" uri="/sap/bc/adt/ddic/ddl/sources/zsample"/>
    <r:objectReference name="ZSAMPLE" type="CFDRCFR" uri="/sap/bc/adt/vit/wb/object_type/cfdrcfr/object_name/ZSAMPLE"/>
    <r:objectReference name="ZSAMPLE_ITEM" type="CLAS/OC" packageName="ZAPP" uri="/sap/bc/adt/oo/classes/zsample_item"/>
    <r:objectReference name="ZSAMPLE_FM" type="FUGR/FF" packageName="ZAPP" uri="/sap/bc/adt/functions/groups/zsample_g/fmodules/zsample_fm"/>
</r:objectReferences>"#;

async fn server_answering(query: &str, body: &str) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/sap/bc/adt/repository/informationsystem/search"))
        .and(query_param("query", query))
        .respond_with(ResponseTemplate::new(200).set_body_string(body))
        .mount(&server)
        .await;
    server
}

async fn resolve(server: &MockServer, address: &str) -> Result<String, String> {
    let client = SapClient::new(&profile(server.uri()), "password".to_owned()).unwrap();
    object_uri(&client, address)
        .await
        .map_err(|error| format!("{}: {error}", error.code()))
}

#[tokio::test]
async fn a_uri_is_used_as_given_without_its_source_suffix() {
    let server = MockServer::start().await;

    for (given, expected) in [
        (
            "/sap/bc/adt/programs/programs/zsample/source/main",
            "/sap/bc/adt/programs/programs/zsample",
        ),
        (
            "/sap/bc/adt/oo/classes/zsample/",
            "/sap/bc/adt/oo/classes/zsample",
        ),
        (
            "/sap/bc/adt/oo/classes/zsample/includes/testclasses",
            "/sap/bc/adt/oo/classes/zsample/includes/testclasses",
        ),
    ] {
        assert_eq!(resolve(&server, given).await.unwrap(), expected);
    }
}

#[tokio::test]
async fn a_type_with_a_collection_is_built_without_a_request() {
    // No mock is mounted: any request would fail the lookup.
    let server = MockServer::start().await;

    for (given, expected) in [
        ("DDLS:zsample", "/sap/bc/adt/ddic/ddl/sources/zsample"),
        ("CLAS:ZSAMPLE", "/sap/bc/adt/oo/classes/zsample"),
        ("DEVC:$ZSAMPLE", "/sap/bc/adt/packages/%24zsample"),
        (
            "INTF:/ACME/IF_SAMPLE",
            "/sap/bc/adt/oo/interfaces/%2facme%2fif_sample",
        ),
    ] {
        assert_eq!(resolve(&server, given).await.unwrap(), expected);
    }
}

#[tokio::test]
async fn a_function_module_is_found_with_its_group() {
    let server = server_answering("ZSAMPLE_FM", HITS).await;

    for given in ["ZSAMPLE_FM", "FUNC:zsample_fm"] {
        assert_eq!(
            resolve(&server, given).await.unwrap(),
            "/sap/bc/adt/functions/groups/zsample_g/fmodules/zsample_fm"
        );
    }
}

#[tokio::test]
async fn a_name_two_objects_share_lists_both() {
    let server = server_answering("ZSAMPLE", HITS).await;

    let error = resolve(&server, "zsample").await.unwrap_err();
    assert_eq!(
        error,
        "object_name_ambiguous: ZSAMPLE names 2 objects: CLAS:ZSAMPLE, DDLS:ZSAMPLE"
    );
}

#[tokio::test]
async fn a_name_nothing_has_suggests_a_search() {
    let server = server_answering("ZNOPE", HITS).await;
    let client = SapClient::new(&profile(server.uri()), "password".to_owned()).unwrap();

    let error = object_uri(&client, "ZNOPE").await.unwrap_err();
    assert_eq!(error.code(), "object_not_found");
    assert_eq!(
        error.suggested_command().as_deref(),
        Some("fractal object search 'ZNOPE*'")
    );
}

#[tokio::test]
async fn an_unknown_type_is_refused_before_any_request() {
    let server = MockServer::start().await;

    let error = resolve(&server, "NOPE:ZSAMPLE").await.unwrap_err();
    assert!(error.starts_with("invalid_repository_kind"), "{error}");
    let error = resolve(&server, "CLAS:").await.unwrap_err();
    assert!(error.starts_with("invalid_object_spec"), "{error}");
}

#[tokio::test]
async fn a_program_include_is_found_by_the_search() {
    let server = server_answering(
        "ZSAMPLE_TOP",
        r#"<r:objectReferences xmlns:r="urn:test"><r:objectReference name="ZSAMPLE_TOP" type="PROG/I" packageName="ZAPP" uri="/sap/bc/adt/programs/includes/zsample_top"/></r:objectReferences>"#,
    )
    .await;

    for given in ["ZSAMPLE_TOP", "INCL:zsample_top"] {
        assert_eq!(
            resolve(&server, given).await.unwrap(),
            "/sap/bc/adt/programs/includes/zsample_top"
        );
    }
}

#[tokio::test]
async fn a_group_include_the_search_misses_is_found_in_the_group_its_name_gives() {
    let server =
        server_answering("LZSAMPLETOP", "<r:objectReferences xmlns:r=\"urn:test\"/>").await;
    Mock::given(method("GET"))
        .and(path(
            "/sap/bc/adt/functions/groups/zsample/includes/lzsampletop",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_string("<finclude/>"))
        .mount(&server)
        .await;

    for given in ["LZSAMPLETOP", "INCL:lzsampletop"] {
        assert_eq!(
            resolve(&server, given).await.unwrap(),
            "/sap/bc/adt/functions/groups/zsample/includes/lzsampletop"
        );
    }
    Mock::given(method("GET"))
        .and(path("/sap/bc/adt/repository/informationsystem/search"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string("<r:objectReferences xmlns:r=\"urn:test\"/>"),
        )
        .mount(&server)
        .await;
    let error = resolve(&server, "INCL:LZSAMPLEF01").await.unwrap_err();
    assert!(error.starts_with("object_not_found"), "{error}");
}
