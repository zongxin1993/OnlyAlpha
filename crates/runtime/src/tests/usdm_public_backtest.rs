use super::*;
use onlyalpha_domain::{identifiers::OnlyInstrumentId, strategy::OrderIntent};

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

fn public_funding_row() -> Value {
    let rows: Value = serde_json::from_str(include_str!(
        "../../../../test-data/crypto-backtest/usdm-source-rows.json"
    ))
    .unwrap();
    rows[1].clone()
}

fn source_rows() -> Vec<Value> {
    let mut rows: Vec<Value> = serde_json::from_str(include_str!(
        "../../../../test-data/crypto-backtest/usdm-history-reference-rows.json"
    ))
    .unwrap();
    rows.push(public_funding_row());
    rows
}

fn history_row(kind: &str, closed_at: u64, visible_at: u64, price: &str) -> Value {
    let mut fact = source_rows()[0]["facts"][0].clone();
    let open_ms = (closed_at - MINUTE) / 1_000_000;
    let raw = json!([
        open_ms,
        price,
        price,
        price,
        price,
        "0",
        closed_at / 1_000_000 - 1,
        "0",
        0,
        "0",
        "0",
        "0"
    ])
    .to_string();
    let sha = digest(raw.as_bytes());
    fact["kind"] = json!(kind);
    fact["value"]["value"] = json!(price);
    fact["ts_event"] = json!(utc(closed_at));
    fact["ts_init"] = json!(utc(visible_at));
    fact["source_sequence"] = json!(open_ms / 60_000);
    fact["source_record_hash"] = json!(sha);
    fact["provider_evidence_id"] = json!(format!("BINANCE-USDM-HISTORY-ROW-{sha}"));
    fact["fact_id"] = json!(format!("TEST-USDM-HISTORY-{kind}-{sha}"));
    json!({"raw":raw,"raw_sha256":sha,"facts":[fact]})
}

fn replay(
    bars: Vec<OnlyBar>,
    reference_binding: &str,
    data_version: &str,
) -> SingleInstrumentReplay {
    let capture: Value = serde_json::from_str(include_str!(
        "../../../../test-data/crypto-backtest/usdm-contract-capture-v1.json"
    ))
    .unwrap();
    let pin = capture["fingerprint"].as_str().unwrap();
    let start = OnlyTimestamp::from_datetime(*bars[0].bar_start());
    let dataset_binding = fingerprint(&json!([pin, reference_binding]));
    let source = Source::new(
        pin,
        pin,
        &dataset_binding,
        data_version,
        1,
        bars.len() as u64,
    )
    .unwrap();
    SingleInstrumentReplay::new(source, bars, &start).unwrap()
}

fn usdm_fixture(bars: Vec<OnlyBar>, rows: Vec<Value>) -> BacktestFixture {
    usdm_fixture_at(
        bars,
        rows,
        [
            (BOUNDARY - MINUTE, 1, "60000"),
            (BOUNDARY + MINUTE, 3, "61000"),
        ],
        BOUNDARY + 3 * MINUTE + MICROSECOND,
        vec![BOUNDARY + 1_000_000_000],
    )
}

