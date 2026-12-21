use super::*;

fn revision(start: &str, end: Option<&str>) -> Reference {
    Reference::from_record(&json!({
        "instrument_id":"600000.XSHG","exchange":"SSE","board":"SSE_MAIN",
        "security_type":"COMMON_STOCK","lot_size":"100","price_tick":"0.01",
        "st_status":false,"suspended":false,"previous_close":"10.00",
        "effective_from":start,"effective_to":end,"source":"SCENARIO",
        "source_version":"range-test","data_version":start
    }))
    .unwrap()
}

#[test]
fn reference_changes_exactly_on_the_effective_day() {
    assert_eq!(
        ReferenceAuthority::new(vec![]).unwrap_err().0,
        "REFERENCE_INVALID"
    );
    let first = revision("2026-01-05", Some("2026-01-07"));
    let next = revision("2026-01-07", None);
    let authority = ReferenceAuthority::new(vec![next.clone(), first.clone()]).unwrap();
    let at = |date| authority.resolve(first.instrument(), day(&json!(date)).unwrap());
    assert_eq!(at("2026-01-02").unwrap_err().0, "REFERENCE_NOT_FOUND");
    assert_eq!(at("2026-01-06").unwrap().record(), first.record());
    assert_eq!(at("2026-01-07").unwrap().record(), next.record());
    assert_eq!(
        ReferenceAuthority::new(vec![first, revision("2026-01-06", None)])
            .unwrap_err()
            .0,
        "REFERENCE_EFFECTIVE_RANGE_OVERLAP"
    );
}
