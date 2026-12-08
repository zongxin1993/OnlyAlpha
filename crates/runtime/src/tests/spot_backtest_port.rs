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
    NamedFactorExpr, OnlyAlphaRuntime, RunBinding, StrategyPort, TradingRunError, TradingRunState,
};
use onlyalpha_broker_virtual::VirtualBroker;
use onlyalpha_domain::{enums::OnlyTimeInForce, strategy::NamedFactor, value::OnlyMoney};

struct BuyOnce(OnlyTimestamp, OnlyMoney);

impl StrategyPort for BuyOnce {
    fn decide(
        &self,
        instrument: &OnlyInstrumentId,
        _: &[NamedFactor],
        account: &ReadonlyAccountState,
    ) -> Result<Vec<OrderIntent>> {
        if account.timestamp() != &self.0 {
            return Ok(Vec::new());
        }
        assert_eq!(
            account.total_equity(),
            &"125".parse::<OnlyDecimal>().unwrap()
        );
        Ok(vec![
            OrderIntent::quote_market_buy(
                instrument.clone(),
                self.1.clone(),
                OnlyTimeInForce::Day,
                "spot-entry",
            )
            .unwrap(),
        ])
    }
}

fn run_spot_backtest(intent_amount: &str, matching_quantity: &str, expect_admission: bool) {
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
    let intent_budget =
        OnlyMoney::from_record(&json!({"schema_version":1,"amount":intent_amount,"currency":usdt}))
            .unwrap();
    config["schema_version"] = json!(4);
    config["account_checkpoint_version"] = json!(5);
    config["currency"] = usdt;
    config["initial_cash"] = json!("100.00");
    config["capitals"]["cluster"] = json!("100.00");
    config["instruments"][0]["id"] = json!(symbol);
    config["instruments"][0]["quantity_precision"] = json!(3);
    config["profiles"]["cluster"]["instruments"] = json!([symbol]);
    config["spot_balances"] = json!([principal,
        {"schema_version":1,"amount":"0.000","currency":btc},
        {"schema_version":1,"amount":"1.000","currency":bnb}]);
    config["spot_base_currencies"] = json!({(symbol):btc});
    let scope = Scope::decode(&json!({"engine":config["engine"],"runtime":config["runtime"],
        "account":config["account"],"gateway":config["gateway"],"generation":config["generation"],"runtime_kind":"BACKTEST"})).unwrap();
    let configuration = RunConfiguration::from_record(config.clone()).unwrap();
    let input_pin = MemoryBacktestVenue::input_fingerprint(panel, &inputs, terminal_at);
    let artifact = "d".repeat(64);
    let rates = BTreeMap::from([("BNB".into(), "25".parse().unwrap())]);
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
    let owner = SpotSessionOwner::new(Session::new(&configuration, &binding).unwrap(), scope, &declared_source, rates,
        move |_: &OrderIntent, _: &OnlyTimestamp, _: &OnlyDecimal| Ok(json!({"schema_version":1,
            "request":request,"principal":principal,"fee_budget":[{"maximum":{"schema_version":1,"amount":"0.003","currency":bnb},"from_credit":false}],"market":{"schema_version":1,"verdict":"ACCEPT",
            "source_ref":"market-1","request_digest":fingerprint(&request)}}))).unwrap();
    let execution = VirtualExecution::new(owner, venue).unwrap();
    let replay = FrozenReplay::new(panel, panel.snapshot(), panel.content_digest()).unwrap();
    let task = OnlyAlphaRuntime::new().unwrap().backtest_with_ports(
        replay,
        &configuration,
        vec![NamedFactorExpr::compile("close", "$close").unwrap()],
        BuyOnce(first_close, intent_budget),
        execution,
    );
    if matching_quantity != "0.3" {
        assert_eq!(task.err().unwrap().0, "TRADING_TASK_VENUE_BINDING_MISMATCH");
        return;
    }
    let mut task = task.unwrap();
    let run = task.run(|_, _| Ok(()));
    if !expect_admission {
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
    assert_eq!(result["orders"][0]["snapshot"]["status"], "EXPIRED");
    assert_eq!(
        result["final_account"]["asset_balances"]["BNB"]["available"],
        "1.000"
    );
}

#[test]
fn public_backtest_ports_apply_budget_fills_and_terminal_in_the_shared_loop() {
    run_spot_backtest("100.00", "0.3", true);
}

#[test]
fn public_backtest_ports_reject_an_admission_that_replaces_strategy_budget() {
    run_spot_backtest("99.99", "0.3", false);
}

#[test]
fn public_backtest_ports_reject_matching_settings_that_change_a_frozen_run() {
    run_spot_backtest("100.00", "0.2", false);
}
