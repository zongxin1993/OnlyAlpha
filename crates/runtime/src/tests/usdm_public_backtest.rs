use super::*;

const DATA: &str = "fixture-v2";
const KERNEL: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn bars() -> Vec<OnlyBar> {
    serde_json::from_str::<Vec<Value>>(include_str!(
        "../../../../test-data/crypto-backtest/usdm-contract-bars-v1.json"
    ))
    .unwrap()
    .iter()
    .map(|row| OnlyBar::from_record(row).unwrap())
    .collect()
}

fn funding_rows() -> Value {
    serde_json::from_str(include_str!(
        "../../../../test-data/crypto-backtest/usdm-source-rows.json"
    ))
    .unwrap()
}

fn replay(bars: Vec<OnlyBar>) -> SingleInstrumentReplay {
    let capture: Value = serde_json::from_str(include_str!(
        "../../../../test-data/crypto-backtest/usdm-contract-capture-v1.json"
    ))
    .unwrap();
    let pin = capture["fingerprint"].as_str().unwrap();
    let start = OnlyTimestamp::from_datetime(*bars[0].bar_start());
    let source = Source::new(pin, pin, pin, DATA, 1, bars.len() as u64).unwrap();
    SingleInstrumentReplay::new(source, bars, &start).unwrap()
}

fn usdm_fixture(bars: Vec<OnlyBar>, rows: Value) -> BacktestFixture {
    let replay = replay(bars);
    let mut calendar_record = calendar().to_record();
    calendar_record["venue_id"]["value"] = json!("BINANCE");
    let calendar = OnlyTradingCalendar::from_record(&calendar_record).unwrap();
    let factors = vec![FrozenFactor {
        revision: "e".repeat(64),
        expression: NamedFactorExpr::compile("close", "$close").unwrap(),
    }];
    let entry = Scripted::<false>::ENTRY_POINT;
    let mut params = std::collections::BTreeMap::new();
    for (at, code, limit) in [
        (BOUNDARY - MINUTE, 1, "60000"),
        (BOUNDARY + MINUTE, 3, "61000"),
    ] {
        params.insert(format!("action_{at}"), StrategyParameter::Integer(code));
        params.insert(
            format!("quantity_{at}"),
            StrategyParameter::Decimal("0.002".parse().unwrap()),
        );
        params.insert(
            format!("limit_{at}"),
            StrategyParameter::Decimal(limit.parse().unwrap()),
        );
    }
    params.insert(
        format!("expected_position_{}", BOUNDARY + MINUTE),
        StrategyParameter::Decimal("0.002".parse().unwrap()),
    );
    let definition = StrategyDefinition::new(
        StrategySchedule::InstrumentBarClose,
        digest(&registry().artifact_manifest(entry).unwrap()),
        [(
            String::from("close"),
            FactorBinding {
                revision: factors[0].revision.clone(),
                expression_sha256: factors[0].expression_sha256(),
            },
        )]
        .into(),
        params,
        replay.strategy_input(&calendar).unwrap(),
    )
    .unwrap();
    let strategy = registry().load(entry, definition).unwrap();
    let def = strategy.definition();
    let mut config: Value = serde_json::from_str(include_str!(
        "../../../../test-data/crypto-backtest/usdm-run-configuration.json"
    ))
    .unwrap();
    let scope = Scope::decode(&json!({
        "engine":config["engine"],"runtime":config["runtime"],"account":config["account"],
        "gateway":config["gateway"],"generation":config["generation"],"runtime_kind":"BACKTEST",
    }))
    .unwrap();
    let cash = OnlyMoney::from_record(&json!({
        "schema_version":1,"amount":config["initial_cash"],"currency":config["currency"],
    }))
    .unwrap();
    let venue_config = venue_config();
    let venue = VirtualBroker::new(scope, KERNEL, cash, &venue_config).unwrap();
    let terms = &mut config["perpetual"];
    let rules = OnlyStaticLimitRules::from_compiled_policy_json(
        terms["compiled_policy_json"].as_str().unwrap(),
        terms["policy_fingerprint"].as_str().unwrap(),
    )
    .unwrap();
    terms["limit_rules"] = rules.to_record();
    terms["limit_rules_fingerprint"] = json!(rules.content_fingerprint());
    terms["source_cut_sha256"] = json!(fingerprint(&rows));
    terms["source_rows"] = rows;
    terms["execution_source_binding"] = json!(onlyalpha_broker::digest(venue.source_binding()));
    config["profiles"]["cluster"]["revision"] = json!(def.fingerprint());
    let configuration = RunConfiguration::from_record(config).unwrap();
    let clock_steps = vec![BOUNDARY + 1_000_000_000];
    let terminal_at = (BOUNDARY + 3 * MINUTE + MICROSECOND) as i64;
    let binding = RunBinding::for_callback(
        &configuration,
        KERNEL,
        &PerpetualBacktestRequest::input_fingerprint(&replay, terminal_at, &clock_steps),
        def.fingerprint(),
        def.fingerprint(),
        strategy.execution_fingerprint(),
    )
    .unwrap();
    BacktestFixture {
        replay,
        calendar,
        configuration,
        binding,
        strategy,
        factors,
        venue_config,
        terminal_at,
        clock_steps,
    }
}

