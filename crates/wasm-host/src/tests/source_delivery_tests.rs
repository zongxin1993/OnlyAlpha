use super::*;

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
