//! 使用受控时钟、合成标的和冻结规则核对单标的全仓回测。
use super::*;

const OPEN: u64 = BOUNDARY - 4 * MINUTE;
const FILL: u64 = OPEN + MINUTE;
const STRESS: u64 = FILL + MINUTE / 2;

fn mark(at: u64, price: &str, sequence: u64) -> Value {
    let mut fact = fixture_record()["inputs"][0]["payload"]["fact"].clone();
    let raw = json!({"at":utc(at),"price":price}).to_string();
    let sha = digest(raw.as_bytes());
    fact["ts_event"] = json!(utc(at));
    fact["ts_init"] = fact["ts_event"].clone();
    fact["fact_id"] = json!(format!("mark-{sequence}"));
    fact["source_sequence"] = json!(sequence);
    fact["provider_evidence_id"] = json!(format!("source-row-{sequence}"));
    fact["source_record_hash"] = json!(sha);
    fact["value"]["value"] = json!(price);
    // 标记价声明的精度独立于本次报价的小数位数和普通订单的两位精度。
    fact["value"]["precision"] = json!(8);
    json!({"raw_sha256":sha,"raw":raw,"facts":[fact]})
}

fn cross_venue() -> Value {
    json!({"matching":{"type":"NEXT_BAR_LINEAR_PERPETUAL_CROSS_V1"}})
}

fn model(events: Value) -> Value {
    json!({"schema_version":1,"model":"ONLYALPHA_CROSS_MARK_V1","adl_events":events})
}

fn resting(side: OnlyPositionSide) -> OrderStep<'static> {
    OrderStep {
        at: FILL,
        side,
        effect: OnlyPositionEffect::Close,
        quantity: "1",
        limit: if side == OnlyPositionSide::Long {
            "150"
        } else {
            "50"
        },
    }
}

fn fixture(
    side: OnlyPositionSide,
    at: u64,
    price: &str,
    events: Value,
    later: Vec<OrderStep<'_>>,
) -> BacktestFixture {
    let mut orders = vec![OrderStep {
        at: OPEN,
        side,
        effect: OnlyPositionEffect::Open,
        quantity: "4",
        limit: "100",
    }];
    orders.extend(later);
    let mut rows = vec![mark(OPEN, "100.00", 48), mark(at, price, 49)];
    // 同一根 BAR 内的标记价短暂越线不能因收盘前恢复而被漏掉。
    if at < FILL + MINUTE {
        rows.push(mark(FILL + MINUTE, "100.00", 50));
    }
    BacktestFixture::with_economics(
        (0..=if at > FILL + MINUTE { 3 } else { 2 })
            .map(|i| bar(OPEN + i * MINUTE, "100.00"))
            .collect(),
        &orders,
        Value::Array(rows),
        cross_venue(),
        vec![],
        FixtureEconomics {
            opening_fee: "0.2",
            forced_reductions: Some(model(events)),
            ..FixtureEconomics::default()
        },
    )
}

fn run_and_read(fixture: &BacktestFixture) -> CompletedSession {
    let (result, venue) = fixture.run_with_venue(|_, _| Ok(()));
    let verified = fixture
        .read_funded_result(
            result.economic_result(),
            result.account_checkpoint(),
            &venue,
        )
        .unwrap();
    assert_eq!(verified.equity_points(), result.equity_points());
    result
}

#[test]
fn maintenance_equality_closes_at_visible_mark_and_charges_both_fees() {
    // 100 - 4 × 0.2 + (56 - 100) × 4 × 0.5 = 11.2 = 56 × 4 × 0.5 × 10%。
    let result = run_and_read(&fixture(
        OnlyPositionSide::Long,
        STRESS,
        "56.00",
        json!([]),
        vec![],
    ));
    let fills = trade_facts(&result);
    assert_eq!(fills.len(), 2);
    assert_eq!(fills[1]["ts_event"]["unix_nanos"], STRESS);
    assert_eq!(fills[1]["quantity"]["value"], "4");
    assert_eq!(fills[1]["price"]["value"], "56.00");
    assert_eq!(fills[1]["price"]["precision"], 8);
    assert_eq!(fills[1]["reference_price"], fills[1]["price"]);
    assert_eq!(fills[1]["liquidity_side"], "TAKER");
    let account = &result.economic_result()["final_account"];
    assert_eq!(account["cash"], "11.00000000");
    assert_eq!(account["fees"], "1.00000000");
    assert_eq!(account["occupied_margin"], "0.00000000");
}

