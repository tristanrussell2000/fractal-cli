//! Creating and deleting function groups, modules and includes: what is sent,
//! and what is refused before anything is.

use fractal::config::EditPolicy;
use fractal::reportable_error::ReportableError;
use fractal::sap::{
    client::SapClient,
    editable_source::EditableAdtObjectType,
    function_group_lifecycle::{PartCreation, create_function_part, delete_function_group},
};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{
        body_string, body_string_contains, method, path, query_param, query_param_is_missing,
    },
};

use crate::adt_edit_mock::AdtEditSession;

const GROUP: &str = "/sap/bc/adt/functions/groups/zsample";

const SESSION: AdtEditSession = AdtEditSession {
    sap_client: "903",
    csrf_token: "group-csrf",
    session_cookie: "SAP_SESSIONID=group-test",
    object_path: GROUP,
    source_path: "/sap/bc/adt/functions/groups/zsample/source/main",
    lock_handle: "group-lock",
};

fn policy() -> EditPolicy {
    EditPolicy::namespaces_only(&["Z*"])
}

fn group_document(version: &str, changed_by: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?><group:abapFunctionGroup xmlns:group="http://www.sap.com/adt/functions/groups" xmlns:adtcore="http://www.sap.com/adt/core" adtcore:name="ZSAMPLE" adtcore:type="FUGR/F" adtcore:version="{version}" adtcore:changedBy="{changed_by}"><adtcore:packageRef adtcore:name="ZPKG"/></group:abapFunctionGroup>"#
    )
}

async fn mount_group(server: &MockServer, staged_by: Option<&str>) {
    Mock::given(method("GET"))
        .and(path(GROUP))
        .and(query_param_is_missing("version"))
        .respond_with(
            ResponseTemplate::new(200).set_body_string(group_document("active", "DEVELOPER")),
        )
        .mount(server)
        .await;
    let (version, author) =
        staged_by.map_or(("active", "DEVELOPER"), |author| ("inactive", author));
    Mock::given(method("GET"))
        .and(path(GROUP))
        .and(query_param("version", "inactive"))
        .respond_with(ResponseTemplate::new(200).set_body_string(group_document(version, author)))
        .mount(server)
        .await;
}

fn activation() -> Mock {
    Mock::given(method("POST"))
        .and(path("/sap/bc/adt/activation"))
        .and(body_string_contains(r#"adtcore:uri="/sap/bc/adt/functions/groups/zsample""#))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<?xml version="1.0" encoding="utf-8"?><chkl:messages xmlns:chkl="http://www.sap.com/abapxml/checklist"/>"#,
        ))
}

fn part(object_type: EditableAdtObjectType, name: &str) -> PartCreation {
    PartCreation {
        object_type,
        name: name.to_owned(),
        group: Some("zsample".to_owned()),
        package: None,
        description: "Sample".to_owned(),
        transport: None,
    }
}

#[tokio::test]
async fn a_module_is_created_in_its_group_and_its_groups_package_without_activating() {
    let server = MockServer::start().await;
    SESSION.mount_csrf_session(&server).await;
    mount_group(&server, None).await;
    Mock::given(method("POST"))
        .and(path(format!("{GROUP}/fmodules")))
        .and(body_string(format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><fmodule:abapFunctionModule xmlns:fmodule="http://www.sap.com/adt/functions/fmodules" xmlns:adtcore="http://www.sap.com/adt/core" adtcore:description="Sample" adtcore:name="Z_SAMPLE_READ" adtcore:type="FUGR/FF"><adtcore:containerRef adtcore:name="ZSAMPLE" adtcore:type="FUGR/F" adtcore:uri="{GROUP}"/></fmodule:abapFunctionModule>"#
        )))
        .respond_with(ResponseTemplate::new(201))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{GROUP}/fmodules/z_sample_read")))
        .respond_with(ResponseTemplate::new(200).set_body_string("<fmodule:abapFunctionModule/>"))
        .expect(1)
        .mount(&server)
        .await;
    activation().expect(0).mount(&server).await;

    let mut client = SapClient::new(
        &SESSION.profile(server.uri(), &["Z*"]),
        "password".to_owned(),
    )
    .unwrap();
    let created = create_function_part(
        &mut client,
        &policy(),
        &part(EditableAdtObjectType::FunctionModule, "z_sample_read"),
    )
    .await
    .unwrap();

    assert_eq!(created.result.package, "ZPKG");
    assert_eq!(created.main_program_activated, None);
    server.verify().await;
}

