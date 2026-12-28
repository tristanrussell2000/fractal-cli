//! `object compare`: what counts as a difference between two systems' copies.

use fractal::{
    config::Profile,
    sap::{
        adt_version::AdtVersion,
        client::SapClient,
        object_compare::{ObjectComparison, Side, Verdict, compare_objects},
        source_grep::GrepTarget,
    },
};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path},
};

const CLASS: &str = "/sap/bc/adt/oo/classes/zcl_sample";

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

fn class_document(includes: &[&str]) -> String {
    let includes: String = includes
        .iter()
        .map(|include| format!(r#"<class:include class:includeType="{include}"/>"#))
        .collect();
    format!(
        r#"<class:abapClass xmlns:class="http://www.sap.com/adt/oo/classes" xmlns:adtcore="http://www.sap.com/adt/core">{includes}</class:abapClass>"#
    )
}

async fn compare_one(
    sides: [&Side<'_>; 2],
    target: GrepTarget,
    version: AdtVersion,
) -> Result<ObjectComparison, fractal::sap::object_compare::ObjectCompareError> {
    Ok(compare_objects(sides, vec![target], version)
        .await?
        .remove(0))
}

async fn serve(server: &MockServer, at: &str, body: &str) {
    Mock::given(method("GET"))
        .and(path(at))
        .respond_with(ResponseTemplate::new(200).set_body_string(body))
        .mount(server)
        .await;
}

#[tokio::test]
async fn a_class_compares_include_by_include_and_names_what_one_side_lacks() {
    let (dev, qas) = (MockServer::start().await, MockServer::start().await);
    serve(
        &dev,
        CLASS,
        &class_document(&["main", "implementations", "testclasses"]),
    )
    .await;
    serve(&qas, CLASS, &class_document(&["main", "implementations"])).await;
    let main = format!("{CLASS}/source/main");
    serve(&dev, &main, "CLASS zcl_sample DEFINITION.\r\nENDCLASS.\r\nCLASS zcl_sample IMPLEMENTATION.\r\nENDCLASS.").await;
    serve(
        &qas,
        &main,
        "CLASS zcl_sample DEFINITION.\nENDCLASS.\n\n\nCLASS ZCL_SAMPLE IMPLEMENTATION.\nENDCLASS.",
    )
    .await;
    let implementations = format!("{CLASS}/includes/implementations");
    serve(
        &dev,
        &implementations,
        "CLASS lcl IMPLEMENTATION.\n  METHOD m.\n    WRITE 'new'.\n  ENDMETHOD.\nENDCLASS.",
    )
    .await;
    serve(
        &qas,
        &implementations,
        "CLASS lcl IMPLEMENTATION.\n  METHOD m.\n    WRITE 'old'.\n  ENDMETHOD.\nENDCLASS.",
    )
    .await;
    serve(&dev, &format!("{CLASS}/includes/testclasses"), "\"tests").await;
    let (dev_client, qas_client) = (client(&dev), client(&qas));
    let sides = [
        Side {
            profile: "DEV",
            sap: &dev_client,
        },
        Side {
            profile: "QAS",
            sap: &qas_client,
        },
    ];

    let compared = compare_one(
        [&sides[0], &sides[1]],
        GrepTarget::from_uri(CLASS).unwrap(),
        AdtVersion::Active,
    )
    .await
    .unwrap();

    assert_eq!(compared.verdict, Verdict::Missing);
    let parts: Vec<(&str, Verdict, Option<usize>)> = compared
        .parts
        .iter()
        .map(|part| (part.part.as_str(), part.verdict, part.missing_on))
        .collect();
    assert_eq!(
        parts,
        [
            ("main", Verdict::LayoutOnly, None),
            ("implementations", Verdict::Different, None),
            ("testclasses", Verdict::Missing, Some(1)),
        ]
    );
    let diff = compared.parts[1].diff.as_deref().unwrap();
    assert!(
        diff.contains("--- DEV:CLAS:ZCL_SAMPLE implementations"),
        "{diff}"
    );
    assert!(diff.contains("-    WRITE 'new'."), "{diff}");
    assert!(diff.contains("+    WRITE 'old'."), "{diff}");
}

#[tokio::test]
async fn a_data_element_compares_its_document_without_bookkeeping() {
    let (dev, qas) = (MockServer::start().await, MockServer::start().await);
    let at = "/sap/bc/adt/ddic/dataelements/zsample_status";
    let document = |changed: &str, language: &str| {
        format!(
            r#"<blue:wbobj xmlns:blue="b" xmlns:adtcore="http://www.sap.com/adt/core" adtcore:changedAt="{changed}" adtcore:abapLanguageVersion="{language}" adtcore:name="ZSAMPLE_STATUS"><atom:link xmlns:atom="http://www.w3.org/2005/Atom" href="x" rel="y"/><dtel:typeName xmlns:dtel="d">ZSAMPLE_STATUS</dtel:typeName></blue:wbobj>"#
        )
    };
    serve(&dev, at, &document("2026-12-01T10:00:00Z", "0")).await;
    serve(&qas, at, &document("2026-12-02T08:30:00Z", "standard")).await;
    let (dev_client, qas_client) = (client(&dev), client(&qas));
    let sides = [
        Side {
            profile: "DEV",
            sap: &dev_client,
        },
        Side {
            profile: "QAS",
            sap: &qas_client,
        },
    ];

    let compared = compare_one(
        [&sides[0], &sides[1]],
        GrepTarget::from_uri(at).unwrap(),
        AdtVersion::Active,
    )
    .await
    .unwrap();

    assert_eq!(compared.verdict, Verdict::LayoutOnly);
    assert_eq!(compared.parts[0].part, "document");
    assert_eq!(
        compared.parts[0].ignored,
        ["adtcore:changedAt", "adtcore:abapLanguageVersion"]
    );
}

#[tokio::test]
async fn an_object_the_other_system_lacks_is_missing_there_not_an_error() {
    let (dev, qas) = (MockServer::start().await, MockServer::start().await);
    let at = "/sap/bc/adt/ddic/ddl/sources/zi_sample";
    serve(
        &dev,
        &format!("{at}/source/main"),
        "define view entity ZI_Sample",
    )
    .await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&qas)
        .await;
    let (dev_client, qas_client) = (client(&dev), client(&qas));
    let sides = [
        Side {
            profile: "DEV",
            sap: &dev_client,
        },
        Side {
            profile: "QAS",
            sap: &qas_client,
        },
    ];

    let compared = compare_one(
        [&sides[0], &sides[1]],
        GrepTarget::from_uri(at).unwrap(),
        AdtVersion::Active,
    )
    .await
    .unwrap();

    assert_eq!(compared.verdict, Verdict::Missing);
    assert_eq!(compared.parts[0].missing_on, Some(1));
}

#[tokio::test]
async fn a_structure_named_as_a_table_is_found_where_a_system_keeps_structures() {
    let (dev, qas) = (MockServer::start().await, MockServer::start().await);
    let source = "define structure zsample_s { id : abap.char(10); }";
    serve(
        &dev,
        "/sap/bc/adt/ddic/structures/zsample_s/source/main",
        source,
    )
    .await;
    serve(
        &qas,
        "/sap/bc/adt/ddic/tables/zsample_s/source/main",
        source,
    )
    .await;
    let (dev_client, qas_client) = (client(&dev), client(&qas));
    let sides = [
        Side {
            profile: "DEV",
            sap: &dev_client,
        },
        Side {
            profile: "QAS",
            sap: &qas_client,
        },
    ];

    let compared = compare_one(
        [&sides[0], &sides[1]],
        GrepTarget::from_uri("/sap/bc/adt/ddic/tables/zsample_s").unwrap(),
        AdtVersion::Active,
    )
    .await
    .unwrap();

    assert_eq!(compared.verdict, Verdict::Identical);
}
