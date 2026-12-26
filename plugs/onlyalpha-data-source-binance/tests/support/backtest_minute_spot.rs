//! 官方现货分钟柱、冻结的模拟限价和单一 Runtime 交易链的整日对账。

use super::goldens::native_registry;
use bigdecimal::BigDecimal;
use onlyalpha_broker::{Scope, digest};
use onlyalpha_broker_virtual::VirtualBroker;
use onlyalpha_data_source_binance::{
    reference_capture::original_sha256, spot_archive::SpotMinuteArchive,
};
use onlyalpha_domain::{
    base::OnlyDomainModel,
    enums::{OnlyOrderSide, OnlyOrderType},
    execution::OnlyOrderRequest,
    market_rules::{OnlyStaticLimitRules, OnlyStaticLimitRulesInput},
    numeric::OnlyDecimal,
    time::OnlyTimestamp,
    value::{OnlyMoney, OnlyPrice},
};
use onlyalpha_market_crypto::spot::{
    SpotRuleSnapshot, continuous_calendar, zero_fee_limit_replay_admission,
};
use onlyalpha_market_data::{finite_input::Axis, observations::FrozenMarketObservations};
use onlyalpha_runtime::{
    CompletedSession, Error, EventOutcome, OnlyAlphaRuntime, RunBinding, RunConfiguration, Session,
    TradingRunState,
    trading::backtest::{
        MemoryBacktestVenue, SingleInstrumentReplay, Source, SpotLimitBacktestRequest,
        SpotLimitPolicy,
    },
};
use onlyalpha_strategy::{
    callback::{CallbackStrategy, InstrumentStrategy, StrategyParameter, StrategySchedule},
    definition::{FactorBinding, StrategyDefinition},
};
use serde_json::{Value, json};

const SPOT_SHA: &str = "e47a94c6c03fa18563145b3e975fc9f75314e3ca6e00a74ada1baf7dc0cd916c";
const MODEL: &str = "binance-spot-offline-minute-replay-v1";
const QUANTITY: &str = "0.00200";
const INITIAL_CASH: &str = "1000.00000000";
const SLOTS: usize = 1_440;

