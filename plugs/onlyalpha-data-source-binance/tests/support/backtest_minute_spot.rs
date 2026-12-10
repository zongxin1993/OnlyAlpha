//! 官方现货分钟柱、冻结的模拟限价和单一 Runtime 交易链的整日对账。

use bigdecimal::BigDecimal;
use onlyalpha_broker::{Scope, digest};
use onlyalpha_broker_virtual::VirtualBroker;
use onlyalpha_data_source_binance::{
    reference_capture::original_sha256, spot_archive::SpotMinuteArchive,
};
use onlyalpha_domain::{
    base::OnlyDomainModel,
    enums::{OnlyOffset, OnlyOrderSide, OnlyOrderType, OnlyTimeInForce},
    execution::{OnlyOrderRequest, OnlyOrderRequestInput},
    identifiers::OnlyInstrumentId,
    market_rules::{OnlyStaticLimitRules, OnlyStaticLimitRulesInput},
    numeric::OnlyDecimal,
    strategy::{NamedFactor, OrderIntent, ReadonlyAccountState},
    time::OnlyTimestamp,
    value::{OnlyMoney, OnlyPrice, OnlyQuantity},
};
use onlyalpha_market_crypto::spot::{SpotRuleSnapshot, zero_fee_limit_replay_admission};
use onlyalpha_market_data::{finite_input::Axis, observations::FrozenMarketObservations};
use onlyalpha_runtime::{
    CompletedSession, Error, EventOutcome, OnlyAlphaRuntime, RunBinding, RunConfiguration, Session,
    StrategyPort, TradingRunState,
    trading::{
        backtest::{FrozenReplay, MemoryBacktestVenue, SingleInstrumentReplay, Source},
        execution::VirtualExecution,
        spot_owner::{SpotSessionOwner, spot_execution_fingerprint},
    },
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, env, fs};

const SPOT_SHA: &str = "e47a94c6c03fa18563145b3e975fc9f75314e3ca6e00a74ada1baf7dc0cd916c";
const MODEL: &str = "binance-spot-offline-minute-replay-v1";
const QUANTITY: &str = "0.00200";
const INITIAL_CASH: &str = "1000.00000000";
const SLOTS: usize = 1_440;

struct RoundTrip {
    orders: [(OnlyTimestamp, OnlyOrderSide, &'static str, &'static str); 2],
}

impl RoundTrip {
    fn new() -> Self {
        Self {
            orders: [
                (
                    timestamp("2026-12-01T15:55:00Z"),
                    OnlyOrderSide::Buy,
                    "61050.00",
                    "open-spot",
                ),
                (
                    timestamp("2026-12-01T16:05:00Z"),
                    OnlyOrderSide::Sell,
                    "61060.00",
                    "close-spot",
                ),
            ],
        }
    }
}

impl StrategyPort for RoundTrip {
    fn decide(
        &self,
        instrument: &OnlyInstrumentId,
        factors: &[NamedFactor],
        account: &ReadonlyAccountState,
    ) -> Result<Vec<OrderIntent>, Error> {
        let Some((_, side, limit, reason)) = self
            .orders
            .iter()
            .find(|order| &order.0 == account.timestamp())
        else {
            return Ok(Vec::new());
        };
        if !matches!(factors, [close] if close.name() == "close" && close.value().is_some()) {
            return Err(Error("SPOT_MINUTE_REPLAY_CLOSE_FACTOR_MISSING".into()));
        }
        OrderIntent::new(
            instrument.clone(),
            *side,
            OnlyOrderType::Limit,
            QUANTITY.parse().unwrap(),
            Some(limit.parse().unwrap()),
            OnlyTimeInForce::Gtc,
            reason,
        )
        .map(|intent| vec![intent])
        .map_err(|error| Error(error.to_string()))
    }
}

