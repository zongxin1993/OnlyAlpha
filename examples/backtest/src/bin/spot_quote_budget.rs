//! 用固定离线行情演示现货报价币市价买入、部分成交和剩余额度退冻。
use onlyalpha_broker::{Scope, digest};
use onlyalpha_broker_virtual::VirtualBroker;
use onlyalpha_domain::{
    base::OnlyDomainModel,
    enums::{OnlyCurrencyType, OnlyOffset, OnlyTimeInForce},
    execution::{OnlyOrderRequest, OnlyOrderRequestInput},
    identifiers::{OnlyAccountId, OnlyInstrumentId},
    market::OnlyBar,
    numeric::OnlyDecimal,
    strategy::{NamedFactor, OrderIntent, ReadonlyAccountState},
    time::OnlyTimestamp,
    value::{OnlyCurrency, OnlyMoney, OnlyPrice, OnlyQuantity},
};
use onlyalpha_runtime::{
    Error, EventOutcome, NamedFactorExpr, OnlyAlphaRuntime, RunBinding, RunConfiguration, Session,
    StrategyPort, TradingRunError, TradingRunState,
    trading::{
        backtest::{
            FrozenReplay, Inputs, MarketInput, MemoryBacktestVenue, SingleInstrumentReplay, Source,
        },
        execution::VirtualExecution,
        spot_owner::{SpotSessionOwner, spot_execution_fingerprint},
    },
};
use onlyalpha_wasm_host::sha256_hex;
use serde_json::{Value, json};
use std::{collections::BTreeMap, error::Error as StdError, fs};

const DATA_VERSION: &str = "spot-quote-budget-fixture-v1";
const BASE_PRECISION: u8 = 3;
const QUOTE_PRECISION: u8 = 2;
const CLOSE_FACTOR: (&str, &str) = ("close", "$close");

struct BuyAtFirstClose {
    at: OnlyTimestamp,
    budget: OnlyMoney,
}

impl StrategyPort for BuyAtFirstClose {
    fn decide(
        &self,
        instrument: &OnlyInstrumentId,
        _: &[NamedFactor],
        account: &ReadonlyAccountState,
    ) -> Result<Vec<OrderIntent>, Error> {
        if account.timestamp() != &self.at {
            return Ok(Vec::new());
        }
        let order = OrderIntent::quote_market_buy(
            instrument.clone(),
            self.budget.clone(),
            OnlyTimeInForce::Day,
            "spot-quote-buy",
        )
        .map_err(|error| Error(error.to_string()))?;
        Ok(vec![order])
    }
}