#[test]
fn cold_read_requires_the_mark_before_the_reference_time_step() {
    let case = fixture(OnlyPositionSide::Long, STRESS, "56.00", json!([]), vec![]);
    let (result, venue) = case.run_with_venue(|_, _| Ok(()));
    let at = result
        .facts()
        .iter()
        .position(|event| event.input()["op"] == "MARK" && event.input()["time"] == STRESS)
        .unwrap();
    let (bytes, _) = venue.funding_source_trace().unwrap();
    let mut trace: Value = serde_json::from_slice(&bytes).unwrap();
    let step = trace["application_order"]["anchors"][at][0]
        .as_u64()
        .unwrap() as usize;
    assert_eq!(
        trace["steps"][step]["action"],
        json!({"kind":"REFERENCE","at":STRESS})
    );
    trace["application_order"]["anchors"][at][0] = json!(step + 1);
    let reordered = serde_json::to_vec(&trace).unwrap();
    let check = case.read_funded_trace(
        result.economic_result(),
        result.account_checkpoint(),
        case.terminal_at,
        &reordered,
        &digest(&reordered),
    );
    assert_eq!(check.err().unwrap().0, "RESULT_FINITE_APPLICATION_ORDER");
}

#[test]
fn insufficient_available_margin_alone_does_not_trigger_liquidation() {
    let above = run_and_read(&fixture(
        OnlyPositionSide::Long,
        STRESS,
        "56.01",
        json!([]),
        vec![],
    ));
    assert_eq!(trade_facts(&above).len(), 1);
    let account = account_at_operation(&above, "MARK", 1);
    assert_eq!(account["collateral"], "11.22000000");
    assert_eq!(account["maintenance_required"], "11.20200000");
    assert_eq!(account["available_margin"], "-28.78000000");
    assert_eq!(
        above.economic_result()["final_account"]["cash"],
        "99.20000000"
    );
}

fn boundary_fixture(price: &str) -> BacktestFixture {
    BacktestFixture::with_economics(
        vec![bar(BOUNDARY - MINUTE, "100.00"), bar(BOUNDARY, "100.00")],
        &[OrderStep {
            at: BOUNDARY - MINUTE,
            side: OnlyPositionSide::Long,
            effect: OnlyPositionEffect::Open,
            quantity: "4",
            limit: "100",
        }],
        json!([
            mark(BOUNDARY - MINUTE, "100.00", 49),
            funding_row(BOUNDARY, BOUNDARY, price, "0.001", 50)
        ]),
        cross_venue(),
        vec![BOUNDARY + MICROSECOND],
        FixtureEconomics {
            opening_fee: "0.2",
            forced_reductions: Some(model(json!([]))),
            ..FixtureEconomics::default()
        },
    )
}

#[test]
fn funding_can_trigger_reduction_after_the_boundary_fill() {
    let result = run_and_read(&boundary_fixture("56.01"));
    let fills = trade_facts(&result);
    assert_eq!(fills.len(), 2);
    assert_eq!(fills[1]["ts_event"]["unix_nanos"], BOUNDARY + MICROSECOND);
    // 56.01 本身未触发。原仓应付 56.01 × 2 × 0.001，结算后权益跌破维持要求。
    assert_eq!(
        account_at_operation(&result, "FUNDING", 0)["cash"],
        "99.08798000"
    );
    assert_eq!(
        result.economic_result()["final_account"]["cash"],
        "10.90798000"
    );
}

#[test]
fn unproved_due_funding_stops_the_frame_before_a_forced_order_or_callback() {
    let case = boundary_fixture("56.00");
    let runtime = OnlyAlphaRuntime::new().unwrap();
    let mut task = runtime.backtest_perpetual(case.request()).unwrap();
    let run = task.run(|_, outcome| {
        if let EventOutcome::Market(bar) = outcome {
            assert!(bar.timestamp() < &stamp(BOUNDARY));
        }
        Ok(())
    });
    assert!(
        matches!(run, Err(crate::TradingRunError::Source(ref e)) if e.0 == "MEMORY_PERPETUAL_FUNDING_UNRESOLVED"),
        "{run:?}"
    );
}

#[test]
fn cross_venue_and_frozen_model_must_match_in_both_directions() {
    let runtime = OnlyAlphaRuntime::new().unwrap();
    let mut cross = fixture(OnlyPositionSide::Long, STRESS, "56.00", json!([]), vec![]);
    let mut ordinary = golden_fixture(OnlyPositionSide::Long, vec![BOUNDARY + MICROSECOND]);
    std::mem::swap(&mut cross.venue_config, &mut ordinary.venue_config);
    for case in [cross, ordinary] {
        assert_eq!(
            runtime.backtest_perpetual(case.request()).err().unwrap().0,
            "BACKTEST_REPLAY_PERPETUAL_RUN_BINDING"
        );
    }
}

fn adl() -> Value {
    json!({"id":"adl-1","mark_fact_id":"mark-49","opening_trade":"virtual-trade-00000001",
           "position_side":"LONG","quantity":"1"})
}