fn usdm_fixture_at(
    bars: Vec<OnlyBar>,
    rows: Vec<Value>,
    decisions: [(u64, i64, &str); 2],
    terminal_at: u64,
    clock_steps: Vec<u64>,
) -> BacktestFixture {
    let rows = Value::Array(rows);
    let cut = fingerprint(&rows);
    let first_fact = &rows[0]["facts"][0];
    let data_version = first_fact["data_version"].as_str().unwrap();
    let replay = replay(bars, &cut, data_version);
    let mut calendar_record = calendar().to_record();
    calendar_record["venue_id"]["value"] = json!("BINANCE");
    let calendar = OnlyTradingCalendar::from_record(&calendar_record).unwrap();
    let factors = vec![FrozenFactor {
        revision: "e".repeat(64),
        expression: NamedFactorExpr::compile("close", "$close").unwrap(),
    }];
    let entry = Scripted::<false>::ENTRY_POINT;
    let mut params = std::collections::BTreeMap::new();
    for (at, code, limit) in decisions {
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
        format!("expected_position_{}", decisions[1].0),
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
    terms["source"] = first_fact["source"].clone();
    terms["data_version"] = first_fact["data_version"].clone();
    terms["source_cut_sha256"] = json!(cut);
    terms["source_rows"] = rows;
    terms["execution_source_binding"] = json!(onlyalpha_broker::digest(venue.source_binding()));
    config["profiles"]["cluster"]["revision"] = json!(def.fingerprint());
    let configuration = RunConfiguration::from_record(config).unwrap();
    let terminal_at = i64::try_from(terminal_at).unwrap();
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

type ObservedDecisions = Vec<(OnlyTimestamp, Vec<OrderIntent>)>;

fn run_with_decisions(fixture: &BacktestFixture) -> (CompletedSession, ObservedDecisions) {
    let mut decisions = Vec::new();
    let result = fixture.run_observing(|_, outcome| {
        if let EventOutcome::Market(bar) = outcome {
            decisions.push((
                bar.timestamp().clone(),
                bar.intents()
                    .iter()
                    .map(|decision| decision.intent().clone())
                    .collect(),
            ));
        }
        Ok(())
    });
    (result, decisions)
}

fn fact_inputs(result: &CompletedSession, before: u64) -> Vec<&Value> {
    result
        .facts()
        .iter()
        .map(|event| event.input())
        .take_while(|input| input["time"].as_u64().unwrap() < before)
        .collect()
}

fn assert_index_change(
    original: &CompletedSession,
    alternate: &CompletedSession,
    alternate_price: &str,
) {
    let (original_index, original_economics): (Vec<_>, Vec<_>) = fact_inputs(original, u64::MAX)
        .into_iter()
        .partition(|input| input["op"] == "INDEX");
    let (alternate_index, alternate_economics): (Vec<_>, Vec<_>) = fact_inputs(alternate, u64::MAX)
        .into_iter()
        .partition(|input| input["op"] == "INDEX");
    assert_eq!(original_economics, alternate_economics);
    assert_eq!(original_index.len(), 1);
    assert_eq!(alternate_index.len(), 1);
    assert_eq!(original_index[0]["time"], alternate_index[0]["time"]);
    assert_ne!(original_index[0], alternate_index[0]);
    assert_eq!(
        alternate_index[0]["payload"]["fact"]["value"]["value"],
        alternate_price
    );
}

fn account_values(result: &CompletedSession, before: u64) -> Vec<Value> {
    result.economic_result()["account_equity_timeline"]
        .as_array()
        .unwrap()
        .iter()
        .take_while(|point| point["time"].as_u64().unwrap() < before)
        .map(|point| {
            let mut snapshot = point["snapshot"].as_object().unwrap().clone();
            // The evidence binds the Position configuration, including the source cut.
            snapshot.remove("position_evidence");
            Value::Object(snapshot)
        })
        .collect()
}

#[test]
fn binance_usdm_frozen_history_uses_the_public_strategy_and_accounts_exactly() {
    let rows = source_rows();
    let fixture = usdm_fixture(bars(), rows.clone());
    let output = fixture.run();
    let marks = output
        .facts()
        .iter()
        .filter(|event| event.input()["op"] == "MARK")
        .collect::<Vec<_>>();
    assert_eq!(marks.len(), 2);
    assert_eq!(marks[0].input()["payload"]["fact"], rows[0]["facts"][0]);
    assert_eq!(
        marks[0].input()["time"],
        BOUNDARY - 2 * MINUTE + 1_000_000_000
    );
    assert_eq!(marks[1].input()["payload"]["fact"], rows[2]["facts"][0]);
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
    assert_eq!(applied[0].input()["payload"]["fact"], rows[2]["facts"][1]);
    assert_eq!(
        applied[0].input()["payload"]["mark_fact_id"],
        marks[1].input()["payload"]["fact"]["fact_id"]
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
fn binance_usdm_ordinary_and_funding_marks_at_the_same_slot_follow_source_order() {
    let visible = BOUNDARY + 1_000_000_000;
    let mut rows = source_rows();
    let paired = rows[2]["facts"][0].clone();
    let rate = rows[2]["facts"][1].clone();
    let row = history_row("MARK", BOUNDARY, visible, "60500.00");
    let ordinary = row["facts"][0].clone();
    assert_eq!(paired["ts_event"], ordinary["ts_event"]);
    assert_eq!(paired["revision"], 1);
    assert_eq!(ordinary["revision"], 0);
    let pair_sequence = paired["source_sequence"].as_u64().unwrap();
    assert!(pair_sequence < ordinary["source_sequence"].as_u64().unwrap());
    rows.insert(2, row);
    let revised_at = visible + 1_000_000_000;
    let mut revision = history_row("MARK", BOUNDARY, revised_at, "60600.00");
    revision["facts"][0]["revision"] = json!(1);
    revision["facts"][0]["source_sequence"] = json!(pair_sequence - 1);
    let revised = revision["facts"][0].clone();
    rows.push(revision);
    let result = usdm_fixture(bars(), rows).run();

    let at_settlement: Vec<_> = result
        .facts()
        .iter()
        .map(|fact| fact.input())
        .filter(|input| input["time"] == visible)
        .collect();
    let [first, second, funding] = at_settlement.as_slice() else {
        panic!("unexpected settlement-time inputs: {at_settlement:?}")
    };
    assert_eq!(first["op"], "MARK");
    assert_eq!(first["payload"]["fact"], paired);
    assert_eq!(second["op"], "MARK");
    assert_eq!(second["payload"]["fact"], ordinary);
    assert_eq!(funding["op"], "FUNDING");
    assert_eq!(funding["payload"]["fact"], rate);
    assert_eq!(funding["payload"]["mark_fact_id"], paired["fact_id"]);
    let applied_revision = result
        .facts()
        .iter()
        .map(|fact| fact.input())
        .find(|input| input["payload"]["fact"] == revised)
        .unwrap();
    assert_eq!(applied_revision["time"], revised_at);
    assert_eq!(
        result.state()["execution"]["perpetual"]["latest_mark"],
        revised["fact_id"]
    );
    let booked = account_at_operation(&result, "FUNDING", 0);
    assert_eq!(booked["cash"], "99.92800000");
    assert_eq!(booked["unrealized_pnl"], "1.00000000");
}

#[test]
fn binance_usdm_future_mark_and_delayed_receive_preserve_the_visible_prefix() {
    let closed_at = BOUNDARY + MINUTE;
    let (baseline, baseline_decisions) = run_with_decisions(&usdm_fixture(bars(), source_rows()));
    let run = |price: &str, visible_at: u64, expected_pnl: &str, expected_maintenance: &str| {
        let mut rows = source_rows();
        let row = history_row("MARK", closed_at, visible_at, price);
        rows.push(row.clone());
        let (result, decisions) = run_with_decisions(&usdm_fixture(bars(), rows));
        let mark = result
            .facts()
            .iter()
            .find(|event| event.input()["payload"]["fact"] == row["facts"][0])
            .unwrap();
        assert_eq!(mark.input()["time"], visible_at);
        let account = account_at_operation(&result, "MARK", 2);
        assert_eq!(account["time"], visible_at);
        assert_eq!(account["unrealized_pnl"], expected_pnl);
        assert_eq!(account["maintenance_required"], expected_maintenance);
        let fills = trade_facts(&result);
        assert_eq!(fills.len(), 2);
        for (fill, (price, time)) in fills
            .iter()
            .zip([("60000.00", BOUNDARY), ("61000.00", BOUNDARY + 2 * MINUTE)])
        {
            assert_eq!(fill["price"]["value"], price);
            assert_eq!(fill["quantity"]["value"], "0.002");
            assert_eq!(fill["ts_event"]["unix_nanos"], time);
        }
        assert_eq!(
            result.economic_result()["final_account"]["cash"],
            "101.86700000"
        );
        let prefix = fact_inputs(&baseline, visible_at);
        assert!(prefix.iter().any(|input| input["op"] == "FILL"));
        assert!(prefix.iter().any(|input| input["op"] == "FUNDING"));
        assert_eq!(fact_inputs(&result, visible_at), prefix);
        assert_eq!(
            account_values(&result, visible_at),
            account_values(&baseline, visible_at)
        );
        assert_eq!(decisions, baseline_decisions);
    };
    run("61000.00", closed_at, "2.00000000", "0.48800000");
    run("62000.00", closed_at, "4.00000000", "0.49600000");
    run(
        "62000.00",
        closed_at + MICROSECOND,
        "4.00000000",
        "0.49600000",
    );
}

#[test]
fn binance_usdm_marks_received_with_a_bar_apply_by_slot_before_its_fill() {
    let at = BOUNDARY + 2 * MINUTE;
    let earlier = history_row("MARK", at - MINUTE, at, "60500.00");
    let latest = history_row("MARK", at, at, "62000.00");
    let mut rows = source_rows();
    rows.extend([latest.clone(), earlier.clone()]);
    let output = usdm_fixture(bars(), rows).run();
    let boundary_inputs = output
        .facts()
        .iter()
        .filter(|event| event.input()["time"] == at)
        .map(|event| event.input())
        .filter(|input| matches!(input["op"].as_str(), Some("MARK" | "FILL")))
        .collect::<Vec<_>>();
    assert_eq!(boundary_inputs.len(), 3);
    assert_eq!(boundary_inputs[0]["op"], "MARK");
    assert_eq!(boundary_inputs[0]["payload"]["fact"], earlier["facts"][0]);
    assert_eq!(boundary_inputs[1]["op"], "MARK");
    assert_eq!(boundary_inputs[1]["payload"]["fact"], latest["facts"][0]);
    assert_eq!(boundary_inputs[2]["op"], "FILL");
    assert_eq!(
        account_at_operation(&output, "MARK", 2)["unrealized_pnl"],
        "1.00000000"
    );
    assert_eq!(
        account_at_operation(&output, "MARK", 3)["unrealized_pnl"],
        "4.00000000"
    );
    assert_eq!(trade_facts(&output)[1]["price"]["value"], "61000.00");
    assert_eq!(
        output.economic_result()["final_account"]["occupied_margin"],
        "0.00000000"
    );
}

#[test]
fn binance_usdm_index_change_preserves_economics_but_is_bound_to_the_run() {
    let original = usdm_fixture(bars(), source_rows());
    let mut rows = source_rows();
    let closed_at = BOUNDARY - 2 * MINUTE;
    rows[1] = history_row("INDEX", closed_at, closed_at + 1_000_000_000, "57000.00");
    let alternate = usdm_fixture(bars(), rows);
    assert_ne!(
        original.binding.record()["input_pin"],
        alternate.binding.record()["input_pin"]
    );
    assert_ne!(
        original.configuration.fingerprint(),
        alternate.configuration.fingerprint()
    );
    assert_ne!(
        original.binding.fingerprint(),
        alternate.binding.fingerprint()
    );

    let runtime = OnlyAlphaRuntime::new().unwrap();
    let mut request = original.request();
    request.replay = &alternate.replay;
    assert_eq!(
        runtime.backtest_perpetual(request).err().unwrap().0,
        "BACKTEST_REPLAY_PERPETUAL_RUN_BINDING"
    );
    let mut request = original.request();
    request.configuration = &alternate.configuration;
    assert_eq!(
        runtime.backtest_perpetual(request).err().unwrap().0,
        "BACKTEST_REPLAY_PERPETUAL_RUN_BINDING"
    );

    let (original, original_decisions) = run_with_decisions(&original);
    let (alternate, alternate_decisions) = run_with_decisions(&alternate);
    assert_eq!(original_decisions, alternate_decisions);
    assert_index_change(&original, &alternate, "57000.00");
    assert_eq!(
        account_values(&original, u64::MAX),
        account_values(&alternate, u64::MAX)
    );
    for field in ["final_positions", "final_allocations", "final_ledgers"] {
        assert_eq!(
            original.economic_result()[field],
            alternate.economic_result()[field],
            "{field}"
        );
    }
}

#[test]
fn binance_usdm_run_refuses_a_mark_received_before_its_slot_closed() {
    let fixture = usdm_fixture(bars(), source_rows());
    let mut record = fixture.configuration.record().clone();
    let terms = &mut record["perpetual"];
    let closed_at = BOUNDARY - 2 * MINUTE;
    terms["source_rows"][0]["facts"][0]["ts_init"] = json!(utc(closed_at - MICROSECOND));
    terms["source_cut_sha256"] = json!(fingerprint(&terms["source_rows"]));
    let error = RunConfiguration::from_record(record).unwrap_err();
    assert!(
        error
            .0
            .contains("tick timestamps, sequence or source are invalid"),
        "{error}"
    );
}

#[test]
fn binance_usdm_mark_received_after_the_terminal_does_not_enter_the_ledger() {
    let original = usdm_fixture(bars(), source_rows());
    let terminal = original.terminal_at as u64;
    let mut rows = source_rows();
    rows.push(history_row(
        "MARK",
        BOUNDARY + 3 * MINUTE,
        terminal + MICROSECOND,
        "1.00",
    ));
    let alternate = usdm_fixture(bars(), rows);
    assert_ne!(
        original.binding.fingerprint(),
        alternate.binding.fingerprint()
    );
    let (original, original_decisions) = run_with_decisions(&original);
    let (alternate, alternate_decisions) = run_with_decisions(&alternate);
    assert_eq!(original_decisions, alternate_decisions);
    assert_eq!(
        fact_inputs(&original, u64::MAX),
        fact_inputs(&alternate, u64::MAX)
    );
    assert_eq!(
        account_values(&original, u64::MAX),
        account_values(&alternate, u64::MAX)
    );
}

#[test]
fn binance_usdm_rejects_replaced_policy_or_bar_under_the_original_run() {
    let fixture = usdm_fixture(bars(), source_rows());
    let runtime = OnlyAlphaRuntime::new().unwrap();
    let cut = fixture.configuration.record()["perpetual"]["source_cut_sha256"]
        .as_str()
        .unwrap();
    let mut replacement = bars();
    let mut changed = replacement[5].to_record();
    for field in ["open", "high", "low", "close"] {
        changed[field]["value"] = json!("62000.00");
    }
    replacement[5] = OnlyBar::from_record(&changed).unwrap();
    let alternate = replay(replacement, cut, DATA);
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
        let fixture = usdm_fixture(bars, source_rows());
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
    let mut rows = source_rows();
    rows[2]["facts"].as_array_mut().unwrap().remove(0);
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
    for kind in ["MARK", "INDEX"] {
        let mut rows = source_rows();
        rows[2]["facts"].as_array_mut().unwrap().remove(0);
        rows.push(history_row(
            kind,
            BOUNDARY,
            BOUNDARY + 1_000_000_000,
            "60000.00",
        ));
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

const ARCHIVE_SECOND: u64 = 1_000_000_000;
const ARCHIVE_MARK_CLOSE: u64 = BOUNDARY - 2 * MINUTE;
const ARCHIVE_TERMINAL: u64 = BOUNDARY - MINUTE + 2 * ARCHIVE_SECOND;
const ARCHIVE_MARK: &str = "1788249420000,78614.70000000,78614.80000000,78588.50000000,78599.40000000,0,1788249479999,0,60,0,0,0";
const ARCHIVE_INDEX: &str = "1788249420000,78649.72847826,78649.74804348,78621.08478261,78624.38739130,0,1788249479999,0,60,0,0,0";

fn archive_reference_row(kind: &str, raw: &str, delay: u64) -> Value {
    let fields: Vec<_> = raw.split(',').collect();
    let open_ms = fields[0].parse::<u64>().unwrap();
    let closed_at = open_ms * 1_000_000 + MINUTE;
    let row_sha = digest(raw.as_bytes());
    let instrument: OnlyInstrumentId = "BTCUSDT-PERP.BINANCE".parse().unwrap();
    let policy_bound_id = fingerprint(&json!([kind, row_sha, delay]));
    json!({
        "raw": raw,
        "raw_sha256": row_sha,
        "facts": [{
            "schema_version": 2,
            "instrument_id": instrument.to_record(),
            "kind": kind,
            "value": {"schema_version": 1, "value": fields[4], "precision": 8},
            "source": "BINANCE_USDM_ARCHIVE_BACKTEST",
            "source_sequence": open_ms / 60_000,
            "provider_evidence_id": format!("TEST-ARCHIVE-ROW-{row_sha}"),
            "source_record_hash": row_sha,
            "ts_event": utc(closed_at),
            "ts_init": utc(closed_at + delay),
            "data_version": "binance-usdm-archive-replay-v1",
            "fact_id": format!("TEST-ARCHIVE-REPLAY-{policy_bound_id}"),
            "revision": 0
        }]
    })
}

fn archive_rows(mark_delay: u64, index_row: &str) -> Vec<Value> {
    [
        ("MARK", "1788249300000,78615.10000000,78650.00000000,78615.00000000,78633.31277536,0,1788249359999,0,60,0,0,0", ARCHIVE_SECOND),
        ("MARK", "1788249360000,78633.31277536,78634.80000000,78614.70000000,78614.70000000,0,1788249419999,0,60,0,0,0", ARCHIVE_SECOND),
        ("MARK", ARCHIVE_MARK, mark_delay),
        ("INDEX", index_row, ARCHIVE_SECOND),
    ]
    .map(|(kind, raw, delay)| archive_reference_row(kind, raw, delay))
    .into()
}

fn archive_fixture(rows: Vec<Value>, terminal: u64, clock_steps: Vec<u64>) -> BacktestFixture {
    // Fixed Contract OHLC vectors from 2026-09-01 07:54–07:58 UTC.
    let template = bars()[0].to_record();
    let bars = [
        ["78612.60", "78631.30", "78612.60", "78615.00"],
        ["78615.00", "78650.10", "78615.00", "78630.50"],
        ["78630.40", "78634.80", "78614.70", "78614.80"],
        ["78614.80", "78627.40", "78588.00", "78599.50"],
        ["78599.40", "78599.50", "78580.30", "78591.00"],
    ]
    .into_iter()
    .enumerate()
    .map(|(slot, prices)| {
        let mut record = template.clone();
        let opened_at = BOUNDARY - (6 - slot as u64) * MINUTE;
        record["bar_start"] = json!(utc(opened_at));
        record["bar_end"] = json!(utc(opened_at + MINUTE));
        record["ts_event"] = record["bar_end"].clone();
        record["ts_init"] = record["bar_end"].clone();
        for (field, price) in ["open", "high", "low", "close"].into_iter().zip(prices) {
            record[field]["value"] = json!(price);
        }
        OnlyBar::from_record(&record).unwrap()
    })
    .collect();
    usdm_fixture_at(
        bars,
        rows,
        [
            (BOUNDARY - 3 * MINUTE, 1, "78614.90"),
            (ARCHIVE_MARK_CLOSE, 3, "78599.40"),
        ],
        terminal,
        clock_steps,
    )
}

#[test]
fn binance_usdm_archive_mark_applies_only_at_its_bound_simulated_visibility() {
    let original_rows = archive_rows(ARCHIVE_SECOND, ARCHIVE_INDEX);
    let delayed_rows = archive_rows(2 * ARCHIVE_SECOND, ARCHIVE_INDEX);
    assert_eq!(
        original_rows[2]["raw_sha256"],
        delayed_rows[2]["raw_sha256"]
    );
    let original = archive_fixture(original_rows, ARCHIVE_TERMINAL, vec![]);
    let delayed = archive_fixture(delayed_rows, ARCHIVE_TERMINAL, vec![]);
    assert_ne!(
        original.binding.fingerprint(),
        delayed.binding.fingerprint()
    );
    assert_ne!(
        original.binding.record()["input_pin"],
        delayed.binding.record()["input_pin"]
    );
    let runtime = OnlyAlphaRuntime::new().unwrap();
    let mut request = original.request();
    request.configuration = &delayed.configuration;
    assert_eq!(
        runtime.backtest_perpetual(request).err().unwrap().0,
        "BACKTEST_REPLAY_PERPETUAL_RUN_BINDING"
    );
    let mut request = original.request();
    request.replay = &delayed.replay;
    assert_eq!(
        runtime.backtest_perpetual(request).err().unwrap().0,
        "BACKTEST_REPLAY_PERPETUAL_RUN_BINDING"
    );

    let (original, original_decisions) = run_with_decisions(&original);
    let (delayed, delayed_decisions) = run_with_decisions(&delayed);
    let visible = ARCHIVE_MARK_CLOSE + ARCHIVE_SECOND;
    let prefix = fact_inputs(&original, visible);
    assert!(prefix.iter().any(|input| input["op"] == "FILL"));
    assert_eq!(fact_inputs(&delayed, visible), prefix);
    assert_eq!(
        account_values(&original, visible),
        account_values(&delayed, visible)
    );
    assert_eq!(original_decisions, delayed_decisions);
    for (result, at) in [(&original, visible), (&delayed, visible + ARCHIVE_SECOND)] {
        let account = account_at_operation(result, "MARK", 2);
        assert_eq!(account["time"], at);
        assert_eq!(account["unrealized_pnl"], "-0.03100000");
        let fills = trade_facts(result);
        assert_eq!(fills.len(), 2);
        assert_eq!(fills[0]["price"]["value"], "78614.90");
        assert_eq!(fills[1]["price"]["value"], "78599.40");
        assert_eq!(
            result.economic_result()["final_account"]["cash"],
            "99.81178570"
        );
    }
}

#[test]
fn binance_usdm_late_ordinary_revisions_preserve_the_active_mark_and_trades() {
    let old_close = ARCHIVE_MARK_CLOSE - MINUTE;
    let first_observed = ARCHIVE_MARK_CLOSE + ARCHIVE_SECOND + MICROSECOND;
    let visible = ARCHIVE_MARK_CLOSE + 2 * ARCHIVE_SECOND;
    let old_index = "1788249360000,78649.72847826,78649.74804348,78621.08478261,78624.38739130,0,1788249419999,0,60,0,0,0";
    let mut original_rows = archive_rows(ARCHIVE_SECOND, ARCHIVE_INDEX);
    let latest_mark = original_rows[2]["facts"][0]["fact_id"].clone();
    let old_mark = original_rows[1]["raw"].as_str().unwrap().to_owned();
    original_rows[1] = archive_reference_row("MARK", &old_mark, first_observed - old_close);
    original_rows.push(archive_reference_row(
        "INDEX",
        old_index,
        first_observed - old_close,
    ));
    let run = |rows| {
        let fixture = archive_fixture(rows, ARCHIVE_TERMINAL, vec![]);
        let mut market = Vec::new();
        let result = fixture.run_observing(|_, outcome| {
            if let EventOutcome::Market(bar) = outcome {
                market.push((
                    bar.timestamp().clone(),
                    bar.values().to_vec(),
                    bar.intents().to_vec(),
                ));
            }
            Ok(())
        });
        assert_eq!(
            result.state()["execution"]["perpetual"]["latest_mark"],
            latest_mark
        );
        assert_eq!(
            result.economic_result()["final_account"]["cash"],
            "99.81178570"
        );
        (result, market)
    };
    let account_by_trade = |result: &CompletedSession| {
        let trades = result
            .facts()
            .iter()
            .map(|fact| fact.input())
            .filter(|input| input["op"] == "FILL")
            .map(|input| {
                (
                    input["runtime_sequence"].as_u64().unwrap(),
                    &input["payload"]["broker"]["record"]["payload"]["fill"]["trade_id"],
                )
            })
            .collect::<std::collections::BTreeMap<_, _>>();
        let mut accounts = account_values(result, u64::MAX);
        // The extra observations move later runtime sequences, while the original trade stays the same.
        for account in &mut accounts {
            if let Some(sequence) = account["trade_sequence"].as_u64() {
                account["trade_sequence"] = trades[&sequence].clone();
            }
        }
        accounts
    };
    let (original, decisions) = run(original_rows.clone());
    for (mark_price, index_price) in [
        ("78615.10", "78623.11111111"),
        ("78615.20", "78623.22222222"),
    ] {
        let mut rows = original_rows.clone();
        let mark = old_mark.replace("78614.70000000", mark_price);
        let index = old_index.replace("78624.38739130", index_price);
        for (kind, raw) in [("MARK", mark), ("INDEX", index)] {
            let mut revision = archive_reference_row(kind, &raw, visible - old_close);
            revision["facts"][0]["revision"] = json!(1);
            rows.push(revision);
        }
        let (revised, revised_decisions) = run(rows);
        let prefix = fact_inputs(&original, visible);
        assert!(prefix.iter().any(|input| input["op"] == "FILL"));
        let first_old: Vec<_> = prefix
            .iter()
            .filter(|input| input["time"] == first_observed)
            .map(|input| {
                (
                    input["op"].as_str().unwrap(),
                    input["payload"]["fact"]["revision"].clone(),
                )
            })
            .collect();
        assert_eq!(first_old, [("INDEX", json!(0)), ("MARK", json!(0))]);
        assert_eq!(fact_inputs(&revised, visible), prefix);
        assert_eq!(revised_decisions, decisions);
        assert_eq!(trade_facts(&revised), trade_facts(&original));
        let delivered: Vec<_> = fact_inputs(&revised, u64::MAX)
            .into_iter()
            .filter(|input| input["payload"]["fact"]["revision"] == 1)
            .map(|input| {
                (
                    input["op"].as_str().unwrap(),
                    input["time"].as_u64().unwrap(),
                    input["payload"]["fact"]["value"]["value"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            delivered,
            [
                ("INDEX", visible, index_price),
                ("MARK", visible, mark_price)
            ]
        );
        assert_eq!(
            account_values(&revised, visible),
            account_values(&original, visible)
        );
        assert_eq!(account_by_trade(&revised), account_by_trade(&original));
    }

    let mut unrelated = archive_reference_row("MARK", &old_mark, visible - old_close);
    unrelated["facts"][0]["revision"] = json!(1);
    unrelated["facts"][0]["instrument_id"]["symbol"]["value"] = json!("ETHUSDT-PERP");
    let fixture = archive_fixture(original_rows, ARCHIVE_TERMINAL, vec![]);
    let mut configuration = fixture.configuration.record().clone();
    let terms = &mut configuration["perpetual"];
    terms["source_rows"].as_array_mut().unwrap().push(unrelated);
    terms["source_cut_sha256"] = json!(fingerprint(&terms["source_rows"]));
    let failure = RunConfiguration::from_record(configuration).unwrap_err();
    assert_eq!(failure.0, "EXECUTION_MARK_SCOPE");
}

#[test]
fn binance_usdm_current_mark_revision_after_a_fill_does_not_revalue_the_older_slot() {
    let mark_slot = ARCHIVE_MARK_CLOSE - MINUTE;
    let visible = ARCHIVE_MARK_CLOSE + 2 * ARCHIVE_SECOND;
    let mut rows = archive_rows(ARCHIVE_SECOND, ARCHIVE_INDEX);
    rows.remove(2);
    let raw = rows[1]["raw"]
        .as_str()
        .unwrap()
        .replace("78614.70000000", "78615.10000000");
    let original = archive_fixture(rows.clone(), ARCHIVE_TERMINAL, vec![]).run();
    let mut revision = archive_reference_row("MARK", &raw, visible - mark_slot);
    revision["facts"][0]["revision"] = json!(1);
    let revised_fact = revision["facts"][0].clone();
    rows.push(revision);
    let revised = archive_fixture(rows, ARCHIVE_TERMINAL, vec![]).run();

    let prefix = fact_inputs(&original, visible);
    let fills: Vec<_> = prefix
        .iter()
        .filter(|input| input["op"] == "FILL")
        .collect();
    assert_eq!(fills.len(), 1);
    let fill_at = fills[0]["payload"]["broker"]["record"]["ts_event"]
        .as_u64()
        .unwrap();
    assert!(mark_slot < fill_at && fill_at < visible);
    assert_eq!(fact_inputs(&revised, visible), prefix);

    let applied = fact_inputs(&revised, visible + 1);
    assert_eq!(applied.len(), prefix.len() + 1);
    let mark = applied.last().unwrap();
    assert_eq!(mark["op"], "MARK");
    assert_eq!(mark["time"], visible);
    assert_eq!(mark["payload"]["fact"], revised_fact);
    assert_eq!(
        revised.state()["execution"]["perpetual"]["latest_mark"],
        revised_fact["fact_id"]
    );
    assert_eq!(
        account_values(&revised, visible + 1),
        account_values(&original, visible + 1)
    );
}

#[test]
fn binance_usdm_archive_run_rejects_replaced_derived_mark_price_with_rehashed_cut() {
    let original_rows = archive_rows(ARCHIVE_SECOND, ARCHIVE_INDEX);
    let mut replaced_rows = original_rows.clone();
    replaced_rows[2]["facts"][0]["value"]["value"] = json!("78599.41000000");
    for field in ["raw", "raw_sha256"] {
        assert_eq!(replaced_rows[2][field], original_rows[2][field]);
    }
    assert_eq!(
        replaced_rows[2]["facts"][0]["ts_init"],
        original_rows[2]["facts"][0]["ts_init"]
    );

    let original = archive_fixture(original_rows, ARCHIVE_TERMINAL, vec![]);
    let replaced = archive_fixture(replaced_rows, ARCHIVE_TERMINAL, vec![]);
    let original_terms = &original.configuration.record()["perpetual"];
    let replaced_terms = &replaced.configuration.record()["perpetual"];
    assert_eq!(
        replaced_terms["source_cut_sha256"],
        fingerprint(&replaced_terms["source_rows"])
    );
    assert_ne!(
        replaced_terms["source_cut_sha256"],
        original_terms["source_cut_sha256"]
    );

    let runtime = OnlyAlphaRuntime::new().unwrap();
    let mut request = replaced.request();
    request.binding = &original.binding;
    assert_eq!(
        runtime.backtest_perpetual(request).err().unwrap().0,
        "BACKTEST_REPLAY_PERPETUAL_RUN_BINDING"
    );
}

#[test]
fn binance_usdm_archive_index_changes_the_bound_input_without_changing_economics() {
    let altered_index = ARCHIVE_INDEX.replace("78624.38739130", "78625.38739130");
    let original = archive_fixture(
        archive_rows(ARCHIVE_SECOND, ARCHIVE_INDEX),
        ARCHIVE_TERMINAL,
        vec![],
    );
    let alternate = archive_fixture(
        archive_rows(ARCHIVE_SECOND, &altered_index),
        ARCHIVE_TERMINAL,
        vec![],
    );
    assert_ne!(
        original.binding.fingerprint(),
        alternate.binding.fingerprint()
    );
    let (original, original_decisions) = run_with_decisions(&original);
    let (alternate, alternate_decisions) = run_with_decisions(&alternate);
    assert_eq!(original_decisions, alternate_decisions);
    assert_index_change(&original, &alternate, "78625.38739130");
    assert_eq!(
        account_values(&original, u64::MAX),
        account_values(&alternate, u64::MAX)
    );
}

#[test]
fn binance_usdm_archive_reference_rows_cannot_complete_a_funding_boundary() {
    let mut rows = archive_rows(ARCHIVE_SECOND, ARCHIVE_INDEX);
    let boundary_mark = archive_reference_row(
        "MARK",
        "1788249540000,78591.12050975,78591.12050975,78591.12050975,78591.12050975,0,1788249599999,0,60,0,0,0",
        ARCHIVE_SECOND,
    );
    rows.push(boundary_mark);
    let terminal = BOUNDARY + 2 * ARCHIVE_SECOND;
    let fixture = archive_fixture(rows, terminal, vec![BOUNDARY + ARCHIVE_SECOND]);
    let mut task = OnlyAlphaRuntime::new()
        .unwrap()
        .backtest_perpetual(fixture.request())
        .unwrap();
    let failure = task.run(|_, _| Ok(())).unwrap_err();
    assert!(matches!(
        failure,
        crate::TradingRunError::Source(error)
            if error.0 == format!("VENUE_FUNDING_BOUNDARY_MISSING: {BOUNDARY}")
    ));
    assert!(
        task.session()
            .retained_facts()
            .iter()
            .all(|f| f.input()["op"] != "FUNDING")
    );
}
