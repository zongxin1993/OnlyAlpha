use super::spot::{check_spot_before_venue_drain, run_spot, spot_bars};
use onlyalpha_broker::digest;
use onlyalpha_domain::{base::OnlyDomainModel, identifiers::OnlyInstrumentId, market::OnlyBar};
use onlyalpha_execution::WorkingState;
use onlyalpha_runtime::Session;
use serde_json::{Value, json};

pub(super) fn check_input_spot_equity() {
    check_spot_before_venue_drain();
    let bars = spot_bars(&[
        ("100.00", "100.00", "100.00", "100.00"),
        ("100.00", "100.00", "100.00", "100.00"),
        ("110.00", "110.00", "110.00", "110.00"),
        ("90.00", "90.00", "90.00", "90.00"),
    ]);
    let run = run_spot(bars, "1000.00", "200.00", None, &["2.000"], |_, _| {});
    let report = run.completed.economic_result();
    assert_eq!(report["execution"]["trade_count"], 1);
    let trade = run
        .completed
        .facts()
        .iter()
        .find(|fact| fact.input()["op"] == "FILL")
        .unwrap();
    let fill = &trade.input()["broker_record"]["payload"]["fill"];
    assert_eq!(fill["price"]["value"], "100.00");
    assert_eq!(fill["quantity"]["value"], "2.000");

    let performance = &report["runtime_performance"];
    assert_eq!(performance["summary"]["authority"], "ACCOUNT");
    assert_eq!(performance["summary"]["initial_equity"], "1000.00");
    assert_eq!(performance["summary"]["maximum_drawdown"], "-0.03921569");
    assert_eq!(report["final_account"]["fees_by_asset"], json!({}));
    let timeline = performance["timeline"].as_array().unwrap();
    let points = run.completed.equity_points();
    assert_eq!(timeline.len(), 5);
    assert_eq!(points.len(), timeline.len());
    for (index, equity) in [(3, "1020.00"), (4, "980.00")] {
        let snapshot = &timeline[index]["snapshot"];
        assert_eq!(snapshot["cash"], "800.00");
        assert_eq!(snapshot["equity"], equity);
        assert_eq!(snapshot["fees"], "0.00");
        assert!(points[index]["execution_prefix"].as_u64().unwrap() > trade.sequence());
    }

    let restore = |checkpoint: &Value, expected_digest: &str| {
        Session::restore_spot_prefix(
            &run.configuration,
            &run.binding,
            &run.broker_binding,
            &run.broker_source,
            65536,
            checkpoint,
            expected_digest,
        )
    };
    let mut extra = run.checkpoint.clone();
    extra["unexpected"] = json!(true);
    assert!(restore(&extra, &digest(&extra)).is_err());
    let mut extra = run.checkpoint.clone();
    extra["market"]["unexpected"] = json!(true);
    assert!(restore(&extra, &digest(&extra)).is_err());
    let restore_valued_prefix = || {
        let (mut restored, broker) = restore(&run.checkpoint, &run.checkpoint_digest).unwrap();
        for sequence in 1..=restored.sequence() {
            restored.acknowledge(sequence).unwrap();
        }
        (restored, broker)
    };
    let (restored, broker) = restore_valued_prefix();
    let restored = restored
        .finish_spot_replay(broker, &run.source_bytes, &run.source_digest)
        .unwrap();
    assert_eq!(restored.economic_result(), report);
    assert_eq!(restored.equity_points(), points);
    let check = |result: &Value, curve: &[Value], account: &Value| {
        let (session, broker) = restore_valued_prefix();
        session.verify_spot_replay(
            broker,
            &run.source_bytes,
            &run.source_digest,
            result,
            curve,
            account,
        )
    };
    let account = restored.account_checkpoint();
    check(report, points, account).unwrap();
    let mut changed = report.clone();
    changed["facts"][0]["input"]["time"] = json!(-1);
    assert!(check(&changed, points, account).is_err());
    assert!(check(report, &points[1..], account).is_err());
    assert!(check(report, points, &Value::Null).is_err());
    let mut changed = report.clone();
    changed["source"]["broker_source_head"] = json!("0".repeat(64));
    assert!(check(&changed, points, account).is_err());
    assert_eq!(report["source"]["broker_source_head"], {
        let source: Value = serde_json::from_slice(&run.source_bytes).unwrap();
        source["head"].clone()
    });

    let (restored, broker) = restore_valued_prefix();
    assert!(
        restored
            .finish_spot_replay(broker, &run.source_bytes, &"0".repeat(64))
            .is_err()
    );

    let mut wrong_protocol: Value = serde_json::from_slice(&run.source_bytes).unwrap();
    assert_ne!(wrong_protocol["protocol_head"], "0".repeat(64));
    wrong_protocol["protocol_head"] = json!("0".repeat(64));
    let bytes = serde_json::to_vec(&wrong_protocol).unwrap();
    let (restored, broker) = restore_valued_prefix();
    assert!(matches!(
        restored.finish_spot_replay(broker, &bytes, &onlyalpha_execution::digest(&bytes)),
        Err(error) if error.0 == "MEMORY_SPOT_VENUE_COMPLETION_REQUIRED"
    ));

    let mut no_drain: Value = serde_json::from_slice(&run.source_bytes).unwrap();
    let last_step = no_drain["steps"].as_array_mut().unwrap().pop().unwrap();
    assert_eq!(last_step["action"]["kind"], "DRAIN");
    no_drain["head"] = last_step["previous"].clone();
    let no_drain_bytes = serde_json::to_vec(&no_drain).unwrap();
    let no_drain_digest = onlyalpha_execution::digest(&no_drain_bytes);
    let (restored, broker) = restore_valued_prefix();
    let rejected = restored
        .finish_spot_replay(broker, &no_drain_bytes, &no_drain_digest)
        .err();
    assert_eq!(
        rejected.map(|error| error.0).as_deref(),
        Some("MEMORY_SPOT_VENUE_COMPLETION_REQUIRED"),
        "原轨迹在终止推进前仍有有效的前缀摘要，缺少 DRAIN 时不能完成"
    );

    let mut missing = run.checkpoint.clone();
    missing.as_object_mut().unwrap().remove("market");
    assert!(restore(&missing, &digest(&missing)).is_err());

    let valuation = run.checkpoint["applied"]
        .as_array()
        .unwrap()
        .iter()
        .position(|input| input["op"] == "SPOT_VALUATION")
        .unwrap();
    let working = WorkingState::new(run.configuration.record().clone()).unwrap();
    let state_before_rejection = working.state().unwrap();
    let valid = &run.checkpoint["applied"][valuation];
    let valid_bar = OnlyBar::from_record(&valid["payload"]["market_input"]["bar"]).unwrap();
    let execution = run.binding.record()["execution"].as_str().unwrap();
    assert!(
        working
            .check_spot_valuation(valid, &valid_bar, execution, true)
            .is_ok()
    );

    for currency in ["BTC", "USDT", "BNB"] {
        let mut forged = run.checkpoint.clone();
        forged["applied"][valuation]["payload"]["strategy_rates"][currency] = json!("125");
        assert!(restore(&forged, &digest(&forged)).is_err());
        assert!(matches!(working.check_spot_valuation(
            &forged["applied"][valuation], &valid_bar, execution, true,
        ), Err(error) if error.0 == "EXECUTION_SPOT_VALUATION_RATES"));
    }
    for (field, changed) in [
        ("ts_init", json!("2026-12-01T00:01:00.001Z")),
        (
            "instrument_id",
            "ETHUSDT.BINANCE"
                .parse::<OnlyInstrumentId>()
                .unwrap()
                .to_record(),
        ),
    ] {
        let mut corrupt = run.checkpoint.clone();
        let original = &mut corrupt["market"]["inputs"]["records"][0]["bar"];
        if field == "instrument_id" {
            original["bar_type"][field] = changed;
        } else {
            original[field] = changed;
        }
        corrupt["applied"][valuation]["payload"]["market_input"] =
            corrupt["market"]["inputs"]["records"][0].clone();
        assert!(restore(&corrupt, &digest(&corrupt)).is_err());

        let candidate = &corrupt["applied"][valuation];
        let bar = OnlyBar::from_record(&candidate["payload"]["market_input"]["bar"]).unwrap();
        assert!(matches!(
            working.check_spot_valuation(candidate, &bar, execution, true),
            Err(error) if error.0 == "EXECUTION_SPOT_VALUATION_SOURCE"
        ));
        assert_eq!(working.state().unwrap(), state_before_rejection);
    }
}
