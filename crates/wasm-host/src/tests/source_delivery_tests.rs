use super::*;

// 与 Binance 官方 BTCUSDT 2024-03-08 原行独立核对，限价和数量步长保持原绑定。
#[test]
fn historical_volume_host_checks_original_precision() {
    let mut row = onlyalpha_json::json!([
        1709911680000_i64,
        "69049.99000000",
        "69484.00000000",
        "69044.05000000",
        "69484.00000000",
        "936.21215700",
        1709911739999_i64,
        "64889982.36850963",
        39149,
        "612.89677700",
        "42477381.47486333",
        "0"
    ]);
    let read = |raw: &onlyalpha_json::Value| bar::kline(raw, "BTCUSDT.BINANCE", 1, 2, 5, true);
    let b = read(&row).unwrap();
    assert_eq!(b.volume, ("936.212157".into(), 6));
    assert_eq!(b.quote_volume, Some(("64889982.36850963".into(), 8)));
    row[5] = onlyalpha_json::json!("0.0000000000000000001");
    assert!(read(&row).is_none());
    row[5] = onlyalpha_json::json!("936.21000000");
    row[1] = onlyalpha_json::json!("69049.991");
    assert!(read(&row).is_none());
}

fn page(sequence: u64, has_facts: bool) -> RecordedSource {
    let facts = if has_facts {
        vec![Fact::Trade(wit::Trade {
            instrument: "600000.XSHG".into(),
            trade_id: sequence.to_string(),
            source: "fixture-source".into(),
            sequence: sequence.to_string(),
            event_at: "2026-10-19T12:02:00Z".into(),
            initialized_at: "2026-10-19T12:02:01Z".into(),
            price: ("10.00".into(), 2),
            quantity: ("1".into(), 0),
            aggressor: None,
        })]
    } else {
        vec![]
    };
    RecordedSource {
        receipt: Receipt {
            sequence,
            sha256: format!("{sequence:064x}"),
        },
        facts,
        received_at_ns: 1,
        event_ns: None,
        preview: None,
        emitted_bars: 0,
    }
}

#[test]
fn delivery_may_skip_a_confirmed_empty_page_but_cannot_skip_or_repeat_a_fact() {
    let records = [page(5, true), page(6, false), page(7, true)];
    let original = records[0].receipt.clone();
    let later = records[2].receipt.clone();
    assert!(verified_delivery_cut(&records, 0, std::slice::from_ref(&later)).is_err());
    assert_eq!(
        verified_delivery_cut(&records, 0, std::slice::from_ref(&original)).unwrap(),
        5
    );
    assert_eq!(verified_delivery_cut(&records, 5, &[later]).unwrap(), 7);
    assert!(verified_delivery_cut(&records, 7, &[original]).is_err());
}
