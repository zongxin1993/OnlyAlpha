use super::{
    funding::check_reference_replay,
    spot::{drive_spot, spot_bars},
};
use onlyalpha_domain::{base::OnlyDomainModel, market::OnlyBar, time::OnlyTimestamp};
use onlyalpha_execution::digest as original_sha256;
use onlyalpha_market_data::{
    finite_input::Axis,
    observations::{FrozenMarketObservations, ObservationError},
};
use onlyalpha_runtime::trading::backtest::{SingleInstrumentReplay, Source};
use onlyalpha_runtime::{Error, EventOutcome, TradingEvent};
use serde_json::{Value, json};

const REFERENCE_START: i64 = 1_788_249_480_000_000_000;
const MINUTE: i64 = 60_000_000_000;

pub(super) fn check_input_prefix() {
    check_reference_replay();
    a_bar_revision_cannot_supply_a_missing_original_or_relabel_its_instrument();
    late_spot_close_only_matches_an_open_after_its_order_is_eligible();

    let run = |replay, truncated| {
        let mut first_observation = None;
        let mut prices = Vec::new();
        let observe = |event: &TradingEvent, outcome| match (event, outcome) {
            (TradingEvent::Market(bar), EventOutcome::Market(outcome))
                if first_observation.is_none() =>
            {
                first_observation = Some((
                    bar.timestamp().clone(),
                    bar.cohort()[0].clone(),
                    outcome.values().to_vec(),
                    outcome.intents().to_vec(),
                ));
            }
            (TradingEvent::Market(_), EventOutcome::Market(outcome)) => {
                assert!(outcome.intents().is_empty());
            }
            (TradingEvent::Venue(fact), EventOutcome::VenueObserved) => {
                let row = fact.record();
                if row["kind"] == "TRADE" {
                    prices.push(row["payload"]["fill"]["price"].clone());
                }
            }
            _ => {}
        };
        let result = drive_spot(
            replay,
            "100.00",
            "21.40",
            Some("1.00"),
            &["0.200"],
            truncated,
            observe,
        );
        if let Some(result) = result {
            assert!(!truncated);
            let applied_prices: Vec<_> = result
                .completed
                .facts()
                .iter()
                .map(|fact| fact.input())
                .filter(|input| input["op"] == "FILL")
                .map(|input| input["broker_record"]["payload"]["fill"]["price"].clone())
                .collect();
            assert_eq!(prices, applied_prices);
        } else {
            assert!(truncated);
        }
        (first_observation.expect("策略应看到首根收盘"), prices)
    };

    let original_price = ("100.00", "100.00", "100.00", "100.00");
    let first = spot_bars(&[original_price]).remove(0);
    let start = OnlyTimestamp::from_datetime(*first.bar_start());
    let first_at = OnlyTimestamp::from_datetime(*first.bar_end());
    let before_first_close = OnlyTimestamp::from_unix_nanos(first_at.unix_nanos() - 1);
    let first_ns = i64::try_from(first_at.unix_nanos()).unwrap();
    let after = OnlyTimestamp::from_unix_nanos((first_ns + 1_000_000_000).into());
    let original = serde_json::to_vec(&[first.to_record()]).unwrap();
    let original = FrozenMarketObservations::read(
        &original,
        &original_sha256(&original),
        Axis::new(first_ns, first_ns + MINUTE, MINUTE, 1).unwrap(),
        first.bar_type(),
    )
    .unwrap();
    assert!(frozen_replay(&original, 1, &start, &first_at, &before_first_close).is_err());
    let (truncated, fills) = run(
        frozen_replay(&original, 1, &start, &first_at, &first_at).unwrap(),
        true,
    );
    assert!(fills.is_empty());
    assert_eq!(&truncated.0, &first_at);
    assert_eq!(truncated.1["close"], Some("100".parse().unwrap()));
    assert_eq!(truncated.2, [vec![Some("100".parse().unwrap())]]);
    assert_eq!(truncated.3.len(), 1);
    assert_eq!(
        truncated.3[0].intent().quote_budget().unwrap().amount(),
        &"21.40".parse().unwrap()
    );

    for (high, replacement) in [("107.00", "81.00"), ("121.00", "119.00")] {
        let next = spot_bars(&[original_price, ("107.00", high, "91.00", "91.00")]).remove(1);
        let mut revision = first.to_record();
        revision["revision"] = json!(1);
        revision["ts_init"] = json!(after.to_datetime_exact().unwrap().to_string());
        for field in ["open", "high", "low", "close"] {
            revision[field]["value"] = json!(replacement);
        }
        let bytes =
            serde_json::to_vec(&json!([first.to_record(), revision, next.to_record()])).unwrap();
        let history = FrozenMarketObservations::read(
            &bytes,
            &original_sha256(&bytes),
            Axis::new(first_ns, first_ns + 2 * MINUTE, MINUTE, 2).unwrap(),
            first.bar_type(),
        )
        .unwrap();
        let before = OnlyTimestamp::from_unix_nanos(after.unix_nanos() - 1);
        assert_eq!(
            history.latest_at(0, &before).unwrap().to_record(),
            first.to_record()
        );
        assert_eq!(history.latest_at(0, &after).unwrap().to_record(), revision);
        assert!(
            history
                .original_bars_through(&before_first_close)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            history.original_bars_through(&first_at).unwrap(),
            std::slice::from_ref(&first)
        );

        let (before_revision, fills) = run(
            frozen_replay(&history, 1, &start, &first_at, &before).unwrap(),
            true,
        );
        assert_eq!(before_revision, truncated);
        assert!(fills.is_empty());

        let closing = OnlyTimestamp::from_datetime(*next.bar_end());
        let (prefix, fills) = run(
            frozen_replay(&history, 2, &start, &closing, &closing).unwrap(),
            false,
        );
        assert_eq!(prefix, truncated);
        assert_eq!(
            fills,
            [json!({"schema_version":1,"value":"107.00","precision":2})]
        );
    }
}