use super::minute_round_trip::SpotRoundTrip;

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
    let quote = spec.quote_currency();
    let base = spec.base_currency().as_ref().unwrap();
    let price_precision = *spec.price_precision();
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
    let factors = [close_factor()];
    let (artifact, registry) = native_registry();
    let calendar = continuous_calendar(MODEL, "BINANCE").unwrap();
    let definition = StrategyDefinition::new(
        StrategySchedule::InstrumentBarClose,
        original_sha256(
            &registry
                .artifact_manifest(SpotRoundTrip::ENTRY_POINT)
                .unwrap(),
        ),
        [(
            "close".into(),
            FactorBinding {
                revision: factors[0].revision.clone(),
                expression_sha256: factors[0].expression_sha256(),
            },
        )]
        .into(),
        [
            (
                "open_at_ns".into(),
                StrategyParameter::Integer(DAY_START_MS * 1_000_000 + (15 * 60 + 55) * stride),
            ),
            (
                "close_at_ns".into(),
                StrategyParameter::Integer(DAY_START_MS * 1_000_000 + (16 * 60 + 5) * stride),
            ),
            (
                "target_quantity".into(),
                StrategyParameter::Decimal(QUANTITY.parse().unwrap()),
            ),
        ]
        .into(),
        replay.strategy_input(&calendar).unwrap(),
    )
    .unwrap();
    let strategy = registry
        .load(SpotRoundTrip::ENTRY_POINT, definition)
        .unwrap();
    let price = |value: &str| OnlyPrice::new(value.parse().unwrap(), price_precision).unwrap();
    let policy = SpotLimitPolicy::new(rules.clone(), price("61050.00"), price("61060.00")).unwrap();
    let account = "spot-minute-day".parse().unwrap();
    let scope = Scope::backtest(
        &"backtest-input".parse().unwrap(),
        &"spot-minute-day".parse().unwrap(),
        &"virtual".parse().unwrap(),
        &account,
        artifact,
    )
    .unwrap();
    let cash = OnlyMoney::new(INITIAL_CASH.parse().unwrap(), quote.clone()).unwrap();
    let balances = [
        cash.clone(),
        OnlyMoney::new("0".parse().unwrap(), base.clone()).unwrap(),
    ];
    let configuration = RunConfiguration::spot_cash_backtest(
        &scope,
        &instrument,
        &cash,
        &balances,
        &"spot".parse().unwrap(),
        &cash,
        strategy.definition(),
    )
    .unwrap();
    let matching = json!({
        "matching":{"type":"NEXT_BAR_CASH_SPOT"},
        "latency":{"submit_ns":0,"acceptance_ns":0,"fill_ns":0},
    });
    let broker = VirtualBroker::new(scope, artifact, cash, &matching).unwrap();
    let broker_binding = broker.source_binding().clone();
    let broker_source = digest(&broker_binding);
    let bind = |policy: &SpotLimitPolicy| {
        RunBinding::for_spot_limits(
            &configuration,
            artifact,
            &input_pin,
            &strategy,
            policy,
            &broker_source,
        )
        .unwrap()
    };
    let binding = bind(&policy);
    assert_eq!(
        binding.record()["callback_execution"],
        strategy.execution_fingerprint()
    );
    assert_eq!(
        binding.record()["spot_limit_policy"]["rules"],
        rules.to_record()
    );
    let runtime = OnlyAlphaRuntime::new().unwrap();
    let start_task = |chosen| {
        runtime.backtest_spot_limits(
            SpotLimitBacktestRequest {
                replay: &replay,
                calendar: &calendar,
                configuration: &configuration,
                binding: &binding,
                strategy: &strategy,
                factors: &factors,
                policy: chosen,
                venue_config: &matching,
                venue_source: &broker_source,
                terminal_at: terminal,
            },
            |rules, request, at| {
                zero_fee_limit_replay_admission(rules, &instrument, request, at)
                    .map_err(|error| Error(error.to_string()))
            },
        )
    };
    let altered =
        SpotLimitPolicy::new(rules.clone(), price("61049.99"), price("61060.00")).unwrap();
    assert_ne!(binding.fingerprint(), bind(&altered).fingerprint());
    assert!(
        matches!(start_task(&altered), Err(Error(code)) if code == "BACKTEST_REPLAY_SPOT_LIMIT_BINDING")
    );
    let altered_sell =
        SpotLimitPolicy::new(rules.clone(), price("61050.00"), price("61060.01")).unwrap();
    assert_ne!(binding.fingerprint(), bind(&altered_sell).fingerprint());
    assert!(
        matches!(start_task(&altered_sell), Err(Error(code)) if code == "BACKTEST_REPLAY_SPOT_LIMIT_BINDING")
    );
    let run = || {
        let mut task = start_task(&policy).unwrap();
        let mut observed = Vec::with_capacity(SLOTS);
        let mut decisions = Vec::new();
        let status = task
            .run(|_, outcome| {
                if let EventOutcome::Market(bar) = outcome {
                    let value = bar.values()[0][0].as_ref().unwrap();
                    observed.push((bar.timestamp().clone(), value.to_string().parse().unwrap()));
                    if !bar.intents().is_empty() {
                        assert_eq!(bar.intents().len(), 1);
                        let intent = bar.intents()[0].intent();
                        assert_eq!(intent.order_type(), OnlyOrderType::Limit);
                        assert_eq!(intent.quantity(), Some(&QUANTITY.parse().unwrap()));
                        decisions.push((
                            bar.timestamp().clone(),
                            intent.side(),
                            intent.limit_price().unwrap().clone(),
                        ));
                    }
                }
                Ok(())
            })
            .unwrap();
        assert!(matches!(status, TradingRunState::Drained));
        assert_eq!(
            decisions,
            [
                (
                    timestamp("2026-12-01T15:55:00Z"),
                    OnlyOrderSide::Buy,
                    "61050.00".parse().unwrap()
                ),
                (
                    timestamp("2026-12-01T16:05:00Z"),
                    OnlyOrderSide::Sell,
                    "61060.00".parse().unwrap()
                ),
            ]
        );
        let rows = task.decisions();
        assert_eq!(rows.len(), SLOTS);
        let mut unique = std::collections::BTreeSet::new();
        for (i, row) in rows.iter().enumerate() {
            assert_eq!(row.input_identity, inputs.records()[i].identity());
            assert!(unique.insert(&row.decision_identity));
            assert_eq!(row.at, observed[i].0);
            assert_eq!(row.account.timestamp(), &row.at);
            assert_eq!(row.factors.get("close").unwrap(), Some(&observed[i].1));
            assert!(row.open_orders.is_empty());
            assert_eq!(row.decision_block, None);
            let minute = i + 1;
            let (target, reason, side) = match minute {
                955 => (Some(QUANTITY), "open-spot", Some(OnlyOrderSide::Buy)),
                965 => (Some("0"), "close-spot", Some(OnlyOrderSide::Sell)),
                _ => (None, "hold-spot", None),
            };
            assert_eq!(row.decision.reason(), reason);
            assert_eq!(
                row.decision.quantity(),
                target.map(|value| value.parse().unwrap()).as_ref()
            );
            assert_eq!(row.intent.as_ref().map(|intent| intent.side()), side);
            if let Some(intent) = &row.intent {
                assert_eq!(intent.reason_code(), row.decision_identity);
            }
            if (956..=965).contains(&minute) {
                assert_eq!(row.account.positions().len(), 1);
                assert_eq!(
                    row.account.positions()[0].quantity(),
                    &QUANTITY.parse().unwrap()
                );
            } else {
                assert!(row.account.positions().is_empty());
            }
        }
        let checkpoint = task.spot_replay_checkpoint().unwrap();
        let (completed, completed_venue) = task.finish().unwrap();
        let source_trace = completed_venue.spot_source_trace().unwrap();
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

    assert!(
        Session::restore_spot_prefix(
            &configuration,
            &bind(&altered),
            &broker_binding,
            &broker_source,
            65_536,
            &checkpoint,
            &checkpoint_digest,
        )
        .is_err()
    );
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
    // 使用冻结交易规则和标的独立重算两次准入原件，包含本金、规则来源和请求摘要。
    let admissions = checkpoint["applied"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["op"] == "ADMIT")
        .collect::<Vec<_>>();
    assert_eq!(admissions.len(), 2);
    for row in admissions {
        let payload = &row["payload"];
        let order = OnlyOrderRequest::from_record(&payload["request"]).unwrap();
        let at = OnlyTimestamp::from_unix_nanos(row["time"].as_u64().unwrap().into());
        let expected = zero_fee_limit_replay_admission(&rules, &instrument, &order, &at).unwrap();
        let mut market_input = payload.clone();
        let order_id = market_input
            .as_object_mut()
            .unwrap()
            .remove("order")
            .unwrap();
        assert!(order_id.as_str().is_some_and(|id| !id.is_empty()));
        assert_eq!(market_input, expected);
    }
    let mut repriced = checkpoint.clone();
    let first_order = repriced["applied"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|input| input["op"] == "ADMIT")
        .unwrap();
    first_order["payload"]["request"]["price"] = price("61049.99").to_record();
    assert!(matches!(restore(&repriced, &digest(&repriced)),
        Err(error) if error.0 == "BACKTEST_REPLAY_SPOT_LIMIT_ADMISSION"));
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
