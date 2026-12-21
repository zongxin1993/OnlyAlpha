#[test]
fn lease_expiry_requires_the_same_attempt_and_database_deadline() {
    let first = Some(("original", 120_000_000));
    assert_eq!(
        lease_wait(first, "original", 1),
        Ok(Some(Duration::from_micros(1)))
    );
    let early = Some(("original", 1));
    assert_eq!(lease_wait(early, "original", 0), Ok(None));
    assert_eq!(lease_wait(early, "original", -1), Ok(None));
    assert!(lease_wait(early, "renewed", 0).is_err());
    assert!(lease_wait(early, "original", 1).is_err());
    assert!(lease_wait(early, "original", 2).is_err());
    assert!(lease_wait(None, "original", 120_000_001).is_err());
}
