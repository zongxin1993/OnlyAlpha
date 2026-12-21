#[test]
fn unknown_option_fails_with_a_help_hint() {
    let output = invoke(&["--not-an-onlyalpha-option"]);
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    let error = String::from_utf8(output.stderr).expect("错误输出使用 UTF-8");
    assert!(error.contains("--help"), "{error:?}");
}