fn main() -> Result<(), Box<dyn StdError>> {
    let artifact = sha256_hex(&fs::read(std::env::current_exe()?)?);
    let account: OnlyAccountId = "spot-example".parse()?;
    let scope = Scope::backtest(
        &"backtest-example".parse()?,
        &"spot-quote-budget".parse()?,
        &"virtual".parse()?,
        &account,
        &artifact,
    )?;
    let instrument: OnlyInstrumentId = "BTCUSDT.SIM".parse()?;
    let quote = OnlyCurrency::new("USDT", QUOTE_PRECISION, OnlyCurrencyType::Crypto)?;
    let base = OnlyCurrency::new("BTC", BASE_PRECISION, OnlyCurrencyType::Crypto)?;
    let cash = OnlyMoney::new("100.00".parse()?, quote.clone())?;
    let budget = OnlyMoney::new("60.00".parse()?, quote.clone())?;
    let fee_budget = OnlyMoney::new("1.00".parse()?, quote.clone())?;
    let fee_ceiling = fee_budget.to_record();
    let bars = bars(&instrument)?;
    let start = OnlyTimestamp::from_datetime(*bars[0].bar_start());
    let first_close = OnlyTimestamp::from_datetime(*bars[0].ts_event());
    let terminal =
        i64::try_from(OnlyTimestamp::from_datetime(*bars[2].ts_event()).unix_nanos())? + 1;

    // 固定行情内容、样本时间和策略参数由示例装配方绑定。
    let dataset = digest(&json!(
        bars.iter()
            .map(OnlyDomainModel::to_record)
            .collect::<Vec<_>>()
    ));
    let source = Source::new(
        &digest(&json!([DATA_VERSION, instrument.to_string(), "BAR"])),
        &dataset,
        &digest(&json!([DATA_VERSION, dataset])),
        DATA_VERSION,
        1,
        u64::try_from(bars.len())?,
    )?;
    let inputs = Inputs::new(
        vec![source.clone()],
        bars.iter()
            .enumerate()
            .map(|(index, bar)| {
                MarketInput::new(source.id(), index as u64 + 1, DATA_VERSION, bar.clone())
            })
            .collect::<Result<Vec<_>, _>>()?,
    )?;
    let replay = SingleInstrumentReplay::new(source, bars, &start)?;
    let panel = replay.panel();
    let input_pin = MemoryBacktestVenue::input_fingerprint(panel, &inputs, terminal);
    let strategy_pin = digest(&json!([
        "spot-quote-buy",
        CLOSE_FACTOR,
        first_close.to_record(),
        budget.to_record(),
        fee_budget.to_record()
    ]));

    let mut config = scope.record();
    config["schema_version"] = json!(4);
    config["account_checkpoint_version"] = json!(5);
    config["currency"] = quote.to_record();
    config["initial_cash"] = json!("100.00");
    config["capitals"] = json!({"spot":"100.00"});
    config["profiles"] = json!({"spot":{"schema_version":1,"revision":strategy_pin,"instruments":[instrument.to_string()],"rules":[]}});
    config["instruments"] = json!([{
        "schema_version":1,"id":instrument.to_string(),"price_precision":QUOTE_PRECISION,
        "quantity_precision":BASE_PRECISION,"multiplier":"1"
    }]);
    config["spot_balances"] = json!([
        cash.to_record(),
        OnlyMoney::new("0.000".parse()?, base.clone())?.to_record()
    ]);
    config["spot_base_currencies"] = json!({(instrument.to_string()):base.to_record()});
    let configuration = RunConfiguration::from_record(config)?;

    // 当前样本的虚拟场所提供 0.200 和 0.300 BTC 两笔无手续费原始成交。
    let matching = json!({
        "matching":{"type":"NEXT_BAR_CASH_SPOT","partial_fill":{"mode":"SCHEDULE","steps":[
            {"bar_offset":1,"quantity":"0.2"},{"bar_offset":2,"quantity":"0.3"}
        ]}},
        "latency":{"fill_ns":1},
    });
    let venue = VirtualBroker::new(scope.clone(), &artifact, cash, &matching)?;
    let venue_source = digest(venue.source_binding());
    let rates = BTreeMap::new();
    let binding = RunBinding::for_callback(
        &configuration,
        &artifact,
        &input_pin,
        &strategy_pin,
        &strategy_pin,
        &artifact,
    )?
    .with_execution_fingerprint(&spot_execution_fingerprint(&venue_source, &rates))?;
    let venue = MemoryBacktestVenue::new(
        &configuration,
        panel,
        &artifact,
        &matching,
        &venue_source,
        &inputs,
        terminal,
        &input_pin,
    )?;
    let owner = SpotSessionOwner::new(
        Session::new(&configuration, &binding)?,
        scope,
        &venue_source,
        rates,
        move |intent: &OrderIntent, _: &OnlyTimestamp, _: &OnlyDecimal| {
            spot_admission(intent, &account, &fee_budget)
        },
    )?;
    let execution = VirtualExecution::new(owner, venue)?;
    let runtime = OnlyAlphaRuntime::new()?;
    let mut task = runtime.backtest_with_ports(
        FrozenReplay::new(panel, panel.snapshot(), panel.content_digest())?,
        &configuration,
        vec![NamedFactorExpr::compile(CLOSE_FACTOR.0, CLOSE_FACTOR.1)?],
        BuyAtFirstClose {
            at: first_close.clone(),
            budget,
        },
        execution,
    )?;
    // 先读取第一拍准入后的账户，再续跑同一个有限任务。
    let paused = task.run(|_, outcome| {
        if matches!(outcome, EventOutcome::Market(outcome) if outcome.timestamp() == &first_close) {
            return Err(Error("SPOT_EXAMPLE_ADMISSION_OBSERVED".into()));
        }
        Ok(())
    });
    match paused {
        Err(TradingRunError::Consumption { error, .. })
            if error.0 == "SPOT_EXAMPLE_ADMISSION_OBSERVED" =>
        {
            ()
        }
        Err(error) => return Err(error.into()),
        Ok(_) => return Err("现货示例未观察到首笔准入".into()),
    }
    let first = task.execution().owner().session().account_snapshot()?;
    if !matches!(task.run(|_, _| Ok(()))?, TradingRunState::Drained) {
        return Err("现货示例回放未闭合".into());
    }
    let (_, _, _, execution) = task.into_parts();
    let (owner, venue) = execution.into_parts();
    let completed_venue = venue.finish()?;
    let session = owner.finish_with_venue(&completed_venue)?;
    let result = session.economic_result();
    let fills: Vec<_> = session
        .facts()
        .iter()
        .map(|fact| fact.input())
        .filter(|input| input["op"] == "FILL")
        .map(|input| &input["broker_record"]["payload"]["fill"])
        .map(|fill| json!({"基础币数量":fill["quantity"]["value"],"价格":fill["price"]["value"]}))
        .collect();
    let order = &result["orders"][0]["snapshot"];
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "本金上限":order["quote_budget"],
            "费用预留上限":fee_ceiling,
            "实际扣费":result["final_account"]["fees_by_asset"],
            "准入后报价币余额":first["asset_balances"]["USDT"],
            "部分成交":fills,
            "实际报价币成交额":order["cumulative_price_quantity"],
            "订单终态":order["status"],
            "期末逐币余额":result["final_account"]["asset_balances"],
        }))?
    );
    Ok(())
}

