use fractal::reportable_error::ReportableError;
use fractal::{
    config::Profile,
    sap::{
        adt_version::AdtVersion,
        class_include::ClassInclude,
        client::SapClient,
        editable_source::{
            AdtSourceReadError, EditableAdtObjectType, EditableAdtSourceTargetError,
            read_adt_include_source_for_edit, read_adt_source_for_edit,
        },
    },
    source_change::source_sha256,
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
        customer_namespaces: vec!["Z*".to_owned(), "/ACME/*".to_owned()],
    }
}

#[tokio::test]
async fn fetches_complete_active_class_source_as_lf_with_its_hash() {
    let server = MockServer::start().await;
    let stored = "CLASS zcl_example IMPLEMENTATION.\r\n  \" café\r\nENDCLASS.\r\n";
    let source = "CLASS zcl_example IMPLEMENTATION.\n  \" café\nENDCLASS.\n";
    Mock::given(method("GET"))
        .and(path("/sap/bc/adt/oo/classes/zcl_example/source/main"))
        .and(query_param("version", "active"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(stored.as_bytes()))
        .expect(1)
        .mount(&server)
        .await;

    let client = SapClient::new(&profile(server.uri()), "password".to_owned()).unwrap();
    let result = read_adt_source_for_edit(
        &client,
        EditableAdtObjectType::Class,
        " zcl_example ",
        AdtVersion::Active,
    )
    .await
    .unwrap();

    assert_eq!(result.identity.object_type, EditableAdtObjectType::Class);
    assert_eq!(result.identity.name, "ZCL_EXAMPLE");
    assert_eq!(
        result.identity.object_uri,
        "/sap/bc/adt/oo/classes/zcl_example"
    );
    assert_eq!(
        result.identity.source_uri,
        "/sap/bc/adt/oo/classes/zcl_example/source/main"
    );
    assert_eq!(result.requested_version, AdtVersion::Active);
    assert_eq!(result.snapshot.source, source);
    assert_eq!(result.snapshot.bytes, source.len());
    assert_eq!(result.snapshot.sha256, source_sha256(source));
    server.verify().await;
}

#[tokio::test]
async fn requests_inactive_namespaced_ddl_source_with_an_encoded_name() {
    let server = MockServer::start().await;
    let source = "define view entity /ACME/EXAMPLE as select from ztable { key id }";
    Mock::given(method("GET"))
        .and(path(
            "/sap/bc/adt/ddic/ddl/sources/%2facme%2fexample/source/main",
        ))
        .and(query_param("version", "inactive"))
        .respond_with(ResponseTemplate::new(200).set_body_string(source))
        .expect(1)
        .mount(&server)
        .await;

    let client = SapClient::new(&profile(server.uri()), "password".to_owned()).unwrap();
    let result = read_adt_source_for_edit(
        &client,
        EditableAdtObjectType::DdlSource,
        "/ACME/EXAMPLE",
        AdtVersion::Inactive,
    )
    .await
    .unwrap();

    assert_eq!(result.identity.name, "/ACME/EXAMPLE");
    assert_eq!(result.requested_version, AdtVersion::Inactive);
    assert_eq!(result.snapshot.source, source);
    server.verify().await;
}

#[tokio::test]
async fn rejects_an_invalid_name_before_an_http_request() {
    let client = SapClient::new(
        &profile("http://127.0.0.1:1".to_owned()),
        "password".to_owned(),
    )
    .unwrap();

    let error = read_adt_source_for_edit(
        &client,
        EditableAdtObjectType::Program,
        "ZREPORT;DELETE",
        AdtVersion::Active,
    )
    .await
    .unwrap_err();

    assert!(matches!(error, AdtSourceReadError::InvalidTarget(_)));
    assert_eq!(error.code(), "invalid_edit_object_name");
}

#[tokio::test]
async fn rejects_non_utf8_source_without_hashing_decoded_replacement_text() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/sap/bc/adt/programs/programs/zbad/source/main"))
        .and(query_param("version", "inactive"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes([0xFF, 0xFE, b'A']))
        .expect(1)
        .mount(&server)
        .await;

    let client = SapClient::new(&profile(server.uri()), "password".to_owned()).unwrap();
    let error = read_adt_source_for_edit(
        &client,
        EditableAdtObjectType::Program,
        "ZBAD",
        AdtVersion::Inactive,
    )
    .await
    .unwrap_err();

    assert!(matches!(
        error,
        AdtSourceReadError::InvalidSourceEncoding { .. }
    ));
    assert_eq!(error.code(), "edit_source_encoding_error");
    server.verify().await;
}

#[tokio::test]
async fn preserves_sap_errors_from_the_source_request() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/sap/bc/adt/oo/interfaces/zif_missing/source/main"))
        .and(query_param("version", "active"))
        .respond_with(ResponseTemplate::new(404).set_body_string("Interface does not exist"))
        .expect(1)
        .mount(&server)
        .await;

    let client = SapClient::new(&profile(server.uri()), "password".to_owned()).unwrap();
    let error = read_adt_source_for_edit(
        &client,
        EditableAdtObjectType::Interface,
        "ZIF_MISSING",
        AdtVersion::Active,
    )
    .await
    .unwrap_err();

    assert!(matches!(error, AdtSourceReadError::Sap { .. }));
    // A 404 means the name is probably wrong, so point at object search
    // rather than repeating the read that just failed.
    assert_eq!(
        error.suggested_command().as_deref(),
        Some("fractal object search ZIF_MISSING --type INTF")
    );
    assert_eq!(error.code(), "not_found");
    assert_eq!(error.status(), Some(404));
    server.verify().await;
}