pub(super) fn verify(spot_csv: &[u8]) {
    use super::{DAY_END_MS, DAY_START_MS, assert_research_close, close_factor};

    let start = OnlyTimestamp::from_unix_millis(DAY_START_MS.into());
    let end = OnlyTimestamp::from_unix_millis(DAY_END_MS.into());
    let terminal = i64::try_from(end.unix_nanos()).unwrap() + 1;
    // 这些参数定义离线模拟规则。行情、成交触价和估值分别读取官方原列。
    let model = json!({
        "symbol":"BTCUSDT","status":"TRADING","baseAsset":"BTC","quoteAsset":"USDT",
        "baseAssetPrecision":8,"quoteAssetPrecision":8,"quoteCommissionPrecision":8,
        "isSpotTradingAllowed":true,"orderTypes":["MARKET","LIMIT"],
        "filters":[
            {"filterType":"PRICE_FILTER","minPrice":"0.01","maxPrice":"1000000","tickSize":"0.01"},
            {"filterType":"LOT_SIZE","minQty":"0.00001","maxQty":"9000","stepSize":"0.00001"},
            {"filterType":"NOTIONAL","minNotional":"5","maxNotional":"9000000",
             "applyMinToMarket":true,"applyMaxToMarket":false,"avgPriceMins":0}
        ],
    });
    let snapshot = SpotRuleSnapshot::capture(model.clone(), start.clone(), MODEL).unwrap();
    let instrument = snapshot.model_instrument().unwrap();
    let spec = instrument.specification();
    let id = spec.instrument_id().to_string();
    let quote = spec.quote_currency();
    let base = spec.base_currency().as_ref().unwrap();
    let price_precision = *spec.price_precision();
    let quantity_precision = *spec.quantity_precision();
    let model_parameter = |index: usize, name: &str| {
        Some(
            model["filters"][index][name]
                .as_str()
                .unwrap()
                .parse()
                .unwrap(),
        )
    };
    let rules = OnlyStaticLimitRules::new(OnlyStaticLimitRulesInput {
        instrument_id: spec.instrument_id().clone(),
        binding: digest(&snapshot.record()),
        policy: digest(&json!([
            MODEL,
            "ZERO_FEE",
            start.to_record(),
            end.to_record()
        ])),
        tradable: true,
        effective_from: start.to_datetime_exact().unwrap(),
        effective_to: Some(end.to_datetime_exact().unwrap()),
        price_tick: spec.tick_size().value().clone(),
        quantity_step: spec.step_size().value().clone(),
        minimum_price: model_parameter(0, "minPrice"),
        maximum_price: model_parameter(0, "maxPrice"),
        minimum_quantity: model_parameter(1, "minQty"),
        maximum_quantity: model_parameter(1, "maxQty"),
        minimum_notional: model_parameter(2, "minNotional"),
        maximum_notional: model_parameter(2, "maxNotional"),
        multiplier: spec.contract_multiplier().value().clone(),
    })
    .unwrap();
    let window = SpotMinuteArchive::open_microseconds(spot_csv, SPOT_SHA, DAY_START_MS, SLOTS)
        .unwrap()
        .bars(&instrument, DAY_START_MS, DAY_END_MS)
        .unwrap();
    assert_eq!(window.bars().len(), SLOTS);
    let source = Source::new(
        window.id(),
        window.snapshot(),
        window.dataset_binding(),
        window.data_version(),
        1,
        SLOTS as u64,
    )
    .unwrap();
    // 归一化切片由已核验 SPOT_SHA 的归档适配器生成，原档绑定仍随 Source 保留。
    let normalized = window
        .bars()
        .iter()
        .map(OnlyDomainModel::to_record)
        .collect::<Vec<_>>();
    let frozen = serde_json::to_vec(&normalized).unwrap();
    let frozen_digest = original_sha256(&frozen);
    let stride = 60_000_000_000;
    let axis = Axis::new(
        DAY_START_MS * 1_000_000 + stride,
        DAY_END_MS * 1_000_000 + stride,
        stride,
        SLOTS,
    )
    .unwrap();
    let cut =
        FrozenMarketObservations::read(&frozen, &frozen_digest, axis, window.bars()[0].bar_type())
            .unwrap();
    let mut frozen_source = source.record();
    frozen_source["dataset_binding"] = json!(digest(&json!([
        "FROZEN_BAR_OBSERVATIONS_V1",
        window.dataset_binding(),
        frozen_digest
    ])));
    let replay =
        SingleInstrumentReplay::from_frozen_bars(source, &cut, &start, &end, &end).unwrap();
    let inputs = replay.inputs();
    assert_eq!(inputs.records().len(), SLOTS);
    for (slot, input) in inputs.records().iter().enumerate() {
        let bar = input.bar();
        let minute_start = DAY_START_MS + slot as i64 * 60_000;
        let close = OnlyTimestamp::from_unix_millis((minute_start + 60_000).into());
        assert_eq!(
            OnlyTimestamp::from_datetime(*bar.bar_start()),
            OnlyTimestamp::from_unix_millis(minute_start.into())
        );
        assert_eq!(OnlyTimestamp::from_datetime(*bar.ts_event()), close);
        assert_eq!(OnlyTimestamp::from_datetime(*bar.ts_init()), close);
        assert_eq!(bar.to_record()["trading_day"], "2026-12-01");
    }
    let panel = replay.panel();
    let input_pin = MemoryBacktestVenue::input_fingerprint(panel, inputs, terminal);
    let factor = close_factor();
    let strategy = RoundTrip::new();
    let strategy_pin = digest(&json!([
        MODEL,
        factor.revision,
        factor.expression_sha256(),
        rules.content_fingerprint(),
        QUANTITY,
        strategy
            .orders
            .iter()
            .map(|(at, side, price, reason)| json!([at.to_record(), side.as_str(), price, reason]))
            .collect::<Vec<_>>(),
    ]));
    let artifact = original_sha256(&fs::read(env::current_exe().unwrap()).unwrap());
    let account = "spot-minute-day".parse().unwrap();
    let scope = Scope::backtest(
        &"backtest-input".parse().unwrap(),
        &"spot-minute-day".parse().unwrap(),
        &"virtual".parse().unwrap(),
        &account,
        &artifact,
    )
    .unwrap();
    let cash = OnlyMoney::new(INITIAL_CASH.parse().unwrap(), quote.clone()).unwrap();
    let mut config = scope.record();
    config["schema_version"] = json!(4);
    config["account_checkpoint_version"] = json!(5);
    config["currency"] = quote.to_record();
    config["initial_cash"] = json!(INITIAL_CASH);
    config["capitals"] = json!({"spot":INITIAL_CASH});
    config["profiles"] =
        json!({"spot":{"schema_version":1,"revision":strategy_pin,"instruments":[id],"rules":[]}});
    config["instruments"] = json!([{
        "schema_version":1,"id":id,"price_precision":price_precision,
        "quantity_precision":quantity_precision,"multiplier":"1",
    }]);
    config["spot_balances"] = json!([
        cash.to_record(),
        OnlyMoney::new("0".parse().unwrap(), base.clone())
            .unwrap()
            .to_record()
    ]);
    config["spot_base_currencies"] = json!({(id):base.to_record()});
    let configuration = RunConfiguration::from_record(config).unwrap();
    let matching = json!({
        "matching":{"type":"NEXT_BAR_CASH_SPOT"},
        "latency":{"submit_ns":0,"acceptance_ns":0,"fill_ns":0},
    });
    let broker = VirtualBroker::new(scope.clone(), &artifact, cash, &matching).unwrap();
    let broker_binding = broker.source_binding().clone();
    let broker_source = digest(&broker_binding);
    let rates = BTreeMap::new();
    let binding = RunBinding::for_callback(
        &configuration,
        &artifact,
        &input_pin,
        &strategy_pin,
        &strategy_pin,
        &artifact,
    )
    .unwrap()
    .with_execution_fingerprint(&spot_execution_fingerprint(&broker_source, &rates))
    .unwrap();

    let run = || {
        let venue = MemoryBacktestVenue::new(
            &configuration,
            panel,
            &artifact,
            &matching,
            &broker_source,
            inputs,
            terminal,
            &input_pin,
        )
        .unwrap();
        let owner = SpotSessionOwner::new(
            Session::new(&configuration, &binding).unwrap(),
            scope.clone(),
            &broker_source,
            rates.clone(),
            |intent: &OrderIntent, at: &OnlyTimestamp, _: &OnlyDecimal| {
                let request = OnlyOrderRequest::new(OnlyOrderRequestInput {
                    request_id: intent.reason_code().parse().unwrap(),
                    instrument_id: intent.instrument().clone(),
                    side: intent.side(),
                    order_type: intent.order_type(),
                    quantity: Some(
                        OnlyQuantity::new(intent.quantity().unwrap().clone(), quantity_precision)
                            .unwrap(),
                    ),
                    quote_budget: None,
                    base_quantity_precision: None,
                    time_in_force: intent.time_in_force(),
                    account_id: Some(account.clone()),
                    offset: OnlyOffset::None,
                    price: Some(
                        OnlyPrice::new(intent.limit_price().unwrap().clone(), price_precision)
                            .unwrap(),
                    ),
                    stop_price: None,
                    expire_time: None,
                    tags: Vec::new(),
                    metadata: BTreeMap::new(),
                    execution_intent: None,
                })
                .unwrap();
                zero_fee_limit_replay_admission(&rules, &instrument, &request, at)
                    .map_err(|error| Error(error.to_string()))
            },
        )
        .unwrap();
        let mut task = OnlyAlphaRuntime::new()
            .unwrap()
            .backtest_with_ports(
                FrozenReplay::new(panel, panel.snapshot(), panel.content_digest()).unwrap(),
                &configuration,
                vec![close_factor().expression],
                RoundTrip::new(),
                VirtualExecution::new(owner, venue).unwrap(),
            )
            .unwrap();
        let mut observed = Vec::with_capacity(SLOTS);
        let mut decisions = Vec::new();
        let status = task
            .run(|_, outcome| {
                if let EventOutcome::Market(bar) = outcome {
                    let value = bar.values()[0][0].as_ref().unwrap();
                    observed.push((bar.timestamp().clone(), value.to_string().parse().unwrap()));
                    if !bar.intents().is_empty() {
                        assert_eq!(bar.intents().len(), 1);
                        decisions.push(bar.timestamp().clone());
                    }
                }
                Ok(())
            })
            .unwrap();
        assert!(matches!(status, TradingRunState::Drained));
        assert_eq!(
            decisions,
            strategy.orders.each_ref().map(|(at, _, _, _)| at.clone())
        );
        let (_, _, _, execution) = task.into_parts();
        let (owner, venue) = execution.into_parts();
        let checkpoint = venue.spot_replay_checkpoint(owner.session()).unwrap();
        let completed_venue = venue.finish().unwrap();
        let source_trace = completed_venue.spot_source_trace().unwrap();
        let completed = owner.finish_with_venue(&completed_venue).unwrap();
        (completed, checkpoint, source_trace, observed)
    };
    let (completed, (checkpoint, checkpoint_digest), (source_bytes, source_digest), observed) =
        run();
    assert_research_close(panel, &observed);
    assert_eq!(
        observed.first().unwrap().0,
        timestamp("2026-12-01T00:01:00Z")
    );
    assert_eq!(observed.last().unwrap().0, end);
    assert_eq!(
        checkpoint["market"]["inputs"]["sources"],
        json!([frozen_source])
    );
    assert_eq!(checkpoint["market"]["terminal_at"], terminal);
    assert_eq!(binding.record()["input_pin"], input_pin);
    verify_economics(&completed, &observed, spot_csv);

    let restore = |record: &Value, digest: &str| {
        Session::restore_spot_prefix(
            &configuration,
            &binding,
            &broker_binding,
            &broker_source,
            65_536,
            record,
            digest,
        )
    };
    let (mut restored, restored_broker) = restore(&checkpoint, &checkpoint_digest).unwrap();
    for sequence in 1..=restored.sequence() {
        restored.acknowledge(sequence).unwrap();
    }
    let restored = restored
        .finish_spot_replay(restored_broker, &source_bytes, &source_digest)
        .unwrap();
    assert_eq!(
        restored.economic_result()["run"]["initial_time"],
        start.to_record()
    );
    assert_eq!(
        restored.economic_result()["run"]["final_time"],
        OnlyTimestamp::from_unix_nanos(terminal.into()).to_record()
    );
    compare_run(&completed, &restored);
    let mut wrong_input = checkpoint;
    wrong_input["market"]["inputs"]["sources"][0]["dataset_binding"] = json!("0".repeat(64));
    assert!(
        matches!(restore(&wrong_input, &digest(&wrong_input)), Err(error) if error.0 == "MEMORY_SPOT_MARKET_CUT"),
        "重算检查点摘要后，仍须拒绝与 Run 冻结来源错配的原件"
    );
    let (repeated, _, _, repeated_observed) = run();
    compare_run(&completed, &repeated);
    assert_eq!(observed, repeated_observed);
}

