//! 通过公开原生策略入口回放冻结的 USD-M 离线样本。
use onlyalpha_broker::Scope;
use onlyalpha_broker_virtual::VirtualBroker;
use onlyalpha_data_source_binance::{
    usdm_contract_history::{FrozenContractCapture, replay_bars},
    usdm_facts::{Context, source_cut_row},
};
use onlyalpha_domain::{
    base::OnlyDomainModel,
    calendar::OnlyTradingCalendar,
    enums::{OnlyOrderSide, OnlyTimeInForce},
    instrument::OnlyInstrument,
    market_rules::OnlyStaticLimitRules,
    strategy::OrderIntent,
    time::OnlyTimestamp,
    trading::{
        OnlyCloseScope, OnlyExecutionIntent, OnlyExposureConstraint, OnlyPositionEffect,
        OnlyPositionMode, OnlyPositionSide, OnlyReferencePriceKind,
    },
    value::OnlyMoney,
};
use onlyalpha_runtime::{
    OnlyAlphaRuntime, RunBinding, RunConfiguration, TradingRunState,
    trading::{
        NamedFactorExpr,
        backtest::{PerpetualBacktestRequest, SingleInstrumentReplay, Source},
        callback::FrozenFactor,
    },
};
use onlyalpha_strategy::{
    callback::{
        InstrumentContext, InstrumentDecision, InstrumentStrategy, NativeInstrumentEntry,
        NativeInstrumentRegistry, StrategyParameter, StrategyResult, StrategySchedule,
    },
    definition::{FactorBinding, StrategyDefinition},
};
use onlyalpha_wasm_host::sha256_hex;
use serde_json::{Value, json};
use std::error::Error;

const DATA_VERSION: &str = "fixture-v2";
const FUNDING_BOUNDARY: u64 = 1_788_249_600_000_000_000;
const MINUTE_NS: u64 = 60_000_000_000;

struct LongRoundTrip;

