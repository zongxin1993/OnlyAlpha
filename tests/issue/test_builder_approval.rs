#[test]
fn builder_requires_separate_approval_and_matching_closure() {
    let original = candidate();
    let bytes = original.as_bytes();
    let approved = hash(bytes);
    let changed = original.replacen("25G83", "25G84", 1);
    let recomputed = hash(changed.as_bytes());
    let invalid = Err(Error::UnprovenBuild);
    assert_eq!(check_builder(bytes, TARGET, &approved, None), invalid);
    assert_eq!(
        check_builder(bytes, TARGET, &recomputed, Some(&approved)),
        invalid
    );
    assert_eq!(
        check_builder(changed.as_bytes(), TARGET, &approved, Some(&approved)),
        invalid
    );
    assert_eq!(
        check_builder(changed.as_bytes(), TARGET, &recomputed, Some(&approved)),
        invalid
    );
    assert_eq!(
        check_builder(bytes, "other", &approved, Some(&approved)),
        invalid
    );
    assert_eq!(
        check_builder(bytes, TARGET, &approved, Some(&approved)),
        Ok(())
    );
}
