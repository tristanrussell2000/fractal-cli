//! Roles and users, read from their tables.

use fractal::{
    config::Profile,
    reportable_error::ReportableError,
    sap::{
        client::SapClient,
        roles::{FieldCondition, find_roles, show_role, show_user},
    },
};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{body_string_contains, header, method, path},
};

use super::table_preview::{FREESTYLE_PATH, preview};

const TODAY: &str = "20261227";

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

/// Answers the statement containing `text` with `body`; earlier mounts win.
/// SAP gets the statement broken into lines at each clause, so `text` stays
/// within one.
async fn answer(server: &MockServer, text: &str, body: String) {
    Mock::given(method("POST"))
        .and(path(FREESTYLE_PATH))
        .and(body_string_contains(text))
        .respond_with(ResponseTemplate::new(200).set_body_string(body))
        .mount(server)
        .await;
}

#[tokio::test]
async fn a_role_resolves_its_org_levels_and_marks_users_out_of_date() {
    let server = MockServer::start().await;
    answer(
        &server,
        "agr_define",
        preview(
            &["AGR_NAME", "PARENT_AGR"],
            &[vec!["ZSAMPLE_ROLE", "ZSAMPLE_MASTER"]],
        ),
    )
    .await;
    answer(
        &server,
        "agr_texts",
        preview(
            &["AGR_NAME", "SPRAS", "TEXT"],
            &[
                vec!["ZSAMPLE_ROLE", "D", "Beispiel"],
                vec!["ZSAMPLE_ROLE", "E", "Sample"],
            ],
        ),
    )
    .await;
    answer(&server, "SELECT child_agr", preview(&["CHILD_AGR"], &[])).await;
    answer(
        &server,
        "child_agr = 'ZSAMPLE_ROLE'",
        preview(&["AGR_NAME"], &[vec!["ZSAMPLE_COMPOSITE"]]),
    )
    .await;
    answer(
        &server,
        "agr_users",
        preview(
            &["UNAME", "FROM_DAT", "TO_DAT", "COL_FLAG"],
            &[
                vec!["DEVELOPER", "20260101", "99991231", ""],
                vec!["LEAVER", "20250101", "20251231", "X"],
            ],
        ),
    )
    .await;
    answer(
        &server,
        "agr_1252",
        preview(
            &["AGR_NAME", "VARBL", "LOW", "HIGH"],
            &[vec!["ZSAMPLE_ROLE", "$BUKRS", "1000", ""]],
        ),
    )
    .await;
    answer(
        &server,
        "agr_1251",
        preview(
            &["OBJECT", "AUTH", "FIELD", "LOW", "HIGH"],
            &[
                vec!["F_BKPF_BUK", "T-SAMPLE00", "ACTVT", "03", ""],
                vec!["F_BKPF_BUK", "T-SAMPLE00", "BUKRS", "$BUKRS", ""],
                vec!["F_BKPF_BUK", "T-SAMPLE00", "ACTVT", "01", "02"],
            ],
        ),
    )
    .await;

    let role = show_role(&mut client(&server).await, "zsample_role", TODAY)
        .await
        .unwrap();

    assert_eq!(role.description.as_deref(), Some("Sample"));
    assert_eq!(role.derived_from.as_deref(), Some("ZSAMPLE_MASTER"));
    assert_eq!(role.in_composites, vec!["ZSAMPLE_COMPOSITE"]);
    assert!(role.users[0].active);
    assert!(!role.users[1].active);
    assert!(role.users[1].through_composite);
    let fields = &role.authorizations[0].fields;
    assert_eq!(fields[0].values, vec!["03", "01..02"]);
    assert_eq!(fields[1].values, vec!["1000"]);
    assert_eq!(fields[1].org_level.as_deref(), Some("$BUKRS"));
}

#[tokio::test]
async fn an_unknown_role_says_so() {
    let server = MockServer::start().await;
    answer(
        &server,
        "agr_define",
        preview(&["AGR_NAME", "PARENT_AGR"], &[]),
    )
    .await;

    let error = show_role(&mut client(&server).await, "ZNOPE", TODAY)
        .await
        .unwrap_err();

    assert_eq!(error.code(), "role_not_found");
}

