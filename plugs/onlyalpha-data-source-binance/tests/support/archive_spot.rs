//! 2024 年 1 月官方月档，20 根预热后按 5/20 均线和下一开盘模拟成交。
use super::{ReplayRunner, moving_average_strategy::MovingAverageStrategy};
use onlyalpha_broker::Scope;
use onlyalpha_broker_virtual::NextOpenBroker;
use onlyalpha_data_source_binance::spot_archive::SpotMinuteArchive;
use onlyalpha_domain::{
    enums::OnlyCurrencyType,
    identifiers::{OnlyAccountId, OnlyClusterId, OnlyEngineId, OnlyIdentifier, OnlyRuntimeId},
    time::OnlyTimestamp,
    value::{OnlyCurrency, OnlyMoney, OnlyQuantity},
};
use onlyalpha_runtime::{
    OnlyAlphaRuntime, RunConfiguration,
    trading::{
        NamedFactorExpr,
        backtest::{
            BoundCallbackBacktest, CompletedCallbackBacktest, Error, SingleInstrumentReplay, Source,
        },
        callback::FrozenFactor,
    },
};
use onlyalpha_strategy::{
    callback::{InstrumentStrategy, StrategyParameter, StrategySchedule},
    definition::{FactorBinding, StrategyDefinition},
};
use onlyalpha_wasm_host::{
    ResourceBudget,
    market_provider::{MarketInstallation, wit},
    sha256_hex,
    spot_market::SpotMarket,
};

use std::{
    env, error, fs,
    path::{Path, PathBuf},
};
use wit_component::ComponentEncoder;

const PRODUCT: &str = "BINANCE_SPOT_EXPERIMENTAL_NEXT_OPEN";
const ARCHIVE_SHA256: &str = "acdcd5dee054732c93d60094c4be319447661dd5cc341fd206a6d9f87eb48c21";
const ARCHIVE_START_MS: i64 = 1_704_067_200_000;
const ARCHIVE_ROWS: usize = 44_640;
const MINUTE_MS: i64 = 60_000;
const SAMPLE_START_MS: i64 = ARCHIVE_START_MS + 20 * MINUTE_MS;
const SAMPLE_END_MS: i64 = ARCHIVE_START_MS + 120 * MINUTE_MS;

const RULES: &[u8] = include_bytes!(
    "../../../../test-data/crypto-backtest/binance-2026-12-01/spot/exchangeInfo.json"
);
const RULES_SHA256: &str = "d22cf8352b6abc05c3eb74a503ad785732968e4dc372cff379ca6c85b77ccbb8";
const CAPTURE_NS: i64 = 1_798_166_718_887_000_000;
const CORE_SHA256: &str = "277dfada80af900b07e88d492e687326b489e34c50cd237e4bb70d4deb60ac8a";
const COMPONENT_SHA256: &str = "cfedbbd9c01408d280376dd6710595ffcdb985eb8d9481422d7d51b444fec42b";

pub(super) fn check(directory: &Path, runner: &ReplayRunner) -> Result<(), Box<dyn error::Error>> {
    let mut csv = fs::read(directory.join("BTCUSDT-1m-2024-01.csv"))?;
    assert_eq!(sha256_hex(&csv), ARCHIVE_SHA256);
    assert_eq!(sha256_hex(RULES), RULES_SHA256);
    let dir =
        PathBuf::from(env::var_os("ONLYALPHA_WASM_CORE_DIR").ok_or("缺少市场组件 core 目录")?);
    let core = fs::read(dir.join("onlyalpha_market_crypto_component.wasm"))?;
    assert_eq!(sha256_hex(&core), CORE_SHA256);
    let component = ComponentEncoder::default()
        .module(&core)?
        .validate(true)
        .encode()?;
    assert_eq!(sha256_hex(&component), COMPONENT_SHA256);
    assert!(
        matches!(load(&component, &"0".repeat(64)), Err(error) if error.0.contains("WASM_ARTIFACT_SHA256_MISMATCH"))
    );

    let first = replay(&csv, &component, runner)?;
    let second = replay(&csv, &component, runner)?;
    assert_eq!(
        first.binding().fingerprint(),
        second.binding().fingerprint()
    );
    assert_eq!(
        first.execution_binding().fingerprint(),
        second.execution_binding().fingerprint()
    );
    assert_eq!(first.execution_facts(), second.execution_facts());
    assert_eq!(first.close_curve(), second.close_curve());
    assert_eq!(
        first.session().economic_result(),
        second.session().economic_result()
    );

    // 窗口之外的原文改变也必须拒绝，不能仅核查前 120 根。
    csv.push(b'\n');
    assert!(matches!(
        SpotMinuteArchive::open(
            csv.as_slice(),
            ARCHIVE_SHA256,
            ARCHIVE_START_MS,
            ARCHIVE_ROWS
        ),
        Err(onlyalpha_data_source_binance::wire::Error::Evidence)
    ));
    Ok(())
}

fn load(bytes: &[u8], artifact: &str) -> Result<SpotMarket, Error> {
    let original_sha256 = RULES_SHA256.to_owned();
    let at = OnlyTimestamp::from_unix_nanos(CAPTURE_NS.into())
        .to_datetime_exact()
        .unwrap();
    let source_ref =
        format!("binance.spot.market_data.live:/api/v3/exchangeInfo:BTCUSDT#{original_sha256}");
    SpotMarket::load(
        bytes,
        MarketInstallation {
            artifact_sha256: artifact.to_owned(),
            declaration: wit::Declaration {
                plugin_id: "onlyalpha-market-crypto".into(),
                implementation: "rust-component".into(),
                version: env!("CARGO_PKG_VERSION").into(),
                products: vec!["CRYPTO_SPOT".into(), "CRYPTO_USDM".into(), PRODUCT.into()],
            },
            component_handles: 16,
        },
        ResourceBudget {
            max_fuel_per_call: 50_000_000,
            ..ResourceBudget::default()
        },
        PRODUCT,
        &wit::SpotSymbolEvidence {
            exchange_info: RULES.to_vec(),
            original_sha256,
            captured_at: at.to_string(),
            source_ref,
        },
        "binance-spot-example",
        "BINANCE",
    )
}

