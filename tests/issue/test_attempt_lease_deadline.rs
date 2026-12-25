#[test]
fn lease_expiry_requires_the_same_attempt_and_database_deadline() {
    let first = Some(("original", 120_000_000));
    assert_eq!(
        lease_wait(first, "original", 1, Duration::from_secs(120)),
        Ok(Some(Duration::from_micros(1)))
    );
    let early = Some(("original", 1));
    let later = Duration::from_secs(120) + Duration::from_micros(1);
    assert_eq!(lease_wait(early, "original", 0, later), Ok(None));
    assert_eq!(lease_wait(early, "original", -1, later), Ok(None));
    assert!(lease_wait(early, "renewed", 0, later).is_err());
    assert!(lease_wait(early, "original", 1, later).is_err());
    assert!(lease_wait(early, "original", 2, later).is_err());
    assert!(lease_wait(None, "original", 120_000_001, Duration::ZERO).is_err());
    assert!(lease_wait(first, "original", 1, Duration::from_secs(120) + WAIT).is_err());
}
