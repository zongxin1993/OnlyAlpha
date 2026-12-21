#[test]
fn version_reports_the_workspace_release() {
    let output = invoke(&["--version"]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    let version = String::from_utf8(output.stdout).expect("版本输出使用 UTF-8");
    assert_eq!(
        version.trim_end(),
        concat!("OnlyAlpha ", env!("CARGO_PKG_VERSION"))
    );
}
