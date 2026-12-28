use super::*;
use crate::trading::{
    backtest::{
        FrozenReplay, Inputs, MarketInput, MemoryBacktestVenue, SingleInstrumentReplay, Source,
        VenueFingerprints,
    },
    bar_support as bars,
    execution::VirtualExecution,
};
use crate::{
    EventOutcome, NamedFactorExpr, OnlyAlphaRuntime, RunBinding, StrategyPort, TradingEvent,
    TradingRunError, TradingRunState,
};
use onlyalpha_broker_virtual::VirtualBroker;
use onlyalpha_domain::{enums::OnlyTimeInForce, strategy::NamedFactor, value::OnlyMoney};

struct BuyAtStart {
    first_close: OnlyTimestamp,
    budgets: Vec<OnlyMoney>,
    equity: OnlyDecimal,
}

impl StrategyPort for BuyAtStart {
    fn decide(
        &self,
        instrument: &OnlyInstrumentId,
        factors: &[NamedFactor],
        account: &ReadonlyAccountState,
    ) -> Result<Vec<OrderIntent>> {
        let trigger = "100".parse().unwrap();
        if account.timestamp() != &self.first_close
            || factors.first().and_then(NamedFactor::value) != Some(&trigger)
        {
            return Ok(Vec::new());
        }
        assert_eq!(account.total_equity(), &self.equity);
        self.budgets
            .iter()
            .enumerate()
            .map(|(index, budget)| {
                OrderIntent::quote_market_buy(
                    instrument.clone(),
                    budget.clone(),
                    OnlyTimeInForce::Day,
                    &format!("spot-entry-{index}"),
                )
                .map_err(boundary)
            })
            .collect()
    }
}

struct CapacityCase<'a> {
    budgets: &'a [&'a str],
    admitted: usize,
    available: &'a str,
    frozen: &'a str,
}

fn run_spot_backtest(
    intent_amount: &str,
    matching_quantity: &str,
    capacity: Option<CapacityCase<'_>>,
) {
    observe_spot_backtest(intent_amount, matching_quantity, capacity, None, |_, _| {
        Ok(())
    });
}

fn observe_spot_backtest(
    intent_amount: &str,
    matching_quantity: &str,
    capacity: Option<CapacityCase<'_>>,
    prefix_bars: Option<Vec<onlyalpha_domain::market::OnlyBar>>,
    observe: impl FnMut(&TradingEvent, EventOutcome) -> Result<()>,
) {
    observe_spot_case(
        intent_amount,
        matching_quantity,
        capacity,
        prefix_bars,
        false,
        Some("25"),
        observe,
    );
}

