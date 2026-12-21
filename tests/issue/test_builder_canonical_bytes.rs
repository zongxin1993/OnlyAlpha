#[test]
fn canonical_builder_rejects_incomplete_or_noncanonical_bytes() {
    assert_eq!(manifest::NAME, "builder.txt");
    assert_eq!(manifest::MAC_VERSION, 3);
    assert_eq!(
        manifest::MAC_HANDOFF,
        "ONLYALPHA_NATIVE_RUST_BUILD_HANDOFF_V3"
    );
    let original = candidate();
    let check = |bytes: &[u8]| {
        let digest = hash(bytes);
        check_builder(bytes, TARGET, &digest, Some(&digest))
    };
    assert_eq!(check(original.as_bytes()), Ok(()));
    let invalid = Err(Error::UnprovenBuild);
    let lines: Vec<_> = original.split_inclusive('\n').collect();
    assert_eq!(lines.len(), 26);
    for index in 0..lines.len() {
        let mut omitted = lines.clone();
        omitted.remove(index);
        assert_eq!(check(omitted.concat().as_bytes()), invalid);
        let mut duplicate = lines.clone();
        duplicate.insert(index, lines[index]);
        assert_eq!(check(duplicate.concat().as_bytes()), invalid);
        let mut swapped = lines.clone();
        swapped.swap(index, (index + 1) % lines.len());
        assert_eq!(check(swapped.concat().as_bytes()), invalid);
    }
    for bad in [
        original.trim_end().to_owned(),
        format!("{original}\n"),
        format!("\u{feff}{original}"),
        format!("{original}extra=1\n"),
        original.replace('\n', "\r\n"),
        original.replace("BUILDER_V1", "BUILDER_V2"),
        original.replace("arm64", "x86_64"),
        original.replace(TARGET, "aarch64-unknown-linux-musl"),
        original.replace("1.99.1", "1.99.0"),
        original.replace("cargo_version=1.99.1", "cargo_version=1.99.0"),
        original.replace("rustc_version=1.99.1", "rustc_version=1.99.0"),
        original.replace("1.263.0", "1.262.0"),
        original.replace("25G83", "25\0G83"),
        original.replace("25G83", "25\u{85}G83"),
        original.replace("25G83", " 25G83"),
        original.replace("25G83", "25G83 "),
        original.replace("25G83", ""),
        original.replace("25G83", "/Users/example"),
        original.replace(&"a".repeat(64), &"A".repeat(64)),
        original.replace(&"a".repeat(64), &"a".repeat(63)),
    ] {
        assert_eq!(check(bad.as_bytes()), invalid);
    }
    let mut bytes = original.as_bytes().to_vec();
    bytes[0] = 255;
    assert_eq!(check(&bytes), invalid);
    for length in [16383, 16384, 16385] {
        let data = original.replacen("25G83", &"x".repeat(length - original.len() + 5), 1);
        assert_eq!(data.len(), length);
        assert_eq!(
            check(data.as_bytes()),
            if length <= 16384 { Ok(()) } else { invalid }
        );
    }
}
