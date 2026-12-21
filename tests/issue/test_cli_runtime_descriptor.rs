#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn unbound_executable_cannot_publish_linux_runtime_descriptor() {
    let output = invoke(&["--describe-native-runtime"]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    let error = String::from_utf8(output.stderr).expect("错误输出使用 UTF-8");
    assert_eq!(error.trim_end(), expected_unbound_image_error());
}