fn frozen_replay(
    observations: &FrozenMarketObservations,
    rows: u64,
    start: &OnlyTimestamp,
    end: &OnlyTimestamp,
    visible_through: &OnlyTimestamp,
) -> Result<SingleInstrumentReplay, Error> {
    let source = Source::new(
        &"1".repeat(64),
        &"2".repeat(64),
        &"3".repeat(64),
        "controlled-spot-observations",
        1,
        rows,
    )
    .unwrap();
    SingleInstrumentReplay::from_frozen_bars(source, observations, start, end, visible_through)
}

fn late_spot_close_only_matches_an_open_after_its_order_is_eligible() {
    let mut bars = spot_bars(&[
        ("100.00", "100.00", "100.00", "100.00"),
        ("107.00", "107.00", "91.00", "91.00"),
        ("111.00", "111.00", "110.00", "110.00"),
    ]);
    let first_close = OnlyTimestamp::from_datetime(*bars[0].bar_end());
    let first_ns = i64::try_from(first_close.unix_nanos()).unwrap();
    let visible = OnlyTimestamp::from_unix_nanos((first_ns + 1_000_000).into());
    let mut first_record = bars[0].to_record();
    first_record["ts_init"] = json!(visible.to_datetime_exact().unwrap().to_string());
    bars[0] = OnlyBar::from_record(&first_record).unwrap();
    let axis = Axis::new(first_ns, first_ns + 3 * MINUTE, MINUTE, 3).unwrap();
    let frozen = bars
        .iter()
        .map(OnlyDomainModel::to_record)
        .collect::<Vec<_>>();
    let bytes = serde_json::to_vec(&frozen).unwrap();
    let history =
        FrozenMarketObservations::read(&bytes, &original_sha256(&bytes), axis, bars[0].bar_type())
            .unwrap();
    let before = OnlyTimestamp::from_unix_nanos(visible.unix_nanos() - 1);
    assert!(history.original_bars_through(&before).unwrap().is_empty());
    assert_eq!(
        history.original_bars_through(&visible).unwrap(),
        [bars[0].clone()]
    );

    let observe = |event: &TradingEvent, outcome: EventOutcome| {
        if let EventOutcome::Market(outcome) = outcome {
            assert!(outcome.timestamp() >= &visible);
            if outcome.timestamp() == &visible {
                assert_eq!(outcome.values(), [vec![Some("100".parse().unwrap())]]);
                assert_eq!(outcome.intents().len(), 1);
            } else {
                assert!(outcome.intents().is_empty());
            }
        }
        if let TradingEvent::Venue(fact) = event
            && fact.record()["kind"] == "TRADE"
        {
            assert_eq!(fact.record()["payload"]["fill"]["price"]["value"], "111.00");
        }
    };
    let start = OnlyTimestamp::from_datetime(*bars[0].bar_start());
    let missed = OnlyTimestamp::from_datetime(*bars[1].ts_init());
    assert!(
        drive_spot(
            frozen_replay(&history, 2, &start, &missed, &missed).unwrap(),
            "100.00",
            "22.20",
            None,
            &["0.200"],
            true,
            observe,
        )
        .is_none()
    );
    let next = OnlyTimestamp::from_datetime(*bars[2].ts_init());
    let run = drive_spot(
        frozen_replay(&history, 3, &start, &next, &next).unwrap(),
        "100.00",
        "22.20",
        None,
        &["0.200"],
        false,
        observe,
    )
    .unwrap();
    let facts = run.completed.facts();
    let market = facts
        .iter()
        .find(|fact| fact.input()["op"] == "SPOT_VALUATION")
        .unwrap();
    assert_eq!(market.input()["time"], first_ns + 1_000_000);
    assert_eq!(
        market.input()["payload"]["market_input"]["bar"],
        first_record
    );
    let fills = facts
        .iter()
        .filter(|fact| fact.input()["op"] == "FILL")
        .collect::<Vec<_>>();
    assert_eq!(fills.len(), 1);
    let fill = &fills[0].input()["broker_record"]["payload"]["fill"];
    assert_eq!(fill["price"]["value"], "111.00");
    assert_eq!(fill["ts_event"]["unix_nanos"], first_ns + 2 * MINUTE);

    let feed = Source::new(
        &"1".repeat(64),
        &"2".repeat(64),
        &"3".repeat(64),
        "controlled-spot-order",
        1,
        3,
    )
    .unwrap();
    let starts_after_warmup = OnlyTimestamp::from_datetime(*bars[1].bar_start());
    let warmed =
        SingleInstrumentReplay::new(feed.clone(), bars.clone(), &starts_after_warmup).unwrap();
    let end = OnlyTimestamp::from_datetime(*bars.last().unwrap().bar_end());
    let bound =
        SingleInstrumentReplay::new_for_window(feed.clone(), bars.clone(), &start, &end).unwrap();
    assert_eq!(bound.panel().timestamps().len(), bars.len());
    let wrong_end = OnlyTimestamp::from_unix_nanos(end.unix_nanos() + MINUTE);
    assert_eq!(
        SingleInstrumentReplay::new_for_window(feed.clone(), bars.clone(), &start, &wrong_end)
            .err()
            .unwrap()
            .0,
        "BACKTEST_REPLAY_CALLBACK_SAMPLE_WINDOW"
    );
    let mut missing = bars.clone();
    missing.remove(1);
    assert_eq!(
        SingleInstrumentReplay::new_for_window(feed.clone(), missing, &start, &end)
            .err()
            .unwrap()
            .0,
        "BACKTEST_REPLAY_CALLBACK_SAMPLE_WINDOW"
    );
    assert_eq!(warmed.panel().warmup(), 1);
    assert_eq!(warmed.panel().timestamps()[0], visible);
    for bad_receive_at in [first_ns + MINUTE, first_ns + MINUTE + 1_000] {
        let mut invalid = bars.clone();
        let mut record = invalid[0].to_record();
        let at = OnlyTimestamp::from_unix_nanos(bad_receive_at.into());
        record["ts_init"] = json!(at.to_datetime_exact().unwrap().to_string());
        invalid[0] = OnlyBar::from_record(&record).unwrap();
        assert_eq!(
            SingleInstrumentReplay::new(feed.clone(), invalid, &start)
                .err()
                .unwrap()
                .0,
            "BACKTEST_REPLAY_CALLBACK_INPUT_VISIBILITY_ORDER"
        );
    }
}

