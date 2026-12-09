//! 通过公开原生策略入口回放冻结的 USD-M 离线样本。
use onlyalpha_broker::Scope;
use onlyalpha_broker_virtual::VirtualBroker;
use onlyalpha_data_source_binance::{
    component_installation::{FileHistoryRecorder, VerifiedUsdmReferenceRow},
    usdm_contract_history::{FrozenContractCapture, replay_bars},
    usdm_facts::{Context, source_cut_row},
};
use onlyalpha_domain::{
    base::OnlyDomainModel,
    calendar::OnlyTradingCalendar,
    enums::{OnlyOrderSide, OnlyTimeInForce},
    instrument::OnlyInstrument,
    market::OnlyBar,
    market_rules::OnlyStaticLimitRules,
    strategy::OrderIntent,
    time::OnlyTimestamp,
    trading::{
        OnlyCloseScope, OnlyExecutionIntent, OnlyExposureConstraint, OnlyPositionEffect,
        OnlyPositionMode, OnlyPositionSide,
    },
    value::OnlyMoney,
};
use onlyalpha_runtime::{
    CompletedSession, OnlyAlphaRuntime, RunBinding, RunConfiguration, TradingRunState,
    trading::{
        NamedFactorExpr,
        backtest::{
            PerpetualBacktestRequest, PerpetualBacktestTask, SingleInstrumentReplay, Source,
        },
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
use onlyalpha_wasm_host::{
    io::{Receipt, Route, Routes},
    is_valid_sha256_hex, sha256_hex,
    source_plugin::{
        UsdmReferenceHistoryBinding,
        types::{
            Identity, Instrument, OperationRequest, ReferencePart, ReferenceRole, UsdmHistoryKind,
            UsdmHistoryRequest,
        },
    },
};
use serde_json::{Value, json};
use std::{error::Error, fs, path::Path};

#[path = "../usdm_archive_replay.rs"]
mod archive;
#[path = "../usdm_funding_sim_replay.rs"]
mod funding_sim;
#[path = "../funding_sim_evidence.rs"]
mod funding_sim_evidence;

const DATA_VERSION: &str = "fixture-v2";
const FUNDING_BOUNDARY: u64 = 1_788_249_600_000_000_000;
const MINUTE_NS: u64 = 60_000_000_000;
const REFERENCE_MANIFEST: &[u8] =
    include_bytes!("../../../../test-data/crypto-backtest/usdm-reference-history/manifest.json");
const SIMULATION_CONFIGURATION: &str =
    include_str!("../../../../test-data/crypto-backtest/usdm-run-configuration.json");

struct ReplaySample<'a> {
    replay: SingleInstrumentReplay,
    terminal_at: i64,
    clocks: Vec<u64>,
    rows: Vec<Value>,
    reference_source: &'static str,
    data_version: &'a str,
    strategy_entry: &'static str,
}

struct ReplayRunner {
    kernel: String,
    registry: &'static NativeInstrumentRegistry,
}

fn replay(source: Source, bars: Vec<OnlyBar>) -> Result<SingleInstrumentReplay, Box<dyn Error>> {
    let start = OnlyTimestamp::from_datetime(*bars.first().ok_or("empty capture")?.bar_start());
    Ok(SingleInstrumentReplay::new(source, bars, &start)?)
}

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

fn read_reference_rows(
    directory: &Path,
    instrument: &OnlyInstrument,
) -> Result<Vec<Value>, Box<dyn Error>> {
    let manifest: Value = serde_json::from_slice(REFERENCE_MANIFEST)?;
    if manifest["provenance"] != "controlled-localhost-tls-wasm" {
        return Err("unexpected reference capture provenance".into());
    }
    let exchange_info = include_bytes!(
        "../../../../test-data/crypto-backtest/usdm-reference-history/exchange-info.json"
    );
    let exchange_sha256 = manifest["exchange_info_sha256"]
        .as_str()
        .ok_or("missing frozen directory digest")?;
    let binding = UsdmReferenceHistoryBinding::from_exchange_info(
        &ReferencePart {
            role: ReferenceRole::UsdmExchangeInfo,
            source_ref: "/fapi/v1/exchangeInfo".into(),
            request_parameters: vec![],
            original_sha256: sha256_hex(exchange_info),
            bytes: exchange_info.to_vec(),
        },
        exchange_sha256,
        instrument.specification().raw_symbol().value(),
    )?;
    let identity: Identity = serde_json::from_value(manifest["identity"].clone())?;
    let wire_instrument: Instrument = serde_json::from_value(manifest["instrument"].clone())?;
    let data_version = manifest["data_version"]
        .as_str()
        .ok_or("missing data version")?;
    if wire_instrument.id != instrument.specification().instrument_id().to_string()
        || data_version != DATA_VERSION
    {
        return Err("reference capture belongs to another replay series".into());
    }
    let artifact = manifest["artifacts"]["component_sha256"]
        .as_str()
        .ok_or("missing capture artifact")?;
    for name in ["lookup_verifier_sha256", "reference_verifier_sha256"] {
        if !manifest["artifacts"][name]
            .as_str()
            .is_some_and(is_valid_sha256_hex)
        {
            return Err("invalid frozen verifier artifact digest".into());
        }
    }
    let start_ms = manifest["start_ms"]
        .as_i64()
        .ok_or("missing window start")?;
    let end_ms = manifest["end_ms"].as_i64().ok_or("missing window end")?;
    let first_decision = i128::from(FUNDING_BOUNDARY - MINUTE_NS);

    let mut rows = Vec::new();
    for (name, kind, archive) in [
        (
            "mark",
            UsdmHistoryKind::Mark,
            include_bytes!(
                "../../../../test-data/crypto-backtest/usdm-reference-history/mark.page"
            )
            .as_slice(),
        ),
        (
            "index",
            UsdmHistoryKind::Index,
            include_bytes!(
                "../../../../test-data/crypto-backtest/usdm-reference-history/index.page"
            )
            .as_slice(),
        ),
    ] {
        let capture = &manifest["captures"][name];
        let capture_id = capture["id"].as_str().ok_or("missing capture ID")?;
        let receipts: [Receipt; 1] = serde_json::from_value(capture["receipts"].clone())?;
        let [receipt] = &receipts;
        if capture_id.is_empty()
            || !capture_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
            || !is_valid_sha256_hex(&receipt.sha256)
        {
            return Err("invalid frozen page path".into());
        }
        let route_specs: Vec<Route> = serde_json::from_value(capture["routes"].clone())?;
        let routes = Routes::new(route_specs)?;
        let copy = directory.join(capture_id);
        fs::create_dir(&copy)?;
        fs::write(
            copy.join(format!("{:016}-{}", receipt.sequence, receipt.sha256)),
            archive,
        )?;

        let recorder = FileHistoryRecorder::open(
            directory,
            capture_id,
            artifact,
            identity.clone(),
            OperationRequest::UsdmHistory(UsdmHistoryRequest {
                instrument: wire_instrument.clone(),
                data_version: data_version.into(),
                start_ms,
                end_ms,
                kind,
            }),
            routes,
            16 * 1024,
            1,
        )?
        .with_usdm_reference_history(binding.clone())?;
        let verified = recorder.read_usdm_reference_history(&receipts)?;
        let [row] = verified.as_slice() else {
            return Err("expected a single frozen slot per reference series".into());
        };
        let VerifiedUsdmReferenceRow {
            fact,
            request_started_at_ns,
            received_at_ns,
            ..
        } = row;
        let closed_at =
            i128::try_from(OnlyTimestamp::from_datetime(*fact.ts_event()).unix_nanos())?;
        let initialized_at =
            i128::try_from(OnlyTimestamp::from_datetime(*fact.ts_init()).unix_nanos())?;
        if closed_at != i128::from(end_ms) * 1_000_000
            || closed_at > i128::from(*request_started_at_ns)
            || request_started_at_ns > received_at_ns
            || capture["request_started_at_ns"].as_i64() != Some(*request_started_at_ns)
            || capture["received_at_ns"].as_i64() != Some(*received_at_ns)
            || initialized_at != i128::from(*received_at_ns)
            || initialized_at >= first_decision
        {
            return Err(
                "reference slot was not closed and visible before the first decision".into(),
            );
        }
        rows.push(row.source_cut_row());
    }
    Ok(rows)
}

fn main() -> Result<(), Box<dyn Error>> {
    static STRATEGIES: [NativeInstrumentEntry; 3] = [
        NativeInstrumentEntry::of::<LongRoundTrip>(),
        NativeInstrumentEntry::of::<archive::ArchiveRoundTrip>(),
        NativeInstrumentEntry::of::<funding_sim::FundingLong>(),
    ];
    let kernel = sha256_hex(&fs::read(std::env::current_exe()?)?);
    let registry = NativeInstrumentRegistry::install(&kernel, &STRATEGIES)?;
    let runner = ReplayRunner { kernel, registry };
    let mut arguments = std::env::args_os().skip(1);
    match (arguments.next(), arguments.next(), arguments.next()) {
        (None, None, None) => {}
        (Some(option), Some(directory), None) if option == "--archive-dir" => {
            let result = archive::run_repeatable(Path::new(&directory), &runner)?;
            println!("{}", serde_json::to_string_pretty(&result)?);
            return Ok(());
        }
        (Some(option), Some(directory), None) if option == "--funding-sim-archive-dir" => {
            let result = funding_sim::run(Path::new(&directory), &runner)?;
            println!("{}", serde_json::to_string_pretty(&result)?);
            return Ok(());
        }
        _ => {
            return Err("usage: usdm_perpetual [--archive-dir <directory> | --funding-sim-archive-dir <directory>]".into());
        }
    }
    let session = run_sample(controlled_sample(&instrument()?)?, &runner)?;
    let result = session.economic_result();
    let account = &result["final_account"];
    let count = |op| {
        session
            .facts()
            .iter()
            .filter(|fact| fact.input()["op"] == op)
            .count()
    };
    if count("FILL") != 2
        || count("FUNDING") != 1
        || account["cash"] != "101.86700000"
        || account["fees"] != "0.12100000"
        || account["released_margin"] != "12.00000000"
        || !flat_at_end(result)
    {
        return Err("USD-M sample did not match the expected trade and account result".into());
    }
    println!("{}", serde_json::to_string_pretty(account)?);
    Ok(())
}

fn instrument() -> Result<OnlyInstrument, Box<dyn Error>> {
    let record = serde_json::from_str(include_str!(
        "../../../../test-data/crypto-backtest/usdm-instrument-v1.json"
    ))?;
    Ok(OnlyInstrument::from_record(&record)?)
}

fn controlled_sample(instrument: &OnlyInstrument) -> Result<ReplaySample<'static>, Box<dyn Error>> {
    let capture: Value = serde_json::from_str(include_str!(
        "../../../../test-data/crypto-backtest/usdm-contract-capture-v1.json"
    ))?;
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
        instrument,
    )?;
    let terminal_at = i64::try_from(
        OnlyTimestamp::from_datetime(*bars.last().ok_or("empty capture")?.bar_end()).unix_nanos(),
    )? + 1_000;
    let dataset_binding = sha256_hex(&serde_json::to_vec(&json!([
        "ONLYALPHA_EXAMPLE_USDM_REPLAY_V1",
        pin,
        sha256_hex(REFERENCE_MANIFEST),
    ]))?);
    let source = Source::new(
        pin,
        pin,
        &dataset_binding,
        DATA_VERSION,
        1,
        bars.len() as u64,
    )?;
    let directory =
        std::env::temp_dir().join(format!("onlyalpha-usdm-example-{}", std::process::id()));
    fs::create_dir(&directory)?;
    let references = read_reference_rows(&directory, instrument);
    let cleanup = fs::remove_dir_all(&directory);
    let mut rows = references?;
    cleanup?;
    let expected_references: Vec<Value> = serde_json::from_str(include_str!(
        "../../../../test-data/crypto-backtest/usdm-history-reference-rows.json"
    ))?;
    if rows != expected_references {
        return Err(
            "reopened historical reference rows differ from the expected projection".into(),
        );
    }
    let source_rows: [Value; 2] = serde_json::from_str(include_str!(
        "../../../../test-data/crypto-backtest/usdm-source-rows.json"
    ))?;
    let [_, row] = source_rows;
    {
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
        let actual = source_cut_row(
            row["raw"]
                .as_str()
                .ok_or("missing reference original")?
                .as_bytes(),
            None,
            &context,
        )?;
        if actual != row {
            return Err("funding original does not match the frozen pair".into());
        }
        rows.push(actual);
    }
    Ok(ReplaySample {
        replay: replay(source, bars)?,
        terminal_at,
        clocks: vec![FUNDING_BOUNDARY + 1_000_000_000],
        rows,
        reference_source: "BINANCE_USDM",
        data_version: DATA_VERSION,
        strategy_entry: LongRoundTrip::ENTRY_POINT,
    })
}