#[tokio::test]
async fn reads_a_class_include_at_its_own_uri() {
    let server = MockServer::start().await;
    let source =
        "CLASS lhc_sample DEFINITION INHERITING FROM cl_abap_behavior_handler.\nENDCLASS.\n";
    Mock::given(method("GET"))
        .and(path(
            "/sap/bc/adt/oo/classes/zcl_example/includes/implementations",
        ))
        .and(query_param("version", "inactive"))
        .respond_with(ResponseTemplate::new(200).set_body_string(source))
        .expect(1)
        .mount(&server)
        .await;

    let client = SapClient::new(&profile(server.uri()), "password".to_owned()).unwrap();
    let result = read_adt_include_source_for_edit(
        &client,
        EditableAdtObjectType::Class,
        "zcl_example",
        ClassInclude::Implementations,
        AdtVersion::Inactive,
    )
    .await
    .unwrap();

    // Locked and activated through the class, so the object stays the class.
    assert_eq!(
        result.identity.object_uri,
        "/sap/bc/adt/oo/classes/zcl_example"
    );
    assert_eq!(
        result.identity.source_uri,
        "/sap/bc/adt/oo/classes/zcl_example/includes/implementations"
    );
    assert_eq!(result.identity.include, Some(ClassInclude::Implementations));
    assert_eq!(result.snapshot.sha256, source_sha256(source));
    server.verify().await;
}

#[tokio::test]
async fn a_missing_include_is_reported_as_one() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(
            "/sap/bc/adt/oo/classes/zcl_example/includes/testclasses",
        ))
        .respond_with(
            ResponseTemplate::new(404)
                .set_body_string("ZCL_EXAMPLE=========CCAU does not have any inactive version"),
        )
        .expect(1)
        .mount(&server)
        .await;

    let client = SapClient::new(&profile(server.uri()), "password".to_owned()).unwrap();
    let error = read_adt_include_source_for_edit(
        &client,
        EditableAdtObjectType::Class,
        "zcl_example",
        ClassInclude::Testclasses,
        AdtVersion::Inactive,
    )
    .await
    .unwrap_err();

    assert_eq!(error.code(), "edit_include_not_found");
    assert_eq!(
        error.suggested_command().as_deref(),
        Some("fractal object xml /sap/bc/adt/oo/classes/zcl_example")
    );
    server.verify().await;
}

#[tokio::test]
async fn a_missing_class_main_stays_an_ordinary_not_found() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/sap/bc/adt/oo/classes/zcl_example/source/main"))
        .respond_with(ResponseTemplate::new(404))
        .expect(1)
        .mount(&server)
        .await;

    let client = SapClient::new(&profile(server.uri()), "password".to_owned()).unwrap();
    let error = read_adt_include_source_for_edit(
        &client,
        EditableAdtObjectType::Class,
        "zcl_example",
        ClassInclude::Main,
        AdtVersion::Inactive,
    )
    .await
    .unwrap_err();

    assert_eq!(error.code(), "not_found");
    server.verify().await;
}

#[tokio::test]
async fn refuses_an_include_on_anything_but_a_class_before_http() {
    let client = SapClient::new(
        &profile("http://127.0.0.1:1".to_owned()),
        "password".to_owned(),
    )
    .unwrap();
    let error = read_adt_include_source_for_edit(
        &client,
        EditableAdtObjectType::Interface,
        "zif_example",
        ClassInclude::Definitions,
        AdtVersion::Inactive,
    )
    .await
    .unwrap_err();

    assert!(matches!(
        error,
        AdtSourceReadError::InvalidTarget(EditableAdtSourceTargetError::IncludeOnNonClass { .. })
    ));
    assert_eq!(error.code(), "edit_include_not_a_class");
}