impl InstrumentStrategy for LongRoundTrip {
    const ENTRY_POINT: &'static str = "binance_usdm_round_trip";
    const INSTANCE: Self = Self;
    const FACTORS: &'static [&'static str] = &["close"];

    fn on_bar(&self, context: &InstrumentContext<'_>) -> StrategyResult<InstrumentDecision> {
        let at = context.time.as_of;
        if context.factors.get("close")?.is_none() {
            return InstrumentDecision::hold("close is unavailable");
        }
        let (side, effect, exposure, limit) =
            if at == &OnlyTimestamp::from_unix_nanos((FUNDING_BOUNDARY - MINUTE_NS).into()) {
                (
                    OnlyOrderSide::Buy,
                    OnlyPositionEffect::Open,
                    OnlyExposureConstraint::None,
                    "60000",
                )
            } else if at == &OnlyTimestamp::from_unix_nanos((FUNDING_BOUNDARY + MINUTE_NS).into())
                && context.position.is_some()
            {
                (
                    OnlyOrderSide::Sell,
                    OnlyPositionEffect::Close,
                    OnlyExposureConstraint::ReduceOnly,
                    "61000",
                )
            } else {
                return InstrumentDecision::hold("wait for the next scheduled decision");
            };
        let intent = OnlyExecutionIntent::new(
            side,
            OnlyPositionSide::Long,
            effect,
            OnlyCloseScope::Any,
            exposure,
            OnlyPositionMode::Netting,
        )?;
        InstrumentDecision::contract_order(OrderIntent::contract_limit(
            context.instrument.clone(),
            intent,
            "0.002".parse()?,
            limit.parse()?,
            OnlyTimeInForce::Gtc,
            "finite USD-M example",
        )?)
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let capture: Value = serde_json::from_str(include_str!(
        "../../../../test-data/crypto-backtest/usdm-contract-capture-v1.json"
    ))?;
    let instrument = OnlyInstrument::from_record(&serde_json::from_str(include_str!(
        "../../../../test-data/crypto-backtest/usdm-instrument-v1.json"
    ))?)?;
    let as_text = |key: &str| -> Result<&str, Box<dyn Error>> {
        capture[key]
            .as_str()
            .ok_or_else(|| format!("missing capture field {key}").into())
    };
    let as_number = |key: &str| -> Result<i64, Box<dyn Error>> {
        capture[key]
            .as_i64()
            .ok_or_else(|| format!("missing capture field {key}").into())
    };
    let pin = as_text("fingerprint")?;
    let bars = replay_bars(
        &FrozenContractCapture {
            provider: as_text("provider")?,
            product: as_text("product")?,
            endpoint: as_text("endpoint")?,
            price_family: as_text("price_family")?,
            symbol: as_text("symbol")?,
            interval_minutes: as_number("interval_minutes")?.try_into()?,
            data_version: as_text("data_version")?,
            start_ms: as_number("start_ms")?,
            end_ms: as_number("end_ms")?,
            captured_at_ms: as_number("captured_at_ms")?,
            raw_sha256: as_text("raw_sha256")?,
            raw: include_bytes!(
                "../../../../test-data/crypto-backtest/usdm-contract-klines-v1.json"
            ),
        },
        pin,
        &instrument,
    )?;
    let start = OnlyTimestamp::from_datetime(*bars.first().ok_or("empty capture")?.bar_start());
    let terminal_at = i64::try_from(
        OnlyTimestamp::from_datetime(*bars.last().ok_or("empty capture")?.bar_end()).unix_nanos(),
    )? + 1_000;
    let source = Source::new(pin, pin, pin, DATA_VERSION, 1, bars.len() as u64)?;
    let replay = SingleInstrumentReplay::new(source, bars, &start)?;
    let calendar = OnlyTradingCalendar::from_record(&json!({
        "schema_version":1,"calendar_id":{"schema_version":1,"value":"binance-usdm"},
        "venue_id":{"schema_version":1,"value":"BINANCE"},
        "timezone":{"schema_version":1,"name":"UTC"},
        "sessions":[{"schema_version":1,"name":"regular","opens_at":"00:00:00","closes_at":"23:59:59","session_type":"REGULAR","belongs_to_trading_day_offset":0,"allows_orders":true,"allows_market_data":true}],
        "holidays":[],"weekend_days":[],"session_profile_id":null,"special_schedules":[],
        "calendar_version":1,"effective_from":null,"effective_to":null,
    }))?;
    let factors = [FrozenFactor {
        revision: sha256_hex(b"example USD-M close revision"),
        expression: NamedFactorExpr::compile("close", "$close")?,
    }];
    let kernel = sha256_hex(&std::fs::read(std::env::current_exe()?)?);
    static STRATEGIES: [NativeInstrumentEntry; 1] = [NativeInstrumentEntry::of::<LongRoundTrip>()];
    let registry = NativeInstrumentRegistry::install(&kernel, &STRATEGIES)?;
    let entry = LongRoundTrip::ENTRY_POINT;
    let definition = StrategyDefinition::new(
        StrategySchedule::InstrumentBarClose,
        sha256_hex(&registry.artifact_manifest(entry)?),
        [(
            String::from("close"),
            FactorBinding {
                revision: factors[0].revision.clone(),
                expression_sha256: factors[0].expression_sha256(),
            },
        )]
        .into(),
        std::collections::BTreeMap::<String, StrategyParameter>::new(),
        replay.strategy_input(&calendar)?,
    )?;
    let strategy = registry.load(entry, definition)?;
    use onlyalpha_strategy::callback::CallbackStrategy;
    let revision = strategy.definition().fingerprint();

    let source_rows: Vec<Value> = serde_json::from_str(include_str!(
        "../../../../test-data/crypto-backtest/usdm-source-rows.json"
    ))?;
    let mut rows = Vec::with_capacity(source_rows.len());
    for row in source_rows {
        let first = &row["facts"][0];
        let received_at = first["ts_init"]
            .as_str()
            .ok_or("missing reference visibility")?
            .parse()?;
        let context = Context {
            instrument_id: instrument.specification().instrument_id(),
            data_version: DATA_VERSION,
            source_sequence: first["source_sequence"]
                .as_i64()
                .ok_or("missing reference sequence")?,
            received_at,
        };
        let kind = if row["facts"].as_array().is_some_and(|v| v.len() == 1) {
            Some(OnlyReferencePriceKind::Mark)
        } else {
            None
        };
        let actual = source_cut_row(
            row["raw"]
                .as_str()
                .ok_or("missing reference original")?
                .as_bytes(),
            kind,
            &context,
        )?;
        if actual != row {
            return Err("reference original does not match the frozen vector".into());
        }
        rows.push(actual);
    }
    let mut config: Value = serde_json::from_str(include_str!(
        "../../../../test-data/crypto-backtest/usdm-run-configuration.json"
    ))?;
    let scope = Scope::decode(&json!({
        "engine":config["engine"], "runtime":config["runtime"], "account":config["account"],
        "gateway":config["gateway"], "generation":config["generation"], "runtime_kind":config["runtime_kind"],
    }))?;
    let cash = OnlyMoney::from_record(&json!({
        "schema_version":1,"amount":config["initial_cash"],"currency":config["currency"],
    }))?;
    let venue_config = json!({"matching":{"type":"NEXT_BAR_LINEAR_PERPETUAL"}});
    let venue = VirtualBroker::new(scope, &kernel, cash, &venue_config)?;
    config["profiles"]["cluster"]["revision"] = json!(revision);
    let terms = &mut config["perpetual"];
    let rules = OnlyStaticLimitRules::from_compiled_policy_json(
        terms["compiled_policy_json"]
            .as_str()
            .ok_or("missing compiled policy")?,
        terms["policy_fingerprint"]
            .as_str()
            .ok_or("missing policy digest")?,
    )?;
    terms["limit_rules"] = rules.to_record();
    terms["limit_rules_fingerprint"] = json!(rules.content_fingerprint());
    terms["source_cut_sha256"] = json!(onlyalpha_broker::digest(&json!(rows)));
    terms["source_rows"] = json!(rows);
    terms["execution_source_binding"] = json!(onlyalpha_broker::digest(venue.source_binding()));
    let configuration = RunConfiguration::from_record(config)?;
    let clocks = [FUNDING_BOUNDARY + 1_000_000_000];
    let binding = RunBinding::for_callback(
        &configuration,
        &kernel,
        &PerpetualBacktestRequest::input_fingerprint(&replay, terminal_at, &clocks),
        revision,
        revision,
        strategy.execution_fingerprint(),
    )?;
    let mut task = OnlyAlphaRuntime::new()?.backtest_perpetual(PerpetualBacktestRequest {
        replay: &replay,
        calendar: &calendar,
        configuration: &configuration,
        binding: &binding,
        strategy: &strategy,
        factors: &factors,
        venue_config: &venue_config,
        terminal_at,
        clock_steps: &clocks,
    })?;
    if !matches!(task.run(|_, _| Ok(()))?, TradingRunState::Drained) {
        return Err("USD-M sample did not drain".into());
    }
    let (session, _) = task.finish()?;
    println!(
        "{}",
        serde_json::to_string_pretty(&session.economic_result()["final_account"])?
    );
    Ok(())
}