fn replay(
    csv: &[u8],
    component: &[u8],
    runner: &ReplayRunner,
) -> Result<CompletedCallbackBacktest, Box<dyn error::Error>> {
    let artifact = &runner.kernel;
    // 创建虚拟券商配置，明确初始资金、下一开盘倍率和模拟费用。
    let cash = OnlyMoney::new(
        "10000".parse()?,
        OnlyCurrency::new("USDT", 8, OnlyCurrencyType::Crypto)?,
    )?;
    let fee_rate = "0.001".parse()?;
    let scope = Scope::backtest(
        &OnlyEngineId::new("monthly-spot-replay")?,
        &OnlyRuntimeId::new("btc-moving-average")?,
        &OnlyIdentifier::new("virtual")?,
        &OnlyAccountId::new("spot-usdt")?,
        artifact,
    )?;
    let broker = NextOpenBroker::new(scope, artifact, cash, "1".parse()?, "1".parse()?)?;

    let archive = SpotMinuteArchive::open(csv, ARCHIVE_SHA256, ARCHIVE_START_MS, ARCHIVE_ROWS)?;
    let market = load(component, COMPONENT_SHA256)?;
    let instrument = market.instrument();
    let calendar = market.calendar();
    let window = archive.bars(instrument, ARCHIVE_START_MS, SAMPLE_END_MS)?;
    let source = Source::new(
        window.id(),
        window.snapshot(),
        window.dataset_binding(),
        window.data_version(),
        0,
        window.bars().len() as u64,
    )?;
    let sample_start = OnlyTimestamp::from_unix_millis(SAMPLE_START_MS.into());
    let replay = SingleInstrumentReplay::new(source, window.into_bars(), &sample_start)?;
    assert_eq!(replay.panel().warmup(), 20);

    // 冻结双均线、目标持仓和输入语义，装载 Rust 策略。
    let factors = [
        frozen_factor("fast", "Mean($close, 5)")?,
        frozen_factor("slow", "Mean($close, 20)")?,
    ];
    let factor_bindings = factors
        .iter()
        .map(|factor| {
            (
                factor.expression.name().to_owned(),
                FactorBinding {
                    revision: factor.revision.clone(),
                    expression_sha256: factor.expression_sha256(),
                },
            )
        })
        .collect();
    let target = "0.01".parse()?;
    let registry = runner.registry;
    let entry = MovingAverageStrategy::ENTRY_POINT;
    let strategy_artifact = registry.artifact_manifest(entry)?;
    let definition = StrategyDefinition::new(
        StrategySchedule::InstrumentBarClose,
        sha256_hex(&strategy_artifact),
        factor_bindings,
        [("target_quantity".into(), StrategyParameter::Decimal(target))].into(),
        replay.strategy_input(calendar)?,
    )?;
    let cluster = OnlyClusterId::new("moving-average")?;
    let configuration = RunConfiguration::cash_backtest(
        broker.scope(),
        instrument,
        broker.initial_cash(),
        &cluster,
        broker.initial_cash(),
        &definition,
    )?;
    let strategy = registry.load(entry, definition)?;
    let baseline = OnlyQuantity::new(
        "0.01".parse()?,
        *instrument.specification().quantity_precision(),
    )?;
    let calendar = calendar.clone();
    let policy = market.bind(&configuration, &fee_rate)?;

    // 执行回测，读取经复演核验的账户和策略资金簇结果。
    let run = BoundCallbackBacktest::new(
        &replay,
        &broker,
        configuration,
        &calendar,
        &baseline,
        artifact,
        &strategy,
        &policy,
    )?;
    let runtime = OnlyAlphaRuntime::new()?;
    let mut task = runtime.backtest_callback(run.request(&factors)?, Box::new(policy))?;
    task.run(|_, _| Ok(()))?;
    let result = task.finish()?;
    let summary = result.summary()?;
    assert_eq!(summary.trade_count, 6);
    assert_eq!(summary.final_cash.amount().to_string(), "9999.16808620");
    assert_eq!(summary.cluster_equity.amount().to_string(), "9999.16808620");
    assert_eq!(summary.cluster_fees.amount().to_string(), "2.54891380");
    let first = result
        .execution_facts()
        .iter()
        .filter(|row| row["family"] == "OPEN")
        .filter_map(|row| row["body"]["venue_facts"].as_array())
        .flatten()
        .find(|fact| fact["kind"] == "TRADE")
        .ok_or("缺少首笔成交")?;
    assert_eq!(first["payload"]["fill"]["price"]["value"], "42459.31");
    assert_eq!(first["ts_event"], 1_704_068_460_000_000_000_i64);
    Ok(result)
}

fn frozen_factor(alias: &str, source: &str) -> Result<FrozenFactor, Error> {
    let expression = NamedFactorExpr::compile(alias, source)?;
    let revision = sha256_hex(expression.expr().canonical().as_bytes());
    Ok(FrozenFactor {
        revision,
        expression,
    })
}