#[test]
fn binance_usdm_frozen_source_uses_the_public_strategy_and_accounts_exactly() {
    let fixture = usdm_fixture(bars(), funding_rows());
    let output = fixture.run();
    let fills: Vec<_> = output
        .facts()
        .iter()
        .filter(|f| f.input()["op"] == "FILL")
        .collect();
    let booked: Vec<_> = output.account_checkpoint()["journal"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| entry["op"] == "TRADE")
        .collect();
    assert_eq!(fills.len(), 2);
    assert_eq!(booked.len(), 2);
    for ((event, entry), (price, at, charge)) in fills.into_iter().zip(booked).zip([
        ("60000.00", BOUNDARY, "0.06000000"),
        ("61000.00", BOUNDARY + 2 * MINUTE, "0.06100000"),
    ]) {
        let original = &event.input()["payload"]["broker"];
        let trade = &original["record"]["payload"]["fill"];
        assert_eq!(trade["price"]["value"], price);
        assert_eq!(trade["quantity"]["value"], "0.002");
        assert_eq!(trade["ts_event"]["unix_nanos"], at);
        let receipt = &output.state()["execution"]["perpetual"]["broker_facts"]
            [original["id"].as_str().unwrap()];
        assert_eq!(&receipt["broker"], original);
        let assessment = &receipt["fee_assessment"];
        let trade_id = &trade["trade_id"]["value"];
        assert_eq!(&assessment["trade"], trade_id);
        assert_eq!(assessment["binding"]["subject"]["currency"]["code"], "USDT");
        assert_eq!(&entry["payload"]["trade"], trade_id);
        assert_eq!(
            entry["payload"]["venue_trade"],
            trade["venue_trade_id"]["value"]
        );
        assert_eq!(entry["payload"]["charges"], charge);
    }
    let funded = account_at_operation(&output, "FUNDING", 0);
    assert_eq!(funded["occupied_margin"], "12.00000000");
    assert_eq!(funded["maintenance_required"], "0.48000000");
    assert_eq!(funded["cash"], "99.92800000");
    assert_eq!(funded["fees"], "0.06000000");
    let applied = output
        .facts()
        .iter()
        .filter(|event| event.input()["op"] == "FUNDING")
        .collect::<Vec<_>>();
    assert_eq!(applied.len(), 1);
    assert_eq!(applied[0].input()["time"], BOUNDARY + 1_000_000_000);
    assert_eq!(
        applied[0].input()["payload"]["fact"],
        funding_rows()[1]["facts"][1]
    );
    let result = output.economic_result();
    let account = &result["final_account"];
    assert_eq!(account["cash"], "101.86700000");
    assert_eq!(account["fees"], "0.12100000");
    assert_eq!(account["realized_pnl"], "2.00000000");
    assert_eq!(account["occupied_margin"], "0.00000000");
    assert_eq!(account["reserved_margin"], "0.00000000");
    assert_eq!(account["maintenance_required"], "0.00000000");
    for view in ["final_positions", "final_allocations"] {
        let positions = result[view].as_array().unwrap();
        assert_eq!(positions.len(), 1);
        assert_eq!(positions[0]["instrument"], "BTCUSDT-PERP.BINANCE");
        assert_eq!(positions[0]["snapshot"]["quantity"], "0");
    }
    let replayed = fixture.run();
    assert_eq!(replayed.economic_result(), output.economic_result());
    assert_eq!(
        replayed
            .facts()
            .iter()
            .map(|f| f.record())
            .collect::<Vec<_>>(),
        output
            .facts()
            .iter()
            .map(|f| f.record())
            .collect::<Vec<_>>()
    );
}

