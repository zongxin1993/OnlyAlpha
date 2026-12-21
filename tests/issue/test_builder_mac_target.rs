#[test]
fn mac_compiler_output_requires_its_own_original_and_matching_target() {
    let original = candidate();
    let bytes = original.as_bytes();
    let digest = hash(bytes);
    let metadata = hash(COMPILER.as_bytes());
    let check = |compiler: &str, expected: &str| {
        let baseline = manifest::ApprovedBuilder {
            builder_sha256: &digest,
            rustc_metadata_sha256: expected,
        };
        manifest::verify_builder(bytes, TARGET, &digest, compiler.as_bytes(), Some(baseline))
    };
    assert_eq!(
        check(COMPILER, &metadata).unwrap(),
        "rustc-1.99.1-aaaaaaaaa-darwin"
    );
    let invalid = Err(Error::UnprovenBuild);
    assert_eq!(check(COMPILER, &"a".repeat(64)), invalid);
    assert_eq!(
        check(&COMPILER.replace("23.1.1", "23.1.2"), &metadata),
        invalid
    );
    for altered in [
        COMPILER.replace(TARGET, "aarch64-unknown-linux-musl"),
        COMPILER.replace("1.99.1", "1.99.0"),
        COMPILER.replace("binary: rustc", "binary: cargo"),
        COMPILER.replacen("aaaaaaaaa", "bbbbbbbbb", 1),
        COMPILER.replacen("2026-10-13", "2026-10-14", 1),
        COMPILER.replace("LLVM version: 23.1.1\n", ""),
        format!("{COMPILER}extra: x\n"),
        format!("{COMPILER}host: {TARGET}\n"),
        COMPILER.trim_end().to_owned(),
    ] {
        assert_eq!(check(&altered, &hash(altered.as_bytes())), invalid);
    }
}