fn assert_system_admission(
    events: &[std::sync::Arc<crate::AppliedEvent>],
    at: u64,
    kind: &str,
    expected_cancels: usize,
) {
    let at_mark = events
        .iter()
        .map(|item| item.input())
        .filter(|input| input["time"] == at)
        .collect::<Vec<_>>();
    let terminal = at_mark
        .iter()
        .rposition(|input| input["op"] == "TERMINAL")
        .unwrap();
    let admitted = at_mark[terminal + 1];
    let request = &admitted["payload"]["request"];
    let metadata = &request["metadata"];
    let mut pending = None;
    let mut confirmed = 0;
    for input in &at_mark[..=terminal] {
        let order = &input["payload"]["order"];
        match input["op"].as_str().unwrap() {
            "CANCEL" => assert!(pending.replace(order).is_none()),
            "TERMINAL" => {
                assert_eq!(pending.take(), Some(order));
                assert_eq!(input["payload"]["broker"]["record"]["kind"], "CANCELLED");
                confirmed += 1;
            }
            "MARK" | "ACCEPT" => (),
            _ => panic!("unexpected operation before cancellation: {input}"),
        }
    }
    assert_eq!(confirmed, expected_cancels);
    assert_eq!(admitted["op"], "ADMIT");
    assert_eq!(
        admitted["source_ref"],
        format!("SYSTEM-REDUCE-{}", admitted["runtime_sequence"])
    );
    assert_eq!(request["request_id"]["value"], admitted["source_ref"]);
    assert_eq!(
        request["execution_intent"]["exposure_constraint"],
        "REDUCE_ONLY"
    );
    assert_eq!(metadata["onlyalpha_reduction"], kind);
    assert_eq!(metadata["mark_fact_id"], "mark-49");
    assert_eq!(metadata["opening_trade"], "virtual-trade-00000001");
    if kind == "ADL" {
        assert_eq!(metadata["adl_event_id"], "adl-1");
    }
    assert_eq!(at_mark[terminal + 2]["op"], "ACCEPT");
    assert_eq!(at_mark[terminal + 3]["op"], "FILL");
}

#[test]
fn both_sides_confirm_each_resting_exit_before_liquidation_and_cold_read() {
    let at = FILL + 2 * MINUTE;
    for (side, price, cash) in [
        (OnlyPositionSide::Long, "55.00", "9.00000000"),
        (OnlyPositionSide::Short, "137.00", "25.00000000"),
    ] {
        let second = OrderStep {
            at: FILL + MINUTE,
            ..resting(side)
        };
        let result = run_and_read(&fixture(
            side,
            at,
            price,
            json!([]),
            vec![resting(side), second],
        ));
        assert_system_admission(result.facts(), at, "LIQUIDATION", 2);
        let fills = trade_facts(&result);
        assert_eq!(fills.len(), 2);
        assert_eq!(fills[1]["quantity"]["value"], "4");
        assert_eq!(fills[1]["price"]["value"], price);
        assert_eq!(result.economic_result()["final_account"]["cash"], cash);
    }
}

#[test]
fn negative_equity_requires_liquidation_but_refuses_reopening_and_completion() {
    for (side, price) in [
        (OnlyPositionSide::Long, "40.00"),
        (OnlyPositionSide::Short, "160.00"),
    ] {
        let at = FILL + MINUTE;
        let reopen = OrderStep {
            at,
            side,
            effect: OnlyPositionEffect::Open,
            quantity: "1",
            limit: "100",
        };
        let case = fixture(side, at, price, json!([]), vec![resting(side), reopen]);
        let mut denied = false;
        let runtime = OnlyAlphaRuntime::new().unwrap();
        let mut task = runtime.backtest_perpetual(case.request()).unwrap();
        let run = task.run(|_, outcome| {
            if let EventOutcome::Market(outcome) = outcome
                && outcome.timestamp() == &stamp(at)
            {
                assert_eq!(outcome.intents().len(), 1);
                assert!(
                    outcome.facts().iter().any(|fact| {
                        fact["kind"] == "PERPETUAL_ADMISSION_REJECTED"
                            && fact["reason"] == "EXECUTION_RISK_DENIED"
                    }),
                    "{:?}",
                    outcome.facts()
                );
                denied = true;
            }
            Ok(())
        });
        assert!(matches!(run.unwrap(), TradingRunState::Drained));
        assert!(denied);
        let events = task.session().retained_facts();
        assert_system_admission(events, at, "LIQUIDATION", 1);
        let close =
            &events.last().unwrap().input()["payload"]["broker"]["record"]["payload"]["fill"];
        assert_eq!(close["quantity"]["value"], "4");
        assert_eq!(close["price"]["value"], price);
        let account = task.session().account_snapshot().unwrap();
        assert_eq!(account["cash"], "-21.00000000");
        assert_eq!(account["maintenance_required"], "0.00000000");
        assert_eq!(account["status"], "RECONCILING");
        assert_eq!(
            task.finish().err().unwrap().0,
            "MEMORY_ECONOMIC_COMPLETION_REFUSED"
        );
    }
}