#[test]
fn a_bar_revision_cannot_supply_a_missing_original_or_relabel_its_instrument() {
    let mut bars: Vec<Value> = serde_json::from_str(include_str!(
        "../../../../test-data/crypto-backtest/usdm-contract-bars-v1.json"
    ))
    .unwrap();
    let first = bars.remove(0);
    let first_bar = OnlyBar::from_record(&first).unwrap();
    let role = first_bar.bar_type();
    let axis = Axis::new(REFERENCE_START, REFERENCE_START + MINUTE, MINUTE, 1).unwrap();
    let mut revision = first.clone();
    revision["revision"] = json!(1);
    revision["ts_init"] = json!("2026-09-01T07:58:30Z");
    let missing = serde_json::to_vec(&json!([revision])).unwrap();
    assert!(matches!(
        FrozenMarketObservations::read(&missing, &original_sha256(&missing), axis, role),
        Err(ObservationError::Revision)
    ));

    revision["bar_type"]["instrument_id"]["symbol"]["value"] = json!("ETHUSDT-PERP");
    let relabeled = serde_json::to_vec(&json!([first, revision])).unwrap();
    assert!(matches!(
        FrozenMarketObservations::read(&relabeled, &original_sha256(&relabeled), axis, role),
        Err(ObservationError::Role)
    ));
}