fn run_sample(
    sample: ReplaySample<'_>,
    runner: &ReplayRunner,
) -> Result<CompletedSession, Box<dyn Error>> {
    run_configured_sample(
        sample,
        runner,
        serde_json::from_str(SIMULATION_CONFIGURATION)?,
        |mut task| {
            if !matches!(task.run(|_, _| Ok(()))?, TradingRunState::Drained) {
                return Err("USD-M sample did not drain".into());
            }
            Ok(task.finish()?.0)
        },
    )
}

fn run_configured_sample<T>(
    sample: ReplaySample<'_>,
    runner: &ReplayRunner,
    mut config: Value,
    run: impl FnOnce(PerpetualBacktestTask<'_>) -> Result<T, Box<dyn Error>>,
) -> Result<T, Box<dyn Error>> {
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
    let registry = runner.registry;
    let entry = sample.strategy_entry;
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
        sample.replay.strategy_input(&calendar)?,
    )?;
    let strategy = registry.load(entry, definition)?;
    use onlyalpha_strategy::callback::CallbackStrategy;
    let revision = strategy.definition().fingerprint();

    let scope = Scope::decode(&json!({
        "engine":config["engine"], "runtime":config["runtime"], "account":config["account"],
        "gateway":config["gateway"], "generation":config["generation"], "runtime_kind":config["runtime_kind"],
    }))?;
    let cash = OnlyMoney::from_record(&json!({
        "schema_version":1,"amount":config["initial_cash"],"currency":config["currency"],
    }))?;
    let venue_config = json!({"matching":{"type":"NEXT_BAR_LINEAR_PERPETUAL"}});
    let venue = VirtualBroker::new(scope, &runner.kernel, cash, &venue_config)?;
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
    let rows = json!(sample.rows);
    terms["source_cut_sha256"] = json!(onlyalpha_broker::digest(&rows));
    terms["source_rows"] = rows;
    terms["source"] = json!(sample.reference_source);
    terms["data_version"] = json!(sample.data_version);
    terms["execution_source_binding"] = json!(onlyalpha_broker::digest(venue.source_binding()));
    let configuration = RunConfiguration::from_record(config)?;
    let binding = RunBinding::for_callback(
        &configuration,
        &runner.kernel,
        &PerpetualBacktestRequest::input_fingerprint(
            &sample.replay,
            sample.terminal_at,
            &sample.clocks,
        ),
        revision,
        revision,
        strategy.execution_fingerprint(),
    )?;
    let task = OnlyAlphaRuntime::new()?.backtest_perpetual(PerpetualBacktestRequest {
        replay: &sample.replay,
        calendar: &calendar,
        configuration: &configuration,
        binding: &binding,
        strategy: &strategy,
        factors: &factors,
        venue_config: &venue_config,
        terminal_at: sample.terminal_at,
        clock_steps: &sample.clocks,
    })?;
    run(task)
}

fn flat_at_end(result: &Value) -> bool {
    let account = &result["final_account"];
    let positions = &result["final_positions"];
    account["occupied_margin"] == "0.00000000"
        && account["reserved_margin"] == "0.00000000"
        && positions.as_array().map(Vec::len) == Some(1)
        && positions[0]["instrument"] == "BTCUSDT-PERP.BINANCE"
        && positions[0]["snapshot"]["quantity"] == "0"
}
