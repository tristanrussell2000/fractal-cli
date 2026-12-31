//! `object grep`: which sources are read, and what a search that could not
//! read everything says about itself.

use fractal::{
    config::Profile,
    sap::{
        adt_version::AdtVersion,
        client::SapClient,
        source_grep::{GrepTarget, Pattern, grep_objects, package_targets},
    },
};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path, query_param},
};

const CLASS: &str = "/sap/bc/adt/oo/classes/zbp_sample";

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

fn pattern(term: &str) -> Pattern {
    Pattern::new(&[term.to_owned()], false, false).unwrap()
}

/// A class document listing `main` and `implementations` only.
fn class_document() -> String {
    String::from(
        r#"<?xml version="1.0" encoding="utf-8"?><class:abapClass xmlns:class="http://www.sap.com/adt/oo/classes" xmlns:adtcore="http://www.sap.com/adt/core" adtcore:name="ZBP_SAMPLE" adtcore:version="active"><class:include class:includeType="implementations" adtcore:version="active" class:sourceUri="includes/implementations"/><class:include class:includeType="main" adtcore:version="active" class:sourceUri="source/main"/></class:abapClass>"#,
    )
}

async fn mount(server: &MockServer, at: &str, body: &str) {
    Mock::given(method("GET"))
        .and(path(at))
        .and(query_param("version", "active"))
        .respond_with(ResponseTemplate::new(200).set_body_string(body))
        .expect(1)
        .mount(server)
        .await;
}

#[tokio::test]
async fn a_class_is_searched_in_the_includes_its_document_lists_and_no_others() {
    let server = MockServer::start().await;
    mount(&server, CLASS, &class_document()).await;
    mount(
        &server,
        &format!("{CLASS}/source/main"),
        "CLASS zbp_sample DEFINITION PUBLIC ABSTRACT FOR BEHAVIOR OF zi_sample.\r\nENDCLASS.\r\n",
    )
    .await;
    mount(
        &server,
        &format!("{CLASS}/includes/implementations"),
        "CLASS lhc_item IMPLEMENTATION.\r\n  METHOD lock.\r\n    \" InProcessByUser is set here\r\n    x-inprocessbyuser = sy-uname.\r\n  ENDMETHOD.\r\nENDCLASS.\r\n",
    )
    .await;
    let client = SapClient::new(&profile(server.uri()), "password".to_owned()).unwrap();

    let result = grep_objects(
        &client,
        vec![GrepTarget::from_uri(CLASS).unwrap()],
        &pattern("inprocessbyuser"),
        AdtVersion::Active,
        0,
    )
    .await;

    assert_eq!(result.sources_read, 2);
    assert!(result.skipped.is_empty());
    assert_eq!(result.found.len(), 1);
    let found = &result.found[0];
    assert_eq!(found.include.unwrap().as_str(), "implementations");
    assert_eq!(
        found
            .matches
            .iter()
            .map(|found| (found.line, found.block.as_deref(), found.comment))
            .collect::<Vec<_>>(),
        [
            (3, Some("METHOD LHC_ITEM=>LOCK"), true),
            (4, Some("METHOD LHC_ITEM=>LOCK"), false),
        ]
    );
    server.verify().await;
}

#[tokio::test]
async fn a_source_that_cannot_be_read_is_reported_and_the_rest_still_searched() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(
            "/sap/bc/adt/programs/programs/zsample_gone/source/main",
        ))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    mount(
        &server,
        "/sap/bc/adt/ddic/ddl/sources/zi_sample/source/main",
        "define view entity ZI_Sample as select from zsample { key id, status }",
    )
    .await;
    let client = SapClient::new(&profile(server.uri()), "password".to_owned()).unwrap();

    let result = grep_objects(
        &client,
        vec![
            GrepTarget::from_uri("/sap/bc/adt/programs/programs/zsample_gone").unwrap(),
            GrepTarget::from_uri("/sap/bc/adt/ddic/ddl/sources/zi_sample").unwrap(),
        ],
        &pattern("status"),
        AdtVersion::Active,
        0,
    )
    .await;

    assert_eq!(result.objects_searched, 2);
    assert_eq!(result.found.len(), 1);
    assert_eq!(result.found[0].target.name, "ZI_SAMPLE");
    assert_eq!(result.skipped.len(), 1);
    assert_eq!(result.skipped[0].name, "ZSAMPLE_GONE");
    assert!(result.skipped[0].reason.contains("could not be read"));
}