#[test]
fn adl_closes_only_frozen_size_at_mark_precision_without_future_bar_or_repetition() {
    let side = OnlyPositionSide::Long;
    let case = fixture(
        side,
        STRESS,
        "110.0002",
        json!([adl()]),
        vec![resting(side)],
    );
    let result = run_and_read(&case);
    assert_system_admission(result.facts(), STRESS, "ADL", 1);
    let fills = trade_facts(&result);
    assert_eq!(fills.len(), 2);
    assert_eq!(fills[1]["quantity"]["value"], "1");
    assert_eq!(fills[1]["price"]["value"], "110.0002");
    assert_eq!(fills[1]["ts_event"]["unix_nanos"], STRESS);
    let account = &result.economic_result()["final_account"];
    assert_eq!(account["cash"], "104.15010000");
    assert_eq!(account["fees"], "0.85000000");
    assert_eq!(account["occupied_margin"], "30.00000000");
    // 分别在撤销终态、系统单受理后暂停。继续时只能应用原回报，不能重发。
    let runtime = OnlyAlphaRuntime::new().unwrap();
    let mut task = runtime.backtest_perpetual(case.request()).unwrap();
    for kind in ["CANCELLED", "ACCEPTED"] {
        let paused = task.run(|event, _| {
            if let TradingEvent::Venue(fact) = event
                && fact.record()["kind"] == kind
            {
                return Err(Error(kind.into()));
            }
            Ok(())
        });
        assert!(
            matches!(paused,Err(crate::TradingRunError::Consumption {error,..}) if error.0==kind)
        );
    }
    assert!(matches!(
        task.run(|_, _| Ok(())).unwrap(),
        TradingRunState::Drained
    ));
    assert_eq!(finish(task).economic_result(), result.economic_result());
}

#[test]
fn cold_read_requires_original_dispatch_for_both_cancel_and_reduction() {
    let side = OnlyPositionSide::Long;
    let case = fixture(
        side,
        STRESS,
        "110.0002",
        json!([adl()]),
        vec![resting(side)],
    );
    let (result, venue) = case.run_with_venue(|_, _| Ok(()));
    let (source, _) = venue.funding_source_trace().unwrap();
    let trace: Value = serde_json::from_slice(&source).unwrap();
    let steps = trace["steps"].as_array().unwrap();
    for (prefix, operation) in [("SYSTEM-CANCEL-", "CANCEL"), ("SYSTEM-REDUCE-", "SUBMIT")] {
        let at = steps
            .iter()
            .position(|step| {
                let command = &step["action"]["command"];
                command["operation"] == operation
                    && command["request"]["request_id"]["value"]
                        .as_str()
                        .is_some_and(|id| id.starts_with(prefix))
            })
            .unwrap();
        let mut rejected = steps[at]["dispatch"].clone();
        assert_eq!(rejected["outcome"], "RECEIVED");
        rejected["outcome"] = json!("REJECTED");
        for changed in [Value::Null, rejected] {
            let mut forged = trace.clone();
            forged["steps"][at]["dispatch"] = changed;
            let bytes = serde_json::to_vec(&forged).unwrap();
            let check = case.read_funded_trace(
                result.economic_result(),
                result.account_checkpoint(),
                case.terminal_at,
                &bytes,
                &digest(&bytes),
            );
            assert_eq!(
                check.err().unwrap().0,
                "BROKER_CROSS_DISPATCH",
                "{operation}"
            );
        }
    }
}

#[test]
fn invalid_adl_stops_before_any_system_command() {
    for (field, value) in [
        ("quantity", "5"),
        ("opening_trade", "old-trade"),
        ("position_side", "SHORT"),
    ] {
        let mut event = adl();
        event[field] = json!(value);
        let side = OnlyPositionSide::Long;
        let case = fixture(side, STRESS, "110.00", json!([event]), vec![resting(side)]);
        let runtime = OnlyAlphaRuntime::new().unwrap();
        let mut task = runtime.backtest_perpetual(case.request()).unwrap();
        let run = task.run(|_, _| Ok(()));
        assert!(
            matches!(run, Err(crate::TradingRunError::Source(ref e)) if e.0 == "EXECUTION_ADL_POSITION"),
            "{run:?}"
        );
        assert!(task.session().retained_facts().iter().all(|item| {
            item.input()["op"] != "CANCEL"
                && item.input()["payload"]["request"]["metadata"]
                    .get("onlyalpha_reduction")
                    .is_none()
        }));
    }
}
