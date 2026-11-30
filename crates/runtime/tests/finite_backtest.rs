#[path = "support/bar.rs"]
mod bar_support;
#[path = "support/memory_run.rs"]
mod support;
use onlyalpha_runtime::{
    OnlyAlphaRuntime,
    trading::backtest::{CompletedCallbackBacktest, verify_callback_backtest},
};

fn run(cash: &str, denied: bool) -> CompletedCallbackBacktest {
    support::parts(
        cash,
        denied,
        &["1.00", "3.00", "5.00", "1.00", "0.50", "2.00", "1.00"],
    )
    .run()
    .unwrap()
}
#[test]
fn callback_trade_path_preserves_hand_calculated_economics() {
    let completed = run("100.00", false);
    assert_eq!(
        completed.session().economic_result()["final_account"]["cash"],
        "102.00"
    );
    assert_eq!(
        completed.session().economic_result()["final_account"]["fees"],
        "2.00"
    );
    assert_eq!(
        completed.session().economic_result()["execution"]["trade_count"],
        2
    );
    assert_eq!(completed.close_curve().len(), 6);
    assert_eq!(
        completed
            .execution_facts()
            .iter()
            .filter(|row| row["family"] == "BAR")
            .count(),
        7
    );
    assert_eq!(completed.baseline()["final_equity"], "91.00");
    assert!(
        completed
            .execution_facts()
            .iter()
            .all(|e| !e.to_string().contains("projections"))
    );
}
#[test]
fn model_and_account_rejections_preserve_callback_decisions_without_fake_trades() {
    for (cash, model_denied) in [("100.00", true), ("1.00", false)] {
        let result = run(cash, model_denied);
        assert_eq!(
            result.session().economic_result()["execution"]["trade_count"],
            0
        );
        assert_eq!(
            result.session().economic_result()["execution"]["order_count"],
            0
        );
        assert!(
            result
                .venue()
                .source_trace()
                .iter()
                .all(|row| row.record()["action"]["kind"] != "COMMAND")
        );
        assert_eq!(
            result.session().economic_result()["final_account"]["cash"],
            cash
        );
        assert!(
            result
                .execution_facts()
                .iter()
                .any(|s| s["body"]["policy"]["signal"]["side"] == "BUY")
        );
        assert!(
            result
                .execution_facts()
                .iter()
                .any(|e| e["body"]["status"] == "REJECTED")
        );
    }
}
#[test]
fn retained_memory_result_checks_complete_events_curve_and_baseline() {
    use onlyalpha_execution::verify_finite_backtest_result;
    use serde_json::{Value, json};

    let prices = ["1.00", "3.00", "5.00", "1.00", "0.50", "2.00", "1.00"];
    for (cash, model_denied) in [("100.00", false), ("100.00", true), ("1.00", false)] {
        let fixture = support::parts(cash, model_denied, &prices);
        let inputs = fixture.inputs.clone();
        let settings = fixture.spec.policy_settings.clone();
        let initial_ns = fixture.spec.initial_ns;
        let policy = support::Policy {
            cfg: fixture.policy.cfg.clone(),
            denied: model_denied,
        };
        let result = fixture.run().unwrap();
        let economic = result.session().economic_result();
        let verified = verify_finite_backtest_result(
            economic,
            result.session().account_checkpoint(),
            &settings["execution"],
            &"b".repeat(64),
            &inputs.fingerprint(),
            initial_ns,
            settings["policy"]["end_ns"]
                .as_str()
                .unwrap()
                .parse()
                .unwrap(),
        )
        .unwrap();
        let check_economic =
            |facts: &[Value], curve: &[Value], baseline: &Value, economic: &Value| {
                verify_callback_backtest(
                    &fixture.request(),
                    &policy,
                    result.execution_binding(),
                    result.binding(),
                    &facts.iter().collect::<Vec<_>>(),
                    &curve.iter().collect::<Vec<_>>(),
                    economic,
                    verified.equity_points(),
                    baseline,
                    result.venue(),
                )
            };
        let facts = result.execution_facts();
        let curve = result.close_curve();
        let baseline = result.baseline();
        let check = |facts: &[Value], curve: &[Value], baseline: &Value| {
            check_economic(facts, curve, baseline, economic)
        };
        check(facts, curve, baseline).unwrap();

        if let Some(index) = facts
            .iter()
            .position(|fact| fact["family"] == "OPEN" && fact["body"]["status"] == "REJECTED")
        {
            let mut changed = facts.to_vec();
            let opening = &mut changed[index]["body"];
            if model_denied {
                opening["admission"]["reason"] = json!("FALSE_MARKET_REJECTION");
                opening["reason"] = opening["admission"]["reason"].clone();
                assert_eq!(
                    check(&changed, curve, baseline).unwrap_err().0,
                    "BACKTEST_REPLAY_FINITE_ADMISSION"
                );

                let accepting = support::Policy {
                    cfg: policy.cfg.clone(),
                    denied: false,
                };
                assert_eq!(
                    verify_callback_backtest(
                        &fixture.request(),
                        &accepting,
                        result.execution_binding(),
                        result.binding(),
                        &facts.iter().collect::<Vec<_>>(),
                        &curve.iter().collect::<Vec<_>>(),
                        economic,
                        verified.equity_points(),
                        baseline,
                        result.venue(),
                    )
                    .unwrap_err()
                    .0,
                    "BACKTEST_REPLAY_CALLBACK_RUN_BINDING"
                );
            } else {
                assert_eq!(opening["reason"], "INSUFFICIENT_FUNDS");
                opening["reason"] = json!("ACCOUNT_JOURNAL_BOUND");
                assert_eq!(
                    check(&changed, curve, baseline).unwrap_err().0,
                    "BACKTEST_REPLAY_FINITE_OPEN_REJECTION"
                );
            }
        }

        if let Some(index) = facts
            .iter()
            .position(|fact| fact["family"] == "OPEN" && fact["body"]["status"] == "FILLED")
        {
            let mut false_rejection = facts.to_vec();
            false_rejection[index]["body"]["status"] = json!("REJECTED");
            false_rejection[index]["body"]["reason"] = json!("INSUFFICIENT_FUNDS");
            assert_eq!(
                check(&false_rejection, curve, baseline).unwrap_err().0,
                "BACKTEST_REPLAY_FINITE_OPEN_REJECTION"
            );

            let mut changed = facts.to_vec();
            let opening = &mut changed[index]["body"];
            opening["admission"]["settlement_policy"]["asset_trade_available"] = json!(1);
            opening["economic_evidence"]["settlement_policy"] =
                opening["admission"]["settlement_policy"].clone();
            assert_eq!(
                check(&changed, curve, baseline).unwrap_err().0,
                "BACKTEST_REPLAY_MODEL_SETTLEMENT_POLICY"
            );

            let mut changed = facts.to_vec();
            changed[index]["body"]["economic_evidence"]["settlement_policy"]["cash_withdrawable"] =
                json!(1);
            assert_eq!(
                check(&changed, curve, baseline).unwrap_err().0,
                "BACKTEST_REPLAY_FINITE_OPEN"
            );
        }

        let mut invalid_initial = economic.clone();
        invalid_initial["run"]["initial_time"]["unix_nanos"] = json!(initial_ns + 1);
        assert!(check_economic(facts, curve, baseline, &invalid_initial).is_err());

        if let Some(index) = economic["account_equity_timeline"]
            .as_array()
            .unwrap()
            .iter()
            .position(|point| point["source"] == "VALUATION")
        {
            let mut invalid = economic.clone();
            invalid["account_equity_timeline"][index]["snapshot"]["position_evidence"] =
                json!("e".repeat(64));
            assert!(check_economic(facts, curve, baseline, &invalid).is_err());
        }

        let mut duplicate_end = facts.to_vec();
        duplicate_end.push(facts.last().unwrap().clone());
        duplicate_end.last_mut().unwrap()["sequence"] = json!(facts.len() + 1);
        assert!(check(&duplicate_end, curve, baseline).is_err());
        assert!(check(&facts[..facts.len() - 1], curve, baseline).is_err());

        let mut truncated = facts.to_vec();
        truncated.drain(0..2);
        for (index, event) in truncated.iter_mut().enumerate() {
            event["sequence"] = json!(index + 1);
        }
        assert!(check(&truncated, curve, baseline).is_err());

        for key in ["high_water_mark", "account_sequence", "drawdown"] {
            let mut invalid = curve.to_vec();
            invalid[0].as_object_mut().unwrap().remove(key);
            assert!(check(facts, &invalid, baseline).is_err(), "{key}");
        }
        let mut invalid = curve.to_vec();
        invalid[0]["drawdown"] = json!(0);
        assert!(check(facts, &invalid, baseline).is_err());
        let mut invalid = baseline.clone();
        invalid["entry_fee_quote"]["gross_notional"]["amount"] = json!("1.00");
        assert!(check(facts, curve, &invalid).is_err());

        if let Some(index) = facts
            .iter()
            .position(|fact| fact["body"]["input"]["op"] == "FILL")
        {
            let mut invalid = facts.to_vec();
            invalid[index]["body"]["input"]["payload"]["order"] = json!("other-order");
            let input_digest =
                onlyalpha_execution::digest(invalid[index]["body"]["input"].to_string().as_bytes());
            invalid[index]["body"]["transaction"] = json!(format!("ETX-{input_digest}"));
            assert!(check(&invalid, curve, baseline).is_err());
        }
    }
}

