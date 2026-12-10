use super::*;
use onlyalpha_domain::time::OnlyUtcDateTime;
use serde_json::Value;
use serde_json::json;

const FIRST_END: i64 = 1_796_083_260_000_000_000;
const MINUTE: i64 = 60_000_000_000;

fn time(ns: i64) -> OnlyUtcDateTime {
    OnlyTimestamp::from_unix_nanos(ns.into())
        .to_datetime_exact()
        .unwrap()
}

fn source_bar() -> Value {
    serde_json::from_str::<Vec<Value>>(include_str!(
        "../../../../test-data/crypto-backtest/usdm-contract-bars-v1.json"
    ))
    .unwrap()[0]
        .clone()
}

fn bar(slot: usize, revision: u64, seconds_late: i64, price: &str) -> Value {
    let mut result = source_bar();
    let end = FIRST_END + MINUTE * (slot as i64);
    result["bar_start"] = json!(time(end - MINUTE).to_string());
    result["bar_end"] = json!(time(end).to_string());
    result["ts_event"] = result["bar_end"].clone();
    result["ts_init"] = json!(time(end + seconds_late * 1_000_000_000).to_string());
    result["trading_day"] = json!("2026-12-01");
    result["revision"] = json!(revision);
    for field in ["open", "high", "low", "close"] {
        result[field]["value"] = json!(price);
    }
    OnlyBar::from_record(&result).unwrap().to_record()
}

#[test]
fn bar_revisions_only_change_later_reads_and_never_replace_the_original_prefix() {
    let original = bar(0, 0, 0, "100.00");
    let revision = bar(0, 1, 10, "110.00");
    let second = bar(1, 0, 0, "90.00");
    let original_bar = OnlyBar::from_record(&original).unwrap();
    let role = original_bar.bar_type();
    let axis = Axis::new(FIRST_END, FIRST_END + 2 * MINUTE, MINUTE, 2).unwrap();
    let bytes = onlyalpha_json::compact_bytes(&json!([original, revision, second]));
    let digest = crate::model::digest_bytes(&bytes);
    let cut = FrozenMarketObservations::read(&bytes, &digest, axis, role).unwrap();

    assert!(
        cut.latest_at(0, &OnlyTimestamp::from_unix_nanos((FIRST_END - 1).into()))
            .is_none()
    );
    let revised_at = FIRST_END + 10_000_000_000;
    let preceding = OnlyTimestamp::from_unix_nanos((revised_at - 1).into());
    let as_of = OnlyTimestamp::from_unix_nanos(revised_at.into());
    assert_eq!(cut.latest_at(0, &preceding).unwrap().to_record(), original);
    assert_eq!(cut.latest_at(0, &as_of).unwrap().to_record(), revision);
    assert_eq!(cut.original_bars_through(&as_of).unwrap().len(), 1);
    assert_eq!(
        cut.original_bars_through(&as_of).unwrap()[0].to_record(),
        original
    );

    let alternate =
        onlyalpha_json::compact_bytes(&json!([original, bar(0, 1, 10, "130.00"), second]));
    assert!(matches!(
        FrozenMarketObservations::read(&alternate, &digest, axis, role),
        Err(ObservationError::Digest)
    ));
    let alternate_cut = FrozenMarketObservations::read(
        &alternate,
        &crate::model::digest_bytes(&alternate),
        axis,
        role,
    )
    .unwrap();
    assert_eq!(
        alternate_cut.latest_at(0, &preceding).unwrap().to_record(),
        original
    );
    assert_eq!(
        cut.original_bars_through(&as_of).unwrap(),
        alternate_cut.original_bars_through(&as_of).unwrap()
    );
}

#[test]
fn a_revised_tail_without_its_original_never_admits_a_slot() {
    let revision = bar(0, 1, 10, "110.00");
    let revised_bar = OnlyBar::from_record(&revision).unwrap();
    let role = revised_bar.bar_type();
    let axis = Axis::new(FIRST_END, FIRST_END + MINUTE, MINUTE, 1).unwrap();
    let bytes = onlyalpha_json::compact_bytes(&json!([revision]));
    assert!(matches!(
        FrozenMarketObservations::read(&bytes, &crate::model::digest_bytes(&bytes), axis, role),
        Err(ObservationError::Revision)
    ));
}
