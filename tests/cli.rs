use std::process::Command;

fn assert_prints_usage(args: &[&str]) {
    let output = Command::new(env!("CARGO_BIN_EXE_tysha-cli"))
        .args(args)
        .output()
        .unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();

    assert_eq!(output.status.code(), Some(2));
    assert!(stderr.contains("Usage: tysha-cli bench"), "{stderr}");
}

#[test]
fn no_command_prints_usage() {
    assert_prints_usage(&[]);
}

#[test]
fn unknown_command_prints_usage() {
    assert_prints_usage(&["foo"]);
}
