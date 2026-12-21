#[test]
fn help_identifies_the_program_and_version_option() {
    let output = invoke(&["--help"]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    let help = String::from_utf8(output.stdout).expect("帮助输出使用 UTF-8");
    assert!(help.contains("OnlyAlpha"), "{help:?}");
    assert!(help.contains("--version"), "{help:?}");
}