fn spot_admission(
    intent: &OrderIntent,
    account: &OnlyAccountId,
    fee_budget: &OnlyMoney,
) -> Result<Value, Error> {
    let invalid = |error: onlyalpha_domain::errors::OnlyDomainError| Error(error.to_string());
    let principal = intent
        .quote_budget()
        .cloned()
        .ok_or_else(|| Error("SPOT_EXAMPLE_QUOTE_BUDGET".into()))?;
    let request = OnlyOrderRequest::new(OnlyOrderRequestInput {
        request_id: intent.reason_code().parse().map_err(invalid)?,
        instrument_id: intent.instrument().clone(),
        side: intent.side(),
        order_type: intent.order_type(),
        quantity: None,
        quote_budget: Some(principal.clone()),
        base_quantity_precision: Some(BASE_PRECISION),
        time_in_force: intent.time_in_force(),
        account_id: Some(account.clone()),
        offset: OnlyOffset::None,
        price: None,
        stop_price: None,
        expire_time: None,
        tags: Vec::new(),
        metadata: BTreeMap::new(),
        execution_intent: None,
    })
    .map_err(invalid)?
    .to_record();
    Ok(json!({
        "schema_version":1,"request":request,"principal":principal.to_record(),
        "fee_budget":[{"maximum":fee_budget.to_record(),"from_credit":false}],
        "market":{"schema_version":1,"verdict":"ACCEPT","source_ref":"spot-example-rules-v1",
            "request_digest":digest(&request)},
    }))
}

fn bars(instrument: &OnlyInstrumentId) -> Result<Vec<OnlyBar>, Box<dyn StdError>> {
    let first = OnlyTimestamp::from_datetime("2025-01-06T00:00:00Z".parse()?);
    let time = |minute: i64| {
        let offset = OnlyTimestamp::from_unix_seconds((minute * 60).into());
        OnlyTimestamp::from_unix_nanos(first.unix_nanos() + offset.unix_nanos()).to_datetime_exact()
    };
    let bar_type = json!({
        "schema_version":2,"instrument_id":instrument.to_record(),
        "semantic":{"schema_version":3,"formation":{"schema_version":1,"kind":"FIXED_DURATION",
            "window_minutes":1,"stride_minutes":1,"alignment":"SESSION_START"},
            "price_type":"LAST","adjustment_policy":"RAW"},
    });
    let volume = OnlyQuantity::new("100".parse()?, 0)?.to_record();
    ["100.00", "100.00", "120.00"]
        .into_iter()
        .zip(0_i64..)
        .map(|(price, minute)| {
            let price = OnlyPrice::new(price.parse()?, QUOTE_PRECISION)?.to_record();
            let start = time(minute)?;
            let end = time(minute + 1)?;
            Ok(OnlyBar::from_record(&json!({
                "schema_version":1,"bar_type":bar_type,"open":price,"high":price,"low":price,"close":price,
                "volume":volume,"quote_volume":null,"turnover":null,"trade_count":null,"open_interest":null,
                "bar_start":start.to_string(),"bar_end":end.to_string(),"ts_event":end.to_string(),"ts_init":end.to_string(),
                "is_closed":true,"revision":0,"adjustment_type":"RAW","trading_day":start.date().to_string(),
                "session_type":"REGULAR",
            }))?)
        })
        .collect()
}
