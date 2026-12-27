//! `--raw`: stdout holds the source alone, whatever else there is to say.

use std::process::Output;

use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path},
};

/// `--output json edit read --raw` as its own process, with `response` as the class's source.
async fn read_raw(response: ResponseTemplate) -> Output {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/sap/bc/adt/oo/classes/zbp_sample/source/main"))
        .respond_with(response)
        .mount(&server)
        .await;
    run_on(
        &server,
        &[
            "--output",
            "json",
            "edit",
            "read",
            "--raw",
            "--type",
            "CLAS",
            "--name",
            "ZBP_SAMPLE",
        ],
    )
}

/// `args` as their own process, logged in to `server`.
fn run_on(server: &MockServer, args: &[&str]) -> Output {
    let home = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        std::process::Command::new(env!("CARGO_BIN_EXE_fractal"))
            .args(args)
            .env("HOME", home.path())
            .env("XDG_CONFIG_HOME", home.path())
            .env_remove("FRACTAL_PROFILE")
            .output()
            .unwrap()
    };
    let login = run(&[
        "auth",
        "login",
        "TEST",
        "--url",
        &server.uri(),
        "--client",
        "100",
        "--username",
        "developer",
        "--password-command",
        "echo password",
        "--default",
    ]);
    assert!(login.status.success(), "{login:?}");
    run(args)
}

#[tokio::test]
async fn a_raw_query_prints_the_rows_alone_and_says_on_stderr_that_more_follow() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).insert_header("x-csrf-token", "token"))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/sap/bc/adt/datapreview/freestyle"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<dataPreview:tableData xmlns:dataPreview="http://www.sap.com/adt/dataPreview"><dataPreview:totalRows>3</dataPreview:totalRows><dataPreview:columns><dataPreview:metadata dataPreview:name="NAME" dataPreview:type="C"/><dataPreview:dataSet><dataPreview:data>A</dataPreview:data><dataPreview:data>B</dataPreview:data></dataPreview:dataSet></dataPreview:columns><dataPreview:columns><dataPreview:metadata dataPreview:name="N" dataPreview:type="8"/><dataPreview:dataSet><dataPreview:data>269 </dataPreview:data><dataPreview:data>5-</dataPreview:data></dataPreview:dataSet></dataPreview:columns></dataPreview:tableData>"#,
        ))
        .mount(&server)
        .await;

    let output = run_on(
        &server,
        &[
            "query",
            "SELECT name, n FROM zsample",
            "--limit",
            "1",
            "--raw",
        ],
    );

    assert_eq!(String::from_utf8_lossy(&output.stdout), "NAME\tN\nA\t269\n");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("continue with --offset 1"), "{stderr}");
    assert_eq!(output.status.code(), Some(0));
}

#[tokio::test]
async fn raw_prints_the_source_alone_and_its_note_on_stderr() {
    let output = read_raw(
        ResponseTemplate::new(200)
            .set_body_string("CLASS zbp_sample DEFINITION FOR BEHAVIOR OF zi_x.\r\nENDCLASS."),
    )
    .await;

    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "CLASS zbp_sample DEFINITION FOR BEHAVIOR OF zi_x.\nENDCLASS."
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(
            "`fractal edit read --type CLAS --name ZBP_SAMPLE --include implementations --version inactive`"
        ),
        "{stderr}"
    );
    assert_eq!(output.status.code(), Some(0));
}

#[tokio::test]
async fn a_raw_read_that_fails_leaves_stdout_empty() {
    let output = read_raw(ResponseTemplate::new(404)).await;

    assert!(output.stdout.is_empty(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("] on TEST (default profile; 127.0.0.1:"),
        "{stderr}"
    );
    // `tail -1` has to keep the error, not the hint.
    assert!(
        stderr.lines().last().unwrap().starts_with("error ["),
        "{stderr}"
    );
    assert_eq!(output.status.code(), Some(2));
}