#[tokio::test]
async fn a_package_search_reads_groups_and_includes_and_skips_unread_code() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/sap/bc/adt/core/discovery"))
        .respond_with(ResponseTemplate::new(200).insert_header("x-csrf-token", "csrf"))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/sap/bc/adt/repository/nodestructure"))
        .and(query_param("parent_name", "ZSAMPLE"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            "<response><TREE_CONTENT>\
             <NODE><OBJECT_TYPE>FUGR/F</OBJECT_TYPE><OBJECT_NAME>ZSAMPLE_FG</OBJECT_NAME><OBJECT_URI>/sap/bc/adt/functions/groups/zsample_fg</OBJECT_URI></NODE>\
             <NODE><OBJECT_TYPE>PROG/I</OBJECT_TYPE><OBJECT_NAME>ZSAMPLE_TOP</OBJECT_NAME><OBJECT_URI>/sap/bc/adt/programs/includes/zsample_top</OBJECT_URI></NODE>\
             <NODE><OBJECT_TYPE>ENHO/XH</OBJECT_TYPE><OBJECT_NAME>ZSAMPLE_ENH</OBJECT_NAME><OBJECT_URI>/sap/bc/adt/enhancements/enhoxh/zsample_enh</OBJECT_URI></NODE>\
             <NODE><OBJECT_TYPE>G4BA</OBJECT_TYPE><OBJECT_NAME>ZSAMPLE_G4</OBJECT_NAME><OBJECT_URI>/sap/bc/adt/whatever/zsample_g4</OBJECT_URI></NODE>\
             <NODE><OBJECT_TYPE>DTEL/DE</OBJECT_TYPE><OBJECT_NAME>ZSAMPLE_STATUS</OBJECT_NAME><OBJECT_URI>/sap/bc/adt/ddic/dataelements/zsample_status</OBJECT_URI></NODE>\
             <NODE><OBJECT_TYPE>BDEF/BDO</OBJECT_TYPE><OBJECT_NAME>ZI_SAMPLE</OBJECT_NAME><OBJECT_URI>/sap/bc/adt/bo/behaviordefinitions/zi_sample</OBJECT_URI></NODE>\
             </TREE_CONTENT></response>",
        ))
        .mount(&server)
        .await;
    mount(
        &server,
        "/sap/bc/adt/bo/behaviordefinitions/zi_sample/source/main",
        "managed implementation in class zbp_sample unique;\ndefine behavior for ZI_Sample\nlock master\n{ field ( readonly ) Status; }",
    )
    .await;
    mount(
        &server,
        "/sap/bc/adt/functions/groups/zsample_fg/objectstructure",
        r#"<abapsource:objectStructureElement xmlns:abapsource="http://www.sap.com/adt/abapsource" xmlns:adtcore="http://www.sap.com/adt/core" xmlns:atom="http://www.w3.org/2005/Atom" adtcore:name="ZSAMPLE_FG" adtcore:type="FUGR/F"><abapsource:objectStructureElement adtcore:name="Z_SAMPLE_SET_STATUS" adtcore:type="FUGR/FF"><atom:link rel="http://www.sap.com/adt/relations/source/definitionIdentifier" href="/sap/bc/adt/functions/groups/zsample_fg/fmodules/z_sample_set_status/source/main"/></abapsource:objectStructureElement><abapsource:objectStructureElement adtcore:name="LZSAMPLE_FGTOP" adtcore:type="FUGR/I"><atom:link rel="http://www.sap.com/adt/relations/source/definitionIdentifier" href="/sap/bc/adt/functions/groups/zsample_fg/includes/lzsample_fgtop/source/main"/></abapsource:objectStructureElement></abapsource:objectStructureElement>"#,
    )
    .await;
    mount(
        &server,
        "/sap/bc/adt/functions/groups/zsample_fg/fmodules/z_sample_set_status/source/main",
        "FUNCTION z_sample_set_status\n  IMPORTING iv_status TYPE c.\nENDFUNCTION.",
    )
    .await;
    mount(
        &server,
        "/sap/bc/adt/functions/groups/zsample_fg/includes/lzsample_fgtop/source/main",
        "FUNCTION-POOL zsample_fg.",
    )
    .await;
    mount(
        &server,
        "/sap/bc/adt/programs/includes/zsample_top/source/main",
        "DATA gv_status TYPE c.",
    )
    .await;
    let mut client = SapClient::new(&profile(server.uri()), "password".to_owned()).unwrap();

    let (targets, failed) = package_targets(&mut client, "zsample").await.unwrap();
    let result = grep_objects(&client, targets, &pattern("status"), AdtVersion::Active, 0).await;

    assert!(failed.is_empty());
    assert_eq!(result.objects_searched, 4);
    assert_eq!(
        result
            .found
            .iter()
            .map(|found| (
                found.target.kind.as_str(),
                found.target.name.as_str(),
                found.matches[0].line
            ))
            .collect::<Vec<_>>(),
        [
            ("BDEF", "ZI_SAMPLE", 4),
            ("INCL", "ZSAMPLE_TOP", 1),
            ("FUNC", "Z_SAMPLE_SET_STATUS", 1),
        ]
    );
    assert_eq!(result.without_source.get("DTEL"), Some(&1));
    assert_eq!(result.without_source.get("G4BA"), Some(&1));
    assert_eq!(
        result
            .skipped
            .iter()
            .map(|skipped| (skipped.kind.as_str(), skipped.reason.as_str()))
            .collect::<Vec<_>>(),
        [("ENHO/XH", "enhancements are not searched")]
    );
}

#[tokio::test]
async fn reads_run_four_at_a_time() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string("WRITE 'x'.")
                .set_delay(std::time::Duration::from_millis(300)),
        )
        .mount(&server)
        .await;
    let client = SapClient::new(&profile(server.uri()), "password".to_owned()).unwrap();
    let targets = (0..8)
        .map(|index| {
            GrepTarget::from_uri(&format!("/sap/bc/adt/programs/programs/zsample_{index}")).unwrap()
        })
        .collect();

    let started = std::time::Instant::now();
    let result = grep_objects(&client, targets, &pattern("write"), AdtVersion::Active, 0).await;
    let elapsed = started.elapsed();

    assert_eq!(result.found.len(), 8);
    assert!(
        elapsed >= std::time::Duration::from_millis(600),
        "more than four at once: {elapsed:?}"
    );
    assert!(
        elapsed < std::time::Duration::from_millis(1500),
        "not concurrent: {elapsed:?}"
    );
}
