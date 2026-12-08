#[path = "../../tests/support/bar.rs"]
mod bars;

use super::*;
use crate::trading::{
    backtest::{
        FrozenReplay, Inputs, MarketInput, MemoryBacktestVenue, SingleInstrumentReplay, Source,
    },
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
        _: &[NamedFactor],
        account: &ReadonlyAccountState,
    ) -> Result<Vec<OrderIntent>> {
        if account.timestamp() != &self.first_close {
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
    let bars = vec![
        bars::bar(1, "100.00"),
        bars::bar(2, "100.00"),
        bars::bar(3, "120.00"),
    ];
    let symbol = bars[0].instrument_id().to_string();
    let first_close = OnlyTimestamp::from_datetime(*bars[0].ts_event());
    let start = OnlyTimestamp::from_datetime(*bars[0].bar_start());
    let terminal_at =
        i64::try_from(OnlyTimestamp::from_datetime(*bars[2].ts_event()).unix_nanos()).unwrap() + 1;
    let feed = Source::new(
        &"a".repeat(64),
        &"b".repeat(64),
        &"c".repeat(64),
        "recorded",
        1,
        3,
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
    let principal = json!({"schema_version":1,"amount":"100.00","currency":usdt});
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
    config["initial_cash"] = json!("100.00");
    config["capitals"]["cluster"] = json!("100.00");
    config["instruments"][0]["id"] = json!(symbol);
    config["instruments"][0]["quantity_precision"] = json!(3);
    config["profiles"]["cluster"]["instruments"] = json!([symbol]);
    config["spot_balances"] = json!([principal,
        {"schema_version":1,"amount":"0.000","currency":btc},
        {"schema_version":1,"amount":"1.000","currency":bnb}]);
    if capacity.is_some() {
        config["spot_balances"].as_array_mut().unwrap().pop();
    }
    config["spot_base_currencies"] = json!({(symbol):btc});
    let scope = Scope::decode(&json!({"engine":config["engine"],"runtime":config["runtime"],
        "account":config["account"],"gateway":config["gateway"],"generation":config["generation"],"runtime_kind":"BACKTEST"})).unwrap();
    let configuration = RunConfiguration::from_record(config.clone()).unwrap();
    let input_pin = MemoryBacktestVenue::input_fingerprint(panel, &inputs, terminal_at);
    let artifact = "d".repeat(64);
    let rates = if capacity.is_some() {
        BTreeMap::new()
    } else {
        BTreeMap::from([("BNB".into(), "25".parse().unwrap())])
    };
    let mut venue_settings = json!({"matching":{"type":"NEXT_BAR_CASH_SPOT","partial_fill":{"mode":"SCHEDULE","steps":[
        {"bar_offset":1,"quantity":"0.2"},{"bar_offset":2,"quantity":"0.3"}
    ]}},"latency":{"fill_ns":1}});
    let source = |settings: &Value| {
        let venue = VirtualBroker::new(
            scope.clone(),
            &artifact,
            OnlyMoney::from_record(&principal).unwrap(),
            settings,
        )
        .unwrap();
        onlyalpha_broker::digest(venue.source_binding())
    };
    let declared_source = source(&venue_settings);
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
    venue_settings["matching"]["partial_fill"]["steps"][1]["quantity"] = json!(matching_quantity);
    let actual_source = source(&venue_settings);
    let venue = MemoryBacktestVenue::new(
        &configuration,
        panel,
        &artifact,
        &venue_settings,
        &actual_source,
        &inputs,
        terminal_at,
        &input_pin,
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
    let fee = if reserve_quote_fee {
        json!({"schema_version":1,"amount":"1.00","currency":usdt})
    } else {
        json!({"schema_version":1,"amount":"0.003","currency":bnb})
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
                "fee_budget":[{"maximum":fee,"from_credit":false}],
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
            equity: if reserve_quote_fee { "100" } else { "125" }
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
        }
    }
    let run = task.run(|_, _| Ok(()));
    if capacity.is_none() && intent_amount != "100.00" {
        assert!(
            matches!(run, Err(TradingRunError::Processing {error, ..}) if error.0 == "MEMORY_SPOT_INTENT_MISMATCH")
        );
        assert_eq!(task.execution().owner().session().sequence(), 0);
        return;
    }
    assert!(matches!(run.unwrap(), TradingRunState::Drained));
    let (_, _, _, execution) = task.into_parts();
    let (owner, venue) = execution.into_parts();
    let venue = venue.finish().unwrap();
    if let Some(case) = capacity {
        let dispatched = venue
            .protocol_records()
            .iter()
            .filter(|record| record.record()["event"]["kind"] == "DISPATCHED")
            .count();
        assert_eq!(dispatched, case.admitted);
        if case.admitted == 0 {
            assert!(owner.session().retained_facts().is_empty());
            return;
        }
        let completed = owner.finish().unwrap();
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
    let completed = owner.finish().unwrap();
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
fn public_backtest_ports_apply_budget_fills_and_terminal_in_the_shared_loop() {
    run_spot_backtest("100.00", "0.3", None);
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