#[test]
fn retained_closed_cycle_count_excludes_reopened_position_until_it_closes() {
    use onlyalpha_execution::verify_finite_backtest_result;

    let prices = [
        "1.00", "3.00", "5.00", "1.00", "0.50", "2.00", "1.00", "5.00", "5.00", "1.00", "1.00",
        "1.00",
    ];
    for (bar_count, trades, cycles) in [(9, 3, 1), (12, 4, 2)] {
        let fixture = support::parts("100.00", false, &prices[..bar_count]);
        let initial_ns = fixture.spec.initial_ns;
        let final_ns = fixture.spec.policy_settings["policy"]["end_ns"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        let configuration = fixture.spec.policy_settings["execution"].clone();
        let input_pin = fixture.inputs.fingerprint();
        let completed = fixture.run().unwrap();
        assert_eq!(
            completed
                .execution_facts()
                .iter()
                .filter(|fact| fact["body"]["input"]["op"] == "FILL")
                .count(),
            trades
        );
        let verified = verify_finite_backtest_result(
            completed.session().economic_result(),
            completed.session().account_checkpoint(),
            &configuration,
            &"b".repeat(64),
            &input_pin,
            initial_ns,
            final_ns,
        )
        .unwrap();
        assert_eq!(verified.closed_cycles()["cluster"], cycles);
    }
}

#[test]
fn missing_input_consumption_or_cancelled_work_cannot_produce_a_completed_backtest() {
    let prices = ["1.00", "3.00", "5.00", "1.00", "0.50", "2.00", "1.00"];
    for interrupt in [false, true] {
        let fixture = support::parts("100.00", false, &prices);
        let runtime = OnlyAlphaRuntime::new().unwrap();
        let mut task = runtime
            .backtest_callback(fixture.request(), fixture.policy())
            .unwrap();
        if interrupt {
            let mut market_rows = 0;
            let result = task.run(|event, _| {
                if matches!(event, onlyalpha_runtime::TradingEvent::Market(_)) {
                    market_rows += 1;
                }
                if market_rows == 4 {
                    return Err(onlyalpha_execution::Error("CANCELLED".into()));
                }
                Ok(())
            });
            assert!(result.is_err());
            assert_eq!(market_rows, 4);
        }
        assert!(task.finish().is_err());
    }
}

#[test]
fn full_actual_driver_binding_rejects_changed_execution_conditions() {
    let prices = ["1.00", "3.00", "5.00", "1.00", "0.50", "2.00", "1.00"];
    for case in [
        "quantity",
        "buy_multiplier",
        "sell_multiplier",
        "calendar",
        "start",
        "initial",
        "resolver",
        "venue_artifact",
        "venue_settings",
        "venue_source",
    ] {
        let mut fixture = support::parts("100.00", false, &prices);
        let spec = &mut fixture.spec;
        match case {
            "quantity" => {
                spec.policy_settings["policy"]["quantity"]["value"] = serde_json::json!("5")
            }
            "buy_multiplier" => {
                spec.policy_settings["policy"]["buy_multiplier"] = serde_json::json!("1.01")
            }
            "sell_multiplier" => {
                spec.policy_settings["policy"]["sell_multiplier"] = serde_json::json!("0.99")
            }
            "calendar" => {
                spec.policy_settings["calendar"]["calendar_version"] = serde_json::json!(2)
            }
            "start" => {
                let old = spec.policy_settings["policy"]["start_ns"]
                    .as_str()
                    .unwrap()
                    .parse::<i64>()
                    .unwrap();
                spec.policy_settings["policy"]["start_ns"] =
                    serde_json::json!((old + 60_000_000_000).to_string());
            }
            "initial" => spec.initial_ns -= 60_000_000_000,
            "resolver" => fixture.policy.denied = true,
            "venue_artifact" => fixture.venue.artifact = "7".repeat(64),
            "venue_settings" => {
                fixture.venue.settings["matching"]["buy_multiplier"] = serde_json::json!("1.01")
            }
            "venue_source" => fixture.venue.source = "8".repeat(64),
            _ => unreachable!(),
        }
        assert!(fixture.run().is_err(), "{case}");
    }
}