fn verify_economics(
    completed: &CompletedSession,
    observed: &[(OnlyTimestamp, OnlyDecimal)],
    spot_csv: &[u8],
) {
    let report = completed.economic_result();
    assert_eq!(report["execution"]["trade_count"], 2);
    assert_eq!(report["final_account"]["fees_by_asset"], json!({}));
    assert!(report["final_account"]["available_margin"].is_null());
    assert_eq!(report["final_account"]["cash"], "1000.02000000");
    assert_eq!(report["final_account"]["equity"], "1000.02000000");
    let summary = &report["runtime_performance"]["summary"];
    assert_eq!(summary["initial_equity"], INITIAL_CASH);
    assert_eq!(summary["final_equity"], "1000.02000000");
    assert_eq!(summary["net_pnl"], "0.02000000");
    assert_eq!(summary["return_since_start"], "0.00002000");
    // 官方 15:57Z 与 16:00Z 收盘分别为 61116.77 与 61035.67，
    // 持仓为 0.002，现金为 877.9，权益从 1000.13354 降至 999.97134。
    assert_eq!(summary["high_water_mark"], "1000.13354000");
    assert_eq!(summary["maximum_drawdown"], "-0.00016218");
    let timeline = report["runtime_performance"]["timeline"]
        .as_array()
        .unwrap();
    assert_eq!(timeline.len(), SLOTS + 1);
    assert_eq!(timeline[0]["snapshot"]["cash"], INITIAL_CASH);
    let holding_start = timestamp("2026-12-01T15:56:00Z");
    let holding_end = timestamp("2026-12-01T16:06:00Z");
    let quantity: BigDecimal = "0.002".parse().unwrap();
    let invested_cash: BigDecimal = "877.9".parse().unwrap();
    for ((point, (at, observed_close)), raw) in timeline[1..]
        .iter()
        .zip(observed)
        .zip(std::str::from_utf8(spot_csv).unwrap().lines())
    {
        let close = raw.split(',').nth(4).unwrap();
        assert_eq!(observed_close, &close.parse().unwrap());
        let raw_close: BigDecimal = close.parse().unwrap();
        let (cash, equity) = if at < &holding_start {
            (INITIAL_CASH, INITIAL_CASH.to_owned())
        } else if at < &holding_end {
            (
                "877.90000000",
                (&invested_cash + &quantity * raw_close)
                    .with_scale(8)
                    .to_plain_string(),
            )
        } else {
            ("1000.02000000", "1000.02000000".to_owned())
        };
        assert_eq!(point["source_time"], at.to_record()["unix_nanos"]);
        assert_eq!(point["snapshot"]["cash"], cash, "现货现金。{at:?}");
        assert_eq!(point["snapshot"]["equity"], equity, "现货权益。{at:?}");
    }
    assert_eq!(
        completed
            .facts()
            .iter()
            .filter(|event| event.input()["op"] == "SPOT_VALUATION")
            .count(),
        SLOTS,
    );
    let fills = completed
        .facts()
        .iter()
        .filter(|event| event.input()["op"] == "FILL")
        .collect::<Vec<_>>();
    assert_eq!(fills.len(), 2);
    for (fill, (visible, price)) in fills.iter().zip([
        ("2026-12-01T15:56:00Z", "61050.00"),
        ("2026-12-01T16:06:00Z", "61060.00"),
    ]) {
        let broker = &fill.input()["broker_record"];
        let venue_fill = &broker["payload"]["fill"];
        assert_eq!(venue_fill["quantity"]["value"], QUANTITY);
        assert_eq!(venue_fill["price"]["value"], price);
        assert_eq!(venue_fill["ts_init"], timestamp(visible).to_record());
        assert_eq!(broker["payload"]["spot_fees"], json!([]));
    }
    assert_eq!(
        report["final_account"]["asset_balances"]["BTC"]["total"],
        "0.00000000"
    );
}

fn compare_run(expected: &CompletedSession, actual: &CompletedSession) {
    assert_eq!(expected.economic_result(), actual.economic_result());
    assert_eq!(expected.account_checkpoint(), actual.account_checkpoint());
    assert_eq!(expected.equity_points(), actual.equity_points());
    assert!(
        expected
            .facts()
            .iter()
            .map(|event| event.input())
            .eq(actual.facts().iter().map(|event| event.input()))
    );
}

fn timestamp(time: &str) -> OnlyTimestamp {
    OnlyTimestamp::from_datetime(time.parse().unwrap())
}