fn observe_spot_case(
    intent_amount: &str,
    matching_quantity: &str,
    capacity: Option<CapacityCase<'_>>,
    prefix_bars: Option<Vec<onlyalpha_domain::market::OnlyBar>>,
    equity_sample: bool,
    fee_asset_rate: Option<&str>,
    observe: impl FnMut(&TradingEvent, EventOutcome) -> Result<()>,
) {
    let check_prefix = prefix_bars.is_some();
    let bars = prefix_bars.unwrap_or_else(|| {
        if equity_sample {
            vec![
                bars::bar(1, "100.00"),
                bars::bar(2, "100.00"),
                bars::bar(3, "110.00"),
                bars::bar(4, "90.00"),
            ]
        } else {
            vec![
                bars::bar(1, "100.00"),
                bars::bar(2, "100.00"),
                bars::bar(3, "120.00"),
            ]
        }
    });
    let symbol = bars[0].instrument_id().to_string();
    let first_close = OnlyTimestamp::from_datetime(*bars[0].ts_event());
    let start = OnlyTimestamp::from_datetime(*bars[0].bar_start());
    let terminal_at =
        i64::try_from(OnlyTimestamp::from_datetime(*bars.last().unwrap().ts_event()).unix_nanos())
            .unwrap()
            + 1;
    let feed = Source::new(
        &"a".repeat(64),
        &"b".repeat(64),
        &"c".repeat(64),
        "recorded",
        1,
        bars.len() as u64,
    )
    .unwrap();
    let inputs = Inputs::new(
        vec![feed.clone()],
        bars.iter()
            .enumerate()
            .map(|(index, bar)| {
                MarketInput::new(feed.id(), index as u64 + 1, "recorded", bar.clone()).unwrap()
            })
            .collect(),
    )
    .unwrap();
    let data = SingleInstrumentReplay::new(feed, bars.clone(), &start).unwrap();
    let panel = data.panel();
    let mut config = crate::support::config();
    let btc = json!({"schema_version":1,"code":"BTC","precision":3,"currency_type":"CRYPTO"});
    let bnb = json!({"schema_version":1,"code":"BNB","precision":3,"currency_type":"CRYPTO"});
    let usdt = json!({"schema_version":1,"code":"USDT","precision":2,"currency_type":"CRYPTO"});
    let principal_amount = if equity_sample { "200.00" } else { "100.00" };
    let start_cash = if equity_sample { "1000.00" } else { "100.00" };
    let principal = json!({"schema_version":1,"amount":principal_amount,"currency":usdt});
    let opening_balance = json!({"schema_version":1,"amount":start_cash,"currency":usdt});
    let budgets = capacity
        .as_ref()
        .map_or_else(|| std::slice::from_ref(&intent_amount), |case| case.budgets);
    let intent_budgets = budgets
        .iter()
        .map(|amount| {
            OnlyMoney::from_record(&json!({"schema_version":1,"amount":amount,"currency":usdt}))
                .unwrap()
        })
        .collect();
    config["schema_version"] = json!(4);
    config["account_checkpoint_version"] = json!(5);
    config["currency"] = usdt.clone();
    config["initial_cash"] = json!(start_cash);
    config["capitals"]["cluster"] = json!(start_cash);
    config["instruments"][0]["id"] = json!(symbol);
    config["instruments"][0]["quantity_precision"] = json!(3);
    config["profiles"]["cluster"]["instruments"] = json!([symbol]);
    config["spot_balances"] = json!([opening_balance,
        {"schema_version":1,"amount":"0.000","currency":btc},
        {"schema_version":1,"amount":"1.000","currency":bnb}]);
    if capacity.is_some() || equity_sample {
        config["spot_balances"].as_array_mut().unwrap().pop();
    }
    config["spot_base_currencies"] = json!({(symbol):btc});
    let scope = Scope::decode(&json!({"engine":config["engine"],"runtime":config["runtime"],
        "account":config["account"],"gateway":config["gateway"],"generation":config["generation"],"runtime_kind":"BACKTEST"})).unwrap();
    let configuration = RunConfiguration::from_record(config.clone()).unwrap();
    let input_pin = MemoryBacktestVenue::input_fingerprint(panel, &inputs, terminal_at);
    let artifact = "d".repeat(64);
    if equity_sample {
        let mut minute = config.clone();
        minute["minute_input_pin"] = json!(input_pin);
        let bound = RunConfiguration::from_record(minute).unwrap();
        let mismatch = RunBinding::for_callback(
            &bound,
            &artifact,
            &"e".repeat(64),
            &artifact,
            &artifact,
            &artifact,
        )
        .unwrap();
        assert!(
            matches!(crate::Session::new(&bound, &mismatch), Err(error) if error.0 == "MEMORY_BINDING_MISMATCH")
        );
    }
    let rates = if capacity.is_some() || equity_sample {
        BTreeMap::new()
    } else {
        fee_asset_rate
            .map(|rate| ("BNB".into(), rate.parse().unwrap()))
            .into_iter()
            .collect()
    };
    let mut venue_settings = json!({"matching":{"type":"NEXT_BAR_CASH_SPOT","partial_fill":{"mode":"SCHEDULE","steps":[
        {"bar_offset":1,"quantity":"0.2"},{"bar_offset":2,"quantity":"0.3"}
    ]}},"latency":{"fill_ns":1}});
    if equity_sample {
        venue_settings = json!({"matching":{"type":"NEXT_BAR_CASH_SPOT","partial_fill":{"mode":"SCHEDULE","steps":[{"bar_offset":1,"quantity":"2.000"}]}}});
    }
    let source = |settings: &Value| {
        let venue = VirtualBroker::new(
            scope.clone(),
            &artifact,
            OnlyMoney::from_record(&opening_balance).unwrap(),
            settings,
        )
        .unwrap();
        venue.source_binding().clone()
    };
    let broker_binding = source(&venue_settings);
    let declared_source = onlyalpha_broker::digest(&broker_binding);
    let binding = RunBinding::for_callback(
        &configuration,
        &artifact,
        &input_pin,
        &"e".repeat(64),
        &"f".repeat(64),
        &"0".repeat(64),
    )
    .unwrap()
    .with_execution_fingerprint(&spot_execution_fingerprint(&declared_source, &rates))
    .unwrap();
    if !equity_sample {
        venue_settings["matching"]["partial_fill"]["steps"][1]["quantity"] =
            json!(matching_quantity);
    }
    let actual_source = onlyalpha_broker::digest(&source(&venue_settings));
    let venue = MemoryBacktestVenue::new(
        &configuration,
        panel,
        &artifact,
        &venue_settings,
        &inputs,
        terminal_at,
        VenueFingerprints {
            source: &actual_source,
            inputs: &input_pin,
        },
    )
    .unwrap();
    let mut request = crate::support::fixture()["request"].clone();
    request["account_id"] = json!({"schema_version":1,"value":config["account"]});
    request["instrument_id"] = bars[0].instrument_id().to_record();
    request["schema_version"] = json!(2);
    request["quantity"] = Value::Null;
    request["quote_budget"] = principal.clone();
    request["base_quantity_precision"] = json!(3);
    request["order_type"] = json!("MARKET");
    request["price"] = Value::Null;
    let request = OnlyOrderRequest::from_record(&request).unwrap().to_record();
    let reserve_quote_fee = capacity.is_some();
    let fees = if equity_sample {
        json!([])
    } else if reserve_quote_fee {
        json!([{"maximum":{"schema_version":1,"amount":"1.00","currency":usdt},"from_credit":false}])
    } else {
        json!([{"maximum":{"schema_version":1,"amount":"0.003","currency":bnb},"from_credit":false}])
    };
    let owner = SpotSessionOwner::new(
        Session::new(&configuration, &binding).unwrap(),
        scope,
        &declared_source,
        rates,
        move |intent: &OrderIntent, _: &OnlyTimestamp, _: &OnlyDecimal| {
            let mut request = request.clone();
            let principal = if reserve_quote_fee {
                intent.quote_budget().unwrap().to_record()
            } else {
                principal.clone()
            };
            request["request_id"]["value"] = json!(intent.reason_code());
            request["quote_budget"] = principal.clone();
            Ok(
                json!({"schema_version":1,"request":request,"principal":principal,
                "fee_budget":fees,
                "market":{"schema_version":1,"verdict":"ACCEPT",
                    "source_ref":format!("market-{}", intent.reason_code()),
                    "request_digest":fingerprint(&request)}}),
            )
        },
    )
    .unwrap();
    let execution = VirtualExecution::new(owner, venue).unwrap();
    let replay = FrozenReplay::new(panel, panel.snapshot(), panel.content_digest()).unwrap();
    let task = OnlyAlphaRuntime::new().unwrap().backtest_with_ports(
        replay,
        &configuration,
        vec![NamedFactorExpr::compile("close", "$close").unwrap()],
        BuyAtStart {
            first_close,
            budgets: intent_budgets,
            equity: if equity_sample {
                "1000"
            } else if reserve_quote_fee {
                "100"
            } else {
                "125"
            }
            .parse()
            .unwrap(),
        },
        execution,
    );
    if matching_quantity != "0.3" {
        assert_eq!(task.err().unwrap().0, "TRADING_TASK_VENUE_BINDING_MISMATCH");
        return;
    }
    let mut task = task.unwrap();
    if !check_prefix
        && !equity_sample
        && capacity.is_none()
        && intent_amount == "100.00"
        && fee_asset_rate.is_some()
    {
        assert!(matches!(
            task.run(|_, outcome| {
                let EventOutcome::Market(outcome) = outcome else {
                    panic!("the first market callback must precede all venue reports");
                };
                assert_eq!(outcome.intents().len(), 1);
                assert!(outcome.decision_block().is_none());
                Err(error("inspect the Account at the first strategy callback"))
            }),
            Err(TradingRunError::Consumption {error, ..})
                if error.0 == "inspect the Account at the first strategy callback"
        ));
        let session = task.execution().owner().session();
        let account = session.account_snapshot().unwrap();
        assert_eq!(account["cash"], "100.00");
        assert_eq!(account["equity"], "125.00");
        let (checkpoint, digest) = task
            .execution()
            .venue()
            .spot_replay_checkpoint(session)
            .unwrap();
        let (restored, _) = Session::restore_spot_prefix(
            &configuration,
            &binding,
            &broker_binding,
            &declared_source,
            65536,
            &checkpoint,
            &digest,
        )
        .unwrap();
        assert_eq!(restored.account_snapshot().unwrap(), account);
        let mut forged = session.retained_facts()[0].input().clone();
        assert_eq!(forged["op"], "SPOT_VALUATION");
        forged["payload"]["strategy_rates"]["BNB"] = json!("26");
        let working =
            onlyalpha_execution::WorkingState::new(configuration.record().clone()).unwrap();
        let execution = binding.record()["execution"].as_str().unwrap();
        assert!(
            matches!(working.check_spot_valuation(&forged, &bars[0], execution, true),
            Err(error) if error.0 == "EXECUTION_SPOT_VALUATION_RATES")
        );
    }
    if let Some(case) = &capacity {
        assert!(matches!(
            task.run(|_, outcome| {
                let EventOutcome::Market(outcome) = outcome else {
                    panic!("the first market callback must precede all venue reports");
                };
                assert_eq!(outcome.intents().len(), case.budgets.len());
                let rejected = outcome.facts().iter().filter(|record| {
                    record["kind"] == "SPOT_ADMISSION_REJECTED"
                        && record["reason"] == "EXECUTION_RISK_DENIED"
                });
                assert_eq!(rejected.count(), case.budgets.len() - case.admitted);
                Err(error("observe spot admission prefix"))
            }),
            Err(TradingRunError::Consumption {error, ..}) if error.0 == "observe spot admission prefix"
        ));
        let session = task.execution().owner().session();
        let admitted: Vec<_> = session
            .retained_facts()
            .iter()
            .filter(|event| event.input()["op"] != "SPOT_VALUATION")
            .map(|event| {
                let input = event.input();
                assert_eq!(input["op"], "ADMIT");
                assert_eq!(
                    input["payload"]["fee_budget"][0]["maximum"]["amount"],
                    "1.00"
                );
                input["payload"]["request"]["quote_budget"]["amount"]
                    .as_str()
                    .unwrap()
            })
            .collect();
        assert_eq!(admitted, &case.budgets[..case.admitted]);
        let assert_frozen = |snapshot: Value| {
            let balance = &snapshot["asset_balances"]["USDT"];
            assert_eq!(balance["available"], case.available);
            assert_eq!(balance["frozen"], case.frozen);
            assert_eq!(balance["total"], "100.00");
        };
        assert_frozen(session.account_snapshot().unwrap());
        if case.admitted != 0 {
            let mut accepted = 0;
            assert!(matches!(
                task.run(|event, _| {
                    let TradingEvent::Venue(fact) = event else {
                        panic!("expected venue ACK before the next strategy callback");
                    };
                    assert_eq!(fact.record()["kind"], "ACCEPTED");
                    accepted += 1;
                    if accepted == case.admitted {
                        return Err(error("observe spot accepted prefix"));
                    }
                    Ok(())
                }),
                Err(TradingRunError::Consumption {error, ..}) if error.0 == "observe spot accepted prefix"
            ));
            assert_frozen(
                task.execution()
                    .owner()
                    .session()
                    .account_snapshot()
                    .unwrap(),
            );
            // 该夹具中 ACK 晚于首柱估值，不得把已收到的 ACK 回填到原决策。
            let previous = OnlyTimestamp::from_datetime(*bars[0].ts_init());
            let next = OnlyTimestamp::from_datetime(*bars[1].ts_init());
            let symbol = bars[0].instrument_id();
            assert!(
                matches!(task.execution().owner().instrument_open_orders(&previous, symbol),
                Err(err) if err.0 == "TRADING_PORTFOLIO_BOOK_FUTURE_FACT")
            );
            assert!(
                task.execution()
                    .owner()
                    .instrument_open_orders(&next, symbol)
                    .is_err()
            );
            assert!(matches!(
                task.run(|_, outcome| {
                    if let EventOutcome::Market(bar) = outcome {
                        assert_eq!(bar.timestamp(), &next);
                        return Err(error("observe next spot valuation"));
                    }
                    Ok(())
                }),
                Err(TradingRunError::Consumption {error, ..}) if error.0 == "observe next spot valuation"
            ));
            let open = task
                .execution()
                .owner()
                .instrument_open_orders(&next, symbol)
                .unwrap();
            assert_eq!(open.len(), case.admitted);
            for order in open {
                assert_eq!(&order.instrument, symbol);
                assert_eq!(
                    order.status,
                    onlyalpha_strategy::callback::OpenOrderStatus::Known(
                        onlyalpha_domain::enums::OnlyOrderStatus::Accepted
                    )
                );
            }
        }
    }
    let run = task.run(observe);
    if fee_asset_rate.is_none() {
        assert!(matches!(run.unwrap(), TradingRunState::Drained));
        let (_, _, _, execution) = task.into_parts();
        let (owner, venue) = execution.into_parts();
        let completed_venue = venue.finish().unwrap();
        let completed = owner.finish_with_venue(&completed_venue).unwrap();
        let result = completed.economic_result();
        assert_eq!(result["runtime_performance"]["status"], "UNAVAILABLE");
        assert_eq!(result["execution"]["trade_count"], 0);
        assert_eq!(result["final_account"]["equity"], Value::Null);
        assert_eq!(
            result["final_account"]["asset_balances"]["BNB"]["total"],
            "1.000"
        );
        return;
    }
    if check_prefix {
        assert!(matches!(run.unwrap(), TradingRunState::Drained));
        return;
    }
    if !equity_sample && capacity.is_none() && intent_amount != "100.00" {
        assert!(
            matches!(run, Err(TradingRunError::Processing {error, ..}) if error.0 == "MEMORY_SPOT_INTENT_MISMATCH")
        );
        assert!(
            task.execution()
                .owner()
                .session()
                .retained_facts()
                .iter()
                .all(|fact| fact.input()["op"] == "SPOT_VALUATION")
        );
        return;
    }
    assert!(matches!(run.unwrap(), TradingRunState::Drained));
    let (_, _, _, execution) = task.into_parts();
    let (owner, venue) = execution.into_parts();
    let checkpoint = equity_sample.then(|| venue.spot_replay_checkpoint(owner.session()).unwrap());
    let venue = venue.finish().unwrap();
    if let Some((checkpoint, digest)) = checkpoint {
        let (source_bytes, source_digest) = venue.spot_source_trace().unwrap();
        assert_spot_equity(
            owner.finish_with_venue(&venue).unwrap(),
            &configuration,
            &binding,
            &broker_binding,
            &declared_source,
            (&checkpoint, &digest),
            (&source_bytes, &source_digest),
        );
        return;
    }
    if let Some(case) = capacity {
        let dispatched = venue
            .protocol_records()
            .iter()
            .filter(|record| record.record()["event"]["kind"] == "DISPATCHED")
            .count();
        assert_eq!(dispatched, case.admitted);
        if case.admitted == 0 {
            assert!(
                owner
                    .session()
                    .retained_facts()
                    .iter()
                    .all(|fact| fact.input()["op"] == "SPOT_VALUATION")
            );
            return;
        }
        let completed = owner.finish_with_venue(&venue).unwrap();
        let result = completed.economic_result();
        let balances = &result["final_account"]["asset_balances"];
        assert_eq!(balances["USDT"]["frozen"], "0.00");
        assert_eq!(
            balances["USDT"]["available"],
            if case.admitted == 2 { "6.00" } else { "44.00" }
        );
        assert_eq!(
            balances["BTC"]["available"],
            if case.admitted == 2 { "0.850" } else { "0.500" }
        );
        assert_first_buy(result, case.budgets[0]);
        if case.budgets == ["60.00"] {
            assert_eq!(result["final_account"]["fees_by_asset"], json!({}));
            let fills: Vec<_> = completed
                .facts()
                .iter()
                .map(|fact| fact.input())
                .filter(|input| input["op"] == "FILL")
                .map(|input| {
                    let payload = &input["broker_record"]["payload"];
                    assert_eq!(payload["spot_fees"], json!([]));
                    let value = |field: &str| {
                        payload["fill"][field]["value"]
                            .as_str()
                            .unwrap()
                            .parse::<OnlyDecimal>()
                            .unwrap()
                    };
                    (value("quantity"), value("price"))
                })
                .collect();
            let expected = [("0.2", "100"), ("0.3", "120")].map(|(q, p)| {
                (
                    q.parse::<OnlyDecimal>().unwrap(),
                    p.parse::<OnlyDecimal>().unwrap(),
                )
            });
            assert_eq!(fills, expected);
        }
        return;
    }
    let arrivals = venue
        .protocol_records()
        .iter()
        .map(|record| record.record())
        .filter(|record| record["event"]["kind"] == "INGRESS")
        .flat_map(|record| {
            record["event"]["facts"]
                .as_array()
                .unwrap()
                .iter()
                .map(|fact| fact["kind"].clone())
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    assert_eq!(arrivals, ["ACCEPTED", "TRADE", "EXPIRED", "TRADE"]);
    let completed = owner.finish_with_venue(&venue).unwrap();
    let result = completed.economic_result();
    assert_eq!(result["execution"]["trade_count"], 2);
    assert_eq!(
        result["final_account"]["asset_balances"]["USDT"]["available"],
        "44.00"
    );
    assert_eq!(
        result["final_account"]["asset_balances"]["BTC"]["available"],
        "0.500"
    );
    assert_eq!(
        result["final_account"]["asset_balances"]["BNB"]["available"],
        "1.000"
    );
    assert_first_buy(result, "100.00");
    assert_eq!(
        result["final_account"]["asset_balances"]["USDT"]["frozen"],
        "0.00"
    );
    assert_eq!(
        result["final_account"]["asset_balances"]["BNB"]["frozen"],
        "0.000"
    );
}

fn assert_first_buy(result: &Value, budget: &str) {
    let order = &result["orders"][0]["snapshot"];
    assert_eq!(order["status"], "EXPIRED");
    assert_eq!(order["quote_budget"]["amount"], budget);
    assert_eq!(order["filled_quantity"]["value"], "0.500");
    assert_eq!(
        order["cumulative_price_quantity"]
            .as_str()
            .unwrap()
            .parse::<OnlyDecimal>()
            .unwrap(),
        "56.00".parse::<OnlyDecimal>().unwrap(),
    );
}

#[test]
fn spot_equity_replays_the_account_and_visible_broker_prefix() {
    observe_spot_case("200.00", "0.3", None, None, true, Some("25"), |_, _| Ok(()));
}

#[test]
fn missing_spot_equity_keeps_market_progress_and_blocks_strategy() {
    let mut closes = Vec::new();
    observe_spot_case("100.00", "0.3", None, None, false, None, |_, outcome| {
        let EventOutcome::Market(outcome) = outcome else {
            panic!("a strategy without a current account cannot submit any order");
        };
        assert_eq!(
            outcome.decision_block(),
            Some("TRADING_STRATEGY_ACCOUNT_UNAVAILABLE")
        );
        assert!(outcome.intents().is_empty());
        closes.push(outcome.values()[0][0].clone());
        Ok(())
    });
    assert_eq!(
        closes,
        [
            Some("100".parse().unwrap()),
            Some("100".parse().unwrap()),
            Some("120".parse().unwrap())
        ]
    );
}

fn assert_spot_equity(
    completed: crate::CompletedSession,
    config: &RunConfiguration,
    binding: &RunBinding,
    broker_binding: &Value,
    broker_source: &str,
    (checkpoint, digest): (&Value, &str),
    (source_bytes, source_digest): (&[u8], &str),
) {
    let result = completed.economic_result();
    let performance = &result["runtime_performance"];
    let points = performance["timeline"].as_array().unwrap();
    assert_eq!(result["execution"]["trade_count"], 1);
    assert_eq!(points.len(), 5);
    assert_eq!(points[3]["snapshot"]["cash"], "800.00");
    assert_eq!(points[4]["snapshot"]["cash"], "800.00");
    assert_eq!(
        points[2]["snapshot"]["asset_balances"]["BTC"]["total"],
        "2.000"
    );
    assert_eq!(points[3]["snapshot"]["equity"], "1020.00");
    assert_eq!(points[4]["snapshot"]["equity"], "980.00");
    assert_eq!(performance["summary"]["maximum_drawdown"], "-0.03921569");
    let projected = completed.equity_points();
    let trade = completed
        .facts()
        .iter()
        .find(|fact| fact.input()["op"] == "FILL")
        .unwrap();
    assert!(projected[2]["execution_prefix"].as_u64().unwrap() > trade.sequence());
    assert_eq!(projected[4]["drawdown"], "-0.03921569");

    let restore = |raw: &Value, expected: &str| {
        Session::restore_spot_prefix(
            config,
            binding,
            broker_binding,
            broker_source,
            65536,
            raw,
            expected,
        )
    };
    let (mut restored, restored_broker) = restore(checkpoint, digest).unwrap();
    for seq in 1..=restored.sequence() {
        restored.acknowledge(seq).unwrap();
    }
    let restored = restored
        .finish_spot_replay(restored_broker, source_bytes, source_digest)
        .unwrap();
    assert_eq!(restored.economic_result(), result);
    assert_eq!(restored.equity_points(), projected);

    let first_valuation = checkpoint["applied"]
        .as_array()
        .unwrap()
        .iter()
        .position(|input| input["op"] == "SPOT_VALUATION")
        .unwrap();
    for (key, value) in [
        ("ts_init", json!("2026-12-01T00:00:00.000Z")),
        ("close", bars::bar(1, "90.00").to_record()["close"].clone()),
    ] {
        let mut forged = checkpoint.clone();
        forged["applied"][first_valuation]["payload"]["market_input"]["bar"][key] = value;
        let actual = fingerprint(&forged);
        assert!(
            matches!(restore(&forged, &actual), Err(error) if error.0 == "MEMORY_SPOT_MARKET_CUT")
        );
    }
    let mut wrong_instrument = checkpoint.clone();
    wrong_instrument["applied"][first_valuation]["payload"]["market_input"]["bar"]["bar_type"]["instrument_id"] =
        "B.X".parse::<OnlyInstrumentId>().unwrap().to_record();
    let actual = fingerprint(&wrong_instrument);
    assert!(
        matches!(restore(&wrong_instrument, &actual), Err(error) if error.0 == "MEMORY_SPOT_MARKET_CUT")
    );
    let mut missing = checkpoint.clone();
    missing.as_object_mut().unwrap().remove("market");
    assert!(restore(&missing, &fingerprint(&missing)).is_err());
}

#[test]
fn public_backtest_ports_apply_budget_fills_and_terminal_in_the_shared_loop() {
    run_spot_backtest("100.00", "0.3", None);
}

#[test]
fn changed_spot_suffix_keeps_the_first_decision_and_matches_the_next_bar_open_price() {
    use onlyalpha_domain::market::OnlyBar;
    use onlyalpha_market_data::{finite_input::Axis, observations::FrozenMarketObservations};

    let first = bars::bar(1, "100.00");
    let first_at = OnlyTimestamp::from_datetime(*first.bar_end());
    let first_ns = i64::try_from(first_at.unix_nanos()).unwrap();
    let revision_at = OnlyTimestamp::from_unix_nanos((first_ns + 1_000_000_000).into());
    let next = |high: &str| {
        let mut record = bars::bar(2, "91.00").to_record();
        record["open"]["value"] = json!("107.00");
        record["high"]["value"] = json!(high);
        OnlyBar::from_record(&record).unwrap()
    };
    let replay = |bars| {
        let mut prefix = None;
        let mut prices = Vec::new();
        observe_spot_backtest("100.00", "0.3", None, Some(bars), |event, outcome| {
            match (event, outcome) {
                (TradingEvent::Market(bar), EventOutcome::Market(outcome)) if prefix.is_none() => {
                    prefix = Some((
                        bar.timestamp().clone(),
                        bar.cohort()[0]["close"].clone(),
                        outcome.values().to_vec(),
                        outcome.intents().to_vec(),
                    ));
                }
                (TradingEvent::Market(_), EventOutcome::Market(outcome)) => {
                    assert!(outcome.intents().is_empty());
                }
                (TradingEvent::Venue(fact), EventOutcome::VenueObserved) => {
                    let record = fact.record();
                    if record["kind"] == "TRADE" {
                        prices.push(record["payload"]["fill"]["price"].clone());
                    }
                }
                _ => {}
            }
            Ok(())
        });
        (prefix.unwrap(), prices)
    };
    let (truncated, prices) = replay(vec![first.clone()]);
    assert!(prices.is_empty());
    let (at, close, factors, intents) = &truncated;
    assert_eq!(at, &OnlyTimestamp::from_datetime(*first.ts_event()));
    assert_eq!(close, &Some("100".parse().unwrap()));
    assert_eq!(factors, &vec![vec![Some("100".parse().unwrap())]]);
    assert_eq!(intents.len(), 1);
    assert_eq!(intents[0].intent().reason_code(), "spot-entry-0");

    for (high, revised_close) in [("107.00", "81.00"), ("121.00", "119.00")] {
        let mut revision = first.to_record();
        revision["revision"] = json!(1);
        revision["ts_init"] = json!(revision_at.to_datetime_exact().unwrap().to_string());
        for field in ["open", "high", "low", "close"] {
            revision[field]["value"] = json!(revised_close);
        }
        let following = next(high);
        let full_at = OnlyTimestamp::from_datetime(*following.bar_end());
        let observations = json!([first.to_record(), revision, following.to_record()]);
        let bytes = onlyalpha_json::compact_bytes(&observations);
        let minute = 60_000_000_000;
        let axis = Axis::new(first_ns, first_ns + 2 * minute, minute, 2).unwrap();
        let cut = FrozenMarketObservations::read(
            &bytes,
            &onlyalpha_market_data::digest(&observations),
            axis,
            first.bar_type(),
        )
        .unwrap();
        assert_eq!(
            cut.latest_at(0, &first_at).unwrap().to_record(),
            first.to_record()
        );
        assert_eq!(
            cut.latest_at(0, &revision_at).unwrap().to_record(),
            revision
        );
        assert_eq!(
            cut.original_bars_through(&first_at).unwrap(),
            std::slice::from_ref(&first)
        );

        let (prefix, prices) = replay(cut.original_bars_through(&full_at).unwrap());
        assert_eq!(prefix, truncated);
        assert_eq!(
            prices,
            [json!({"schema_version":1,"value":"107.00","precision":2})]
        );
    }
}

#[test]
fn public_backtest_ports_reject_an_admission_that_replaces_strategy_budget() {
    run_spot_backtest("99.99", "0.3", None);
}

#[test]
fn public_backtest_ports_reject_matching_settings_that_change_a_frozen_run() {
    run_spot_backtest("100.00", "0.2", None);
}

#[test]
fn same_callback_quote_buys_reserve_principal_and_fee_before_venue_acceptance() {
    for (budgets, admitted, available, frozen) in [
        (&["60.00"][..], 1, "39.00", "61.00"),
        (&["60.00", "38.00"][..], 2, "0.00", "100.00"),
        (&["60.00", "38.01"][..], 1, "39.00", "61.00"),
        (&["60.00", "60.00"][..], 1, "39.00", "61.00"),
        (&["99.00"][..], 1, "0.00", "100.00"),
        (&["99.01"][..], 0, "100.00", "0.00"),
    ] {
        run_spot_backtest(
            "100.00",
            "0.3",
            Some(CapacityCase {
                budgets,
                admitted,
                available,
                frozen,
            }),
        );
    }
}