#[tokio::test]
async fn a_new_group_include_is_listed_by_activating_the_groups_main_program() {
    let server = MockServer::start().await;
    SESSION.mount_csrf_session(&server).await;
    mount_group(&server, None).await;
    Mock::given(method("POST"))
        .and(path(format!("{GROUP}/includes")))
        .and(body_string_contains(
            r#"adtcore:name="LZSAMPLEF01" adtcore:type="FUGR/I""#,
        ))
        .respond_with(ResponseTemplate::new(201))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{GROUP}/includes/lzsamplef01")))
        .respond_with(
            ResponseTemplate::new(200).set_body_string("<finclude:abapFunctionGroupInclude/>"),
        )
        .expect(1)
        .mount(&server)
        .await;
    activation().expect(1).mount(&server).await;
    Mock::given(method("GET"))
        .and(path("/sap/bc/adt/activation/inactiveobjects"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<ioc:inactiveObjects xmlns:ioc="http://www.sap.com/abapxml/inactiveCtsObjects"/>"#,
        ))
        .mount(&server)
        .await;

    let mut client = SapClient::new(
        &SESSION.profile(server.uri(), &["Z*"]),
        "password".to_owned(),
    )
    .unwrap();
    let created = create_function_part(
        &mut client,
        &policy(),
        &part(EditableAdtObjectType::Include, "lzsamplef01"),
    )
    .await
    .unwrap();

    assert_eq!(
        created.result.identity.object_uri,
        format!("{GROUP}/includes/lzsamplef01")
    );
    assert_eq!(created.main_program_activated.as_deref(), Some("ZSAMPLE"));
    server.verify().await;
}

#[tokio::test]
async fn no_include_is_created_while_another_user_has_the_main_program_staged() {
    let server = MockServer::start().await;
    mount_group(&server, Some("COLLEAGUE")).await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(201))
        .expect(0)
        .mount(&server)
        .await;

    let mut client = SapClient::new(
        &SESSION.profile(server.uri(), &["Z*"]),
        "password".to_owned(),
    )
    .unwrap();
    let error = create_function_part(
        &mut client,
        &policy(),
        &part(EditableAdtObjectType::Include, "lzsamplef01"),
    )
    .await
    .err()
    .unwrap();

    assert_eq!(error.report().code, "function_group_main_program_staged");
    assert!(error.to_string().contains("COLLEAGUE"));
    server.verify().await;
}

#[tokio::test]
async fn an_include_not_named_for_its_group_is_refused_before_creating() {
    let server = MockServer::start().await;
    mount_group(&server, None).await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(201))
        .expect(0)
        .mount(&server)
        .await;

    let mut client = SapClient::new(
        &SESSION.profile(server.uri(), &["Z*"]),
        "password".to_owned(),
    )
    .unwrap();
    let error = create_function_part(
        &mut client,
        &policy(),
        &part(EditableAdtObjectType::Include, "lzotherf01"),
    )
    .await
    .err()
    .unwrap();

    assert_eq!(error.report().code, "function_group_include_name");
    server.verify().await;
}

fn structure(parts: &str) -> String {
    format!(
        r#"<abapsource:objectStructureElement xmlns:abapsource="http://www.sap.com/adt/abapsource" xmlns:adtcore="http://www.sap.com/adt/core" xmlns:atom="http://www.w3.org/2005/Atom" adtcore:name="ZSAMPLE" adtcore:type="FUGR/F">
<abapsource:objectStructureElement adtcore:name="LZSAMPLETOP" adtcore:type="FUGR/I"><atom:link rel="http://www.sap.com/adt/relations/source/definitionIdentifier" href="{GROUP}/includes/lzsampletop/source/main"/></abapsource:objectStructureElement>
<abapsource:objectStructureElement adtcore:name="LZSAMPLEUXX" adtcore:type="FUGR/I"><atom:link rel="http://www.sap.com/adt/relations/source/definitionIdentifier" href="{GROUP}/includes/lzsampleuxx/source/main"/></abapsource:objectStructureElement>
{parts}</abapsource:objectStructureElement>"#
    )
}

