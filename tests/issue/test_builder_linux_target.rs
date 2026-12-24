#[cfg(target_os = "linux")]
#[test]
fn linux_builder_refuses_wrong_image_target_and_noncanonical_fields() {
    use manifest::{AMD64, ARM64, current_elf};
    for (builder, compiler, other, other_compiler) in [
        (ARM64, ARM64_RUSTC, AMD64, AMD64_RUSTC),
        (AMD64, AMD64_RUSTC, ARM64, ARM64_RUSTC),
    ] {
        let original = linux_fields(builder, compiler);
        let valid = |raw: &str, target: &str, image: &str, compiler: &[u8]| {
            let digest = hash(raw.as_bytes());
            current_elf(target, image, compiler, raw.as_bytes(), Some(&digest))
        };
        let (target, image) = (builder.target, builder.image);
        let invalid = Err(Error::UnprovenBuild);
        assert_eq!(valid(&original, target, image, compiler), Ok(()));
        for alternate in [
            TARGET,
            "aarch64-unknown-linux-gnu",
            "x86_64-unknown-linux-gnu",
            other.target,
        ] {
            let changed = original.replace(target, alternate);
            assert_eq!(valid(&changed, alternate, image, compiler), invalid);
            assert_eq!(valid(&changed, target, image, compiler), invalid);
        }
        let altered = original.replace(image, other.image);
        assert_eq!(valid(&altered, target, other.image, compiler), invalid);
        let altered = linux_fields(builder, other_compiler);
        assert_eq!(valid(&altered, target, image, other_compiler), invalid);
        for altered in [
            original.replace(image, "rust:latest"),
            original.replace("\n", "\r\n"),
            original.trim_end().to_owned(),
            original.lines().skip(1).map(|s| format!("{s}\n")).collect(),
            format!("{original}image={image}\n"),
        ] {
            assert_eq!(valid(&altered, target, image, compiler), invalid);
        }
    }
}
