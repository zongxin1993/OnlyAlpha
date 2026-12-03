use onlyalpha_data_source_tushare::daily::*;
use onlyalpha_domain::{calendar::*, enums::*, time::OnlyTimeZone, value::*};
use serde_json::{Value, json};
use std::time::{Duration, Instant};
fn deadline() -> Instant {
    Instant::now() + Duration::from_secs(5)
}
fn now() -> onlyalpha_domain::time::OnlyUtcDateTime {
    "2025-01-07T00:00:00Z".parse().unwrap()
}
fn table(fields: &[&str], rows: Vec<Value>) -> Vec<u8> {
    json!({"code":0,"msg":null,"data":{"fields":fields,"items":rows}})
        .to_string()
        .into_bytes()
}
fn daily(rows: Vec<Value>) -> Vec<u8> {
    table(
        &[
            "ts_code",
            "trade_date",
            "open",
            "high",
            "low",
            "close",
            "vol",
            "amount",
        ],
        rows,
    )
}
fn row(day: &str) -> Value {
    json!(["600000.SH", day, 10.00, 10.50, 9.50, 10.35, 123.45, 127.777])
}
#[test]
fn immutable_day_replay_binds_real_anchor_and_all_price_inputs() {
    let sessions = [
        ("morning", "09:30:00", "11:30:00"),
        ("afternoon", "13:00:00", "15:00:00"),
    ]
    .into_iter()
    .map(|(name, open, close)| {
        OnlyTradingSession::new(OnlyTradingSessionInput {
            name: name.into(),
            opens_at: open.parse().unwrap(),
            closes_at: close.parse().unwrap(),
            session_type: OnlySessionType::Regular,
            belongs_to_trading_day_offset: 0,
            allows_orders: true,
            allows_market_data: true,
        })
        .unwrap()
    })
    .collect();
    let calendar = OnlyTradingCalendar::new(OnlyTradingCalendarInput {
        calendar_id: "CN_XSHG".parse().unwrap(),
        venue_id: "XSHG".parse().unwrap(),
        timezone: OnlyTimeZone::new("Asia/Shanghai").unwrap(),
        sessions,
        holidays: vec![],
        weekend_days: vec![5, 6],
        session_profile_id: None,
        special_schedules: vec![],
        calendar_version: 1.into(),
        effective_from: None,
        effective_to: None,
    })
    .unwrap();
    let instrument = "600000.XSHG".parse().unwrap();
    let currency = OnlyCurrency::new("CNY", 2, OnlyCurrencyType::Fiat).unwrap();
    let mut request = HistoricalDay {
        instrument: &instrument,
        currency: &currency,
        price_precision: 18,
        quantity_precision: 0,
        calendar: &calendar,
        start: "2025-01-02T16:00:00Z".parse().unwrap(),
        end: "2025-01-06T16:00:00Z".parse().unwrap(),
        asset: Asset::Equity,
        adjustment: Adjustment::Qfq,
        anchor: Some(date("20250103").unwrap()),
    };
    let replay = |request: &HistoricalDay<'_>, prices, factors| {
        let queries = request.queries().unwrap();
        request.replay(
            vec![
                Evidence {
                    query: queries[0].clone(),
                    response: daily(prices),
                },
                Evidence {
                    query: queries[1].clone(),
                    response: table(&["ts_code", "trade_date", "adj_factor"], factors),
                },
            ],
            now(),
            deadline(),
        )
    };
    request.adjustment = Adjustment::None;
    request.anchor = None;
    request.price_precision = 2;
    let evidence = Evidence {
        query: request.queries().unwrap().remove(0),
        response: daily(vec![row("20250103")]),
    };
    assert_eq!(
        request.replay(vec![evidence], now(), Instant::now()).err(),
        Some(onlyalpha_data_source_tushare::protocol::Error::Deadline)
    );
    let mut overprecise = row("20250103");
    overprecise[2] = json!("10.00001");
    let invalid_price = Evidence {
        query: request.queries().unwrap().remove(0),
        response: daily(vec![overprecise]),
    };
    assert!(
        request
            .replay(vec![invalid_price], now(), deadline())
            .is_err()
    );
    request.adjustment = Adjustment::Qfq;
    request.anchor = Some(date("20250103").unwrap());
    request.price_precision = 18;
    let prices = vec![row("20250103"), row("20250106")];
    let factors = vec![
        json!(["600000.SH", "20250103", 2]),
        json!(["600000.SH", "20250106", 4]),
    ];
    let first = replay(&request, prices.clone(), factors.clone()).unwrap();
    let mut reversed = prices.clone();
    reversed.reverse();
    let second = replay(&request, reversed, factors.iter().rev().cloned().collect()).unwrap();
    assert_eq!(
        first.normalized_daily_fingerprint,
        second.normalized_daily_fingerprint
    );
    assert_eq!(first.factor_basis, second.factor_basis);
    assert_eq!(first.factor_basis.as_ref().unwrap()["anchor_factor"], "2");
    let mut corrected = prices.clone();
    corrected[0][5] = json!(10.34);
    let correction = replay(&request, corrected, factors.clone()).unwrap();
    assert_ne!(
        first.normalized_daily_fingerprint,
        correction.normalized_daily_fingerprint
    );
    assert_eq!(first.factor_basis, correction.factor_basis);
    request.anchor = Some(date("20250106").unwrap());
    let adjusted = replay(&request, prices.clone(), factors.clone()).unwrap();
    assert_ne!(first.factor_basis, adjusted.factor_basis);
    assert_ne!(first.bars[0].close(), adjusted.bars[0].close());
    assert_eq!(adjusted.factor_basis.unwrap()["anchor_factor"], "4");
    assert!(replay(&request, prices.clone(), factors[..1].to_vec()).is_err());
    request.end = "2025-01-06T00:00:00Z".parse().unwrap();
    let outside_anchor = replay(&request, prices.clone(), factors.clone()).unwrap();
    assert_eq!(outside_anchor.bars.len(), 1);
    assert_eq!(outside_anchor.factor_basis.unwrap()["anchor_factor"], "4");
    request.anchor = Some(date("20250103").unwrap());
    let selected = replay(&request, prices.clone(), factors.clone()).unwrap();
    let mut outside = prices.clone();
    outside[1][5] = json!(10.34);
    let mut changed_factors = factors.clone();
    changed_factors[1][2] = json!(5);
    let changed = replay(&request, outside, changed_factors).unwrap();
    assert_eq!(
        selected.normalized_daily_fingerprint,
        changed.normalized_daily_fingerprint
    );
    assert_eq!(selected.factor_basis, changed.factor_basis);
    assert_ne!(selected.evidence, changed.evidence);
    request.end = "2025-01-06T03:00:00Z".parse().unwrap();
    assert!(replay(&request, prices.clone(), factors.clone()).is_err());
    request.start = "2025-01-03T03:00:00Z".parse().unwrap();
    request.end = "2025-01-06T16:00:00Z".parse().unwrap();
    assert!(replay(&request, prices.clone(), factors.clone()).is_err());
    request.start = "2025-01-02T16:00:00Z".parse().unwrap();
    request.anchor = Some(date("20250105").unwrap());
    assert!(replay(&request, prices, factors).is_err());
}