#[test]
fn binance_usdm_rejects_replaced_policy_or_bar_under_the_original_run() {
    let fixture = usdm_fixture(bars(), funding_rows());
    let runtime = OnlyAlphaRuntime::new().unwrap();
    let mut replacement = bars();
    let mut changed = replacement[5].to_record();
    for field in ["open", "high", "low", "close"] {
        changed[field]["value"] = json!("62000.00");
    }
    replacement[5] = OnlyBar::from_record(&changed).unwrap();
    let alternate = replay(replacement);
    let mut request = fixture.request();
    request.replay = &alternate;
    assert_eq!(
        runtime.backtest_perpetual(request).err().unwrap().0,
        "BACKTEST_REPLAY_PERPETUAL_RUN_BINDING"
    );

    let mut config = fixture.configuration.record().clone();
    let mut market: Value = serde_json::from_str(
        config["perpetual"]["compiled_policy_json"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    market["price_tick"] = json!("0.05");
    let policy = market.to_string();
    let sha = digest(policy.as_bytes());
    let rules = OnlyStaticLimitRules::from_compiled_policy_json(&policy, &sha).unwrap();
    config["perpetual"]["compiled_policy_json"] = json!(policy);
    config["perpetual"]["policy_fingerprint"] = json!(sha);
    config["perpetual"]["limit_rules"] = rules.to_record();
    config["perpetual"]["limit_rules_fingerprint"] = json!(rules.content_fingerprint());
    let alternate = RunConfiguration::from_record(config).unwrap();
    let mut request = fixture.request();
    request.configuration = &alternate;
    assert_eq!(
        runtime.backtest_perpetual(request).err().unwrap().0,
        "BACKTEST_REPLAY_PERPETUAL_RUN_BINDING"
    );
}

#[test]
fn binance_usdm_future_bar_changes_the_fill_without_changing_the_visible_prefix() {
    let mut replacement = bars();
    let mut changed = replacement[4].to_record();
    for field in ["open", "high", "low", "close"] {
        changed[field]["value"] = json!("60000.00");
    }
    replacement[4] = OnlyBar::from_record(&changed).unwrap();
    let run = |bars| {
        let fixture = usdm_fixture(bars, funding_rows());
        let mut decisions = Vec::new();
        let snapshot = fixture.run_observing(|_, outcome| {
            if let EventOutcome::Market(bar) = outcome
                && bar.timestamp() < &stamp(BOUNDARY + 2 * MINUTE)
            {
                decisions.push((
                    bar.timestamp().clone(),
                    bar.values().to_vec(),
                    bar.intents()
                        .iter()
                        .map(|order| order.intent().clone())
                        .collect::<Vec<_>>(),
                ));
            }
            Ok(())
        });
        let prefix = snapshot
            .facts()
            .iter()
            .take_while(|event| event.input()["time"].as_u64().unwrap() < BOUNDARY + 2 * MINUTE)
            .map(|event| {
                (
                    event.input()["op"].clone(),
                    event.input()["time"].clone(),
                    event.input()["payload"].clone(),
                )
            })
            .collect::<Vec<_>>();
        let last_trade = trade_facts(&snapshot)[1]["ts_event"]["unix_nanos"]
            .as_u64()
            .unwrap();
        (decisions, prefix, last_trade)
    };
    let (original_decisions, original_prefix, original_fill) = run(bars());
    let (replayed_decisions, replayed_prefix, replayed_fill) = run(replacement);
    assert_eq!(original_decisions, replayed_decisions);
    assert_eq!(original_prefix, replayed_prefix);
    assert_eq!(original_fill, BOUNDARY + 2 * MINUTE);
    assert_eq!(replayed_fill, BOUNDARY + 3 * MINUTE);
}

#[test]
fn binance_usdm_visible_contract_bars_cannot_replace_a_missing_funding_mark() {
    let mut rows = funding_rows();
    rows[1]["facts"].as_array_mut().unwrap().remove(0);
    let fixture = usdm_fixture(bars(), rows);
    let mut task = OnlyAlphaRuntime::new()
        .unwrap()
        .backtest_perpetual(fixture.request())
        .unwrap();
    let failure = task.run(|_, _| Ok(())).unwrap_err();
    assert!(matches!(
        failure,
        crate::TradingRunError::Source(error)
            if error.0.contains("VENUE_FUNDING_UNRESOLVED")
                && error.0.contains("EXECUTION_FUNDING_MARK_MISSING")
    ));
    let session = task.session();
    assert_eq!(
        session
            .retained_facts()
            .iter()
            .filter(|f| f.input()["op"] == "FILL")
            .count(),
        2
    );
    assert!(
        session
            .retained_facts()
            .iter()
            .all(|f| f.input()["op"] != "FUNDING")
    );
    assert_eq!(session.account_snapshot().unwrap()["cash"], "101.87900000");
}

#[test]
fn binance_usdm_history_reference_at_the_boundary_does_not_supply_a_funding_pair() {
    let open_ms = BOUNDARY / 1_000_000 - 60_000;
    let raw = format!(
        r#"[{open_ms},"60001.0","60100.0","59990.0","60000.00","0",{},"0",0,"0","0","0"]"#,
        open_ms + 59_999
    );
    let raw_hash = digest(raw.as_bytes());
    for kind in ["MARK", "INDEX"] {
        let mut rows = funding_rows();
        let mut reference = rows[1]["facts"].as_array_mut().unwrap().remove(0);
        reference["kind"] = json!(kind);
        reference["revision"] = json!(0);
        reference["source_sequence"] = json!(open_ms / 60_000);
        reference["source_record_hash"] = json!(raw_hash);
        reference["provider_evidence_id"] = json!(format!("BINANCE-USDM-HISTORY-ROW-{raw_hash}"));
        let identity = format!(
            "onlyalpha.binance.usdm-reference-history-fact.v1\0BTCUSDT-PERP.BINANCE\x1f{kind}\x1f{open_ms}\x1f{DATA}\x1f60000"
        );
        reference["fact_id"] = json!(format!(
            "BINANCE-USDM-HISTORY-{kind}-{}",
            digest(identity.as_bytes())
        ));
        rows.as_array_mut().unwrap().push(json!({
            "raw": raw,
            "raw_sha256": raw_hash,
            "facts": [reference],
        }));
        let fixture = usdm_fixture(bars(), rows);
        let mut task = OnlyAlphaRuntime::new()
            .unwrap()
            .backtest_perpetual(fixture.request())
            .unwrap();
        let failure = task.run(|_, _| Ok(())).unwrap_err();
        assert!(matches!(
            failure,
            crate::TradingRunError::Source(error)
                if error.0.contains("VENUE_FUNDING_UNRESOLVED")
                    && error.0.contains("EXECUTION_FUNDING_MARK_MISSING")
        ));
        let session = task.session();
        assert_eq!(
            session
                .retained_facts()
                .iter()
                .filter(|f| f.input()["op"] == "FILL")
                .count(),
            2
        );
        assert!(
            session
                .retained_facts()
                .iter()
                .all(|f| f.input()["op"] != "FUNDING")
        );
        assert_eq!(session.account_snapshot().unwrap()["cash"], "101.87900000");
    }
}
