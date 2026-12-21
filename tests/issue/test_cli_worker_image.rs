#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn worker_denies_unsupported_image_before_opening_business_connections() {
    let output = invoke(&["worker"]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    assert_eq!(
        String::from_utf8(output.stderr).unwrap().trim(),
        expected_unbound_image_error()
    );
}
