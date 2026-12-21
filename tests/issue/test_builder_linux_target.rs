#[cfg(target_os = "linux")]
#[test]
fn linux_builder_refuses_wrong_image_target_and_noncanonical_fields() {
    use manifest::{LINUX_IMAGE, LINUX_TARGET, current_elf};
    let original = linux_fields();
    let valid = |raw: &str, target: &str, image: &str| {
        let digest = hash(raw.as_bytes());
        current_elf(target, image, LINUX_RUSTC, raw.as_bytes(), Some(&digest))
    };
    assert_eq!(valid(&original, LINUX_TARGET, LINUX_IMAGE), Ok(()));
    for alternate in [
        TARGET,
        "aarch64-unknown-linux-gnu",
        "x86_64-unknown-linux-musl",
    ] {
        let changed = original.replace(LINUX_TARGET, alternate);
        assert_eq!(
            valid(&changed, alternate, LINUX_IMAGE),
            Err(Error::UnprovenBuild)
        );
        assert_eq!(
            valid(&changed, LINUX_TARGET, LINUX_IMAGE),
            Err(Error::UnprovenBuild)
        );
    }
    for altered in [
        original.replace(LINUX_IMAGE, "rust:latest"),
        original.replace("\n", "\r\n"),
        original.trim_end().to_owned(),
        original.lines().skip(1).map(|s| format!("{s}\n")).collect(),
        format!("{original}image={LINUX_IMAGE}\n"),
    ] {
        assert_eq!(
            valid(&altered, LINUX_TARGET, LINUX_IMAGE),
            Err(Error::UnprovenBuild)
        );
    }
}