async fn mount_group_contents(server: &MockServer, parts: &str, top: &str) {
    Mock::given(method("GET"))
        .and(path(format!("{GROUP}/objectstructure")))
        .and(query_param("version", "inactive"))
        .respond_with(ResponseTemplate::new(200).set_body_string(structure(parts)))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{GROUP}/includes/lzsampletop/source/main")))
        .and(query_param("version", "inactive"))
        .respond_with(ResponseTemplate::new(200).set_body_string(top.to_owned()))
        .mount(server)
        .await;
}

const POOL_ONLY: &str =
    "FUNCTION-POOL zsample.                 \"MESSAGE-ID ..\n\n* INCLUDE LZSAMPLED...\n";

#[tokio::test]
async fn a_group_with_a_module_left_is_not_deleted_or_locked() {
    let server = MockServer::start().await;
    mount_group(&server, None).await;
    mount_group_contents(
        &server,
        &format!(r#"<abapsource:objectStructureElement adtcore:name="Z_SAMPLE_READ" adtcore:type="FUGR/FF"><atom:link rel="http://www.sap.com/adt/relations/source/definitionIdentifier" href="{GROUP}/fmodules/z_sample_read/source/main"/></abapsource:objectStructureElement>"#),
        POOL_ONLY,
    )
    .await;
    SESSION
        .lock_request(None)
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;

    let mut client = SapClient::new(
        &SESSION.profile(server.uri(), &["Z*"]),
        "password".to_owned(),
    )
    .unwrap();
    let error = delete_function_group(&mut client, &policy(), "zsample", None, false)
        .await
        .unwrap_err();

    assert_eq!(error.report().code, "function_group_not_empty");
    assert!(error.to_string().contains("FUNC:Z_SAMPLE_READ"));
    server.verify().await;
}

#[tokio::test]
async fn a_group_whose_top_declares_data_is_not_deleted() {
    let server = MockServer::start().await;
    mount_group(&server, None).await;
    mount_group_contents(
        &server,
        "",
        "FUNCTION-POOL zsample.\nDATA gv_count TYPE i.\n",
    )
    .await;
    SESSION
        .lock_request(None)
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;

    let mut client = SapClient::new(
        &SESSION.profile(server.uri(), &["Z*"]),
        "password".to_owned(),
    )
    .unwrap();
    let error = delete_function_group(&mut client, &policy(), "zsample", None, false)
        .await
        .unwrap_err();

    assert_eq!(error.report().code, "function_group_top_has_code");
    server.verify().await;
}

#[tokio::test]
async fn an_empty_group_is_deleted_under_its_lock_and_proven_gone() {
    let server = MockServer::start().await;
    SESSION.mount_csrf_session(&server).await;
    mount_group_contents(&server, "", POOL_ONLY).await;
    // Found before the delete, gone after it.
    Mock::given(method("GET"))
        .and(path(GROUP))
        .and(query_param_is_missing("version"))
        .respond_with(
            ResponseTemplate::new(200).set_body_string(group_document("active", "DEVELOPER")),
        )
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(GROUP))
        .and(query_param("version", "active"))
        .respond_with(
            ResponseTemplate::new(200).set_body_string(group_document("active", "DEVELOPER")),
        )
        .mount(&server)
        .await;
    SESSION.mount_lock(&server, None).await;
    Mock::given(method("DELETE"))
        .and(path(GROUP))
        .and(query_param("lockHandle", "group-lock"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    SESSION
        .mount_unlock(&server, ResponseTemplate::new(200))
        .await;
    Mock::given(method("GET"))
        .and(path(GROUP))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;

    let mut client = SapClient::new(
        &SESSION.profile(server.uri(), &["Z*"]),
        "password".to_owned(),
    )
    .unwrap();
    let deleted = delete_function_group(&mut client, &policy(), "zsample", None, false)
        .await
        .unwrap();

    assert!(deleted.deleted);
    assert!(!deleted.name_still_locked);
    server.verify().await;
}