#[tokio::test]
async fn find_needs_every_condition_in_the_same_authorization() {
    let server = MockServer::start().await;
    // ZROLE_A allows both in one authorization; ZROLE_B only across two.
    let candidates = preview(
        &["AGR_NAME", "AUTH", "FIELD", "LOW", "HIGH"],
        &[
            vec!["ZROLE_A", "A1", "ACTVT", "*", ""],
            vec!["ZROLE_A", "A1", "TABLE", "ZSAMPLE*", ""],
            vec!["ZROLE_B", "B1", "ACTVT", "03", ""],
            vec!["ZROLE_B", "B2", "TABLE", "ZSAMPLE_T", ""],
        ],
    );
    answer(
        &server,
        "agr_users",
        preview(&["AGR_NAME", "USERS"], &[vec!["ZROLE_A", "4"]]),
    )
    .await;
    answer(
        &server,
        "agr_texts",
        preview(&["AGR_NAME", "SPRAS", "TEXT"], &[]),
    )
    .await;
    answer(
        &server,
        "agr_1252",
        preview(&["AGR_NAME", "VARBL", "LOW", "HIGH"], &[]),
    )
    .await;
    answer(
        &server,
        "SELECT agr_name, object, auth",
        preview(
            &["AGR_NAME", "OBJECT", "AUTH", "FIELD", "LOW", "HIGH"],
            &[
                vec!["ZROLE_A", "S_TABU_NAM", "A1", "ACTVT", "*", ""],
                vec!["ZROLE_A", "S_TABU_NAM", "A1", "TABLE", "ZSAMPLE*", ""],
            ],
        ),
    )
    .await;
    answer(&server, "agr_1251", candidates).await;

    let (roles, truncated) = find_roles(
        &mut client(&server).await,
        "S_TABU_NAM",
        &[
            FieldCondition::parse("ACTVT=03").unwrap(),
            FieldCondition::parse("TABLE=ZSAMPLE_T").unwrap(),
        ],
        None,
        TODAY,
    )
    .await
    .unwrap();

    assert!(!truncated);
    assert_eq!(roles.len(), 1);
    assert_eq!(roles[0].name, "ZROLE_A");
    assert_eq!(roles[0].active_users, 4);
    assert_eq!(roles[0].authorizations[0].auth, "A1");
}

#[tokio::test]
async fn a_user_reads_without_the_password_columns() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(FREESTYLE_PATH))
        .and(body_string_contains("usr02"))
        .respond_with(ResponseTemplate::new(200).set_body_string(preview(
            &[
                "BNAME", "USTYP", "CLASS", "UFLAG", "GLTGV", "GLTGB", "TRDAT", "LTIME",
            ],
            &[vec![
                "DEVELOPER",
                "A",
                "",
                "128",
                "00000000",
                "20271231",
                "20261226",
                "081500",
            ]],
        )))
        .expect(1)
        .mount(&server)
        .await;
    answer(
        &server,
        "agr_users",
        preview(
            &["AGR_NAME", "FROM_DAT", "TO_DAT", "COL_FLAG"],
            &[vec!["ZSAMPLE_ROLE", "20260101", "99991231", ""]],
        ),
    )
    .await;

    let user = show_user(&mut client(&server).await, "developer", TODAY)
        .await
        .unwrap();

    assert_eq!(user.user_type, "dialog");
    assert_eq!(user.locks, vec!["locked after too many failed logons"]);
    assert_eq!(user.valid_from, None);
    assert_eq!(user.valid_to.as_deref(), Some("2027-12-31"));
    assert_eq!(user.last_logon.as_deref(), Some("2026-12-26 08:15:00"));
    assert!(user.roles[0].active);
    let statement = server
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .map(|request| String::from_utf8_lossy(&request.body).to_ascii_lowercase())
        .find(|body| body.contains("usr02"))
        .unwrap();
    assert!(
        !statement.contains("bcode") && !statement.contains("passcode") && !statement.contains('*')
    );
}
