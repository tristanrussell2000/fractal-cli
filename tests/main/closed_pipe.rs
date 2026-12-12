//! Output into a reader that has already gone, as with `fractal … | head`.

use std::process::{Command, Stdio};

#[test]
fn a_closed_stdout_ends_the_output_without_a_panic() {
    let home = tempfile::tempdir().unwrap();
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);

    let output = Command::new(env!("CARGO_BIN_EXE_fractal"))
        .args(["system", "list", "--output", "json"])
        .env("HOME", home.path())
        .env("XDG_CONFIG_HOME", home.path())
        .env_remove("FRACTAL_PROFILE")
        .stdout(writer)
        .stderr(Stdio::piped())
        .output()
        .unwrap();

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stderr.contains("panicked"), "{stderr}");
    assert!(
        stderr.is_empty(),
        "a closed pipe is not worth a message: {stderr}"
    );
    assert_eq!(output.status.code(), Some(0));
}
