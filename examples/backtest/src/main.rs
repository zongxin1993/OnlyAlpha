mod market;
#[path = "../../strategy/moving_average_strategy.rs"]
mod moving_average_strategy;

use moving_average_strategy::MovingAverageStrategy;
use onlyalpha_broker::Scope;
use onlyalpha_broker_virtual::NextOpenBroker;
use onlyalpha_data_source_binance::spot_archive::SpotMinuteArchive;
use onlyalpha_domain::{
    enums::OnlyCurrencyType,
    identifiers::{OnlyAccountId, OnlyClusterId, OnlyEngineId, OnlyIdentifier, OnlyRuntimeId},
    time::{OnlyTimestamp, OnlyUtcDateTime},
    value::{OnlyCurrency, OnlyMoney, OnlyQuantity},
};
use onlyalpha_runtime::{
    OnlyAlphaRuntime, RunConfiguration,
    trading::{
        NamedFactorExpr,
        backtest::{BoundCallbackBacktest, Error, SingleInstrumentReplay, Source},
        callback::FrozenFactor,
    },
};
use onlyalpha_strategy::{
    callback::{
        InstrumentStrategy, NativeInstrumentEntry, NativeInstrumentRegistry, StrategyParameter,
        StrategySchedule,
    },
    definition::{FactorBinding, StrategyDefinition},
};
use onlyalpha_wasm_host::sha256_hex;
use std::{
    error,
    fs::{self, File},
    io::Read,
};

const ARCHIVE_SHA256: &str = "acdcd5dee054732c93d60094c4be319447661dd5cc341fd206a6d9f87eb48c21";
const ARCHIVE_START_MS: i64 = 1_704_067_200_000;
const ARCHIVE_ROWS: usize = 44_640;
const MINUTE_MS: i64 = 60_000;
const SAMPLE_START_MS: i64 = ARCHIVE_START_MS + 20 * MINUTE_MS;
const SAMPLE_END_MS: i64 = ARCHIVE_START_MS + 120 * MINUTE_MS;

fn main() -> Result<(), Box<dyn error::Error>> {
    let [csv, exchange_info, observed_at, market_artifact, market_sha]: [String; 5] =
        std::env::args().skip(1).collect::<Vec<_>>().try_into()
        .map_err(|_| "用法：onlyalpha-backtest-example <官方归档 CSV> <exchangeInfo JSON> <采集时间 UTC> <Crypto WASM 组件> <组件 SHA-256>")?;
    let observed_at: OnlyUtcDateTime = observed_at.parse()?;
    let artifact = sha256_hex(&fs::read(std::env::current_exe()?)?);

    // 1. 创建虚拟券商配置，明确初始资金、下一开盘倍率和模拟费用。
    let cash = OnlyMoney::new(
        "10000".parse()?,
        OnlyCurrency::new("USDT", 8, OnlyCurrencyType::Crypto)?,
    )?;
    let fee_rate = "0.001".parse()?;
    let scope = Scope::backtest(
        &OnlyEngineId::new("backtest-example")?,
        &OnlyRuntimeId::new("btc-moving-average")?,
        &OnlyIdentifier::new("virtual")?,
        &OnlyAccountId::new("example-usdt")?,
        &artifact,
    )?;
    let broker = NextOpenBroker::new(scope, &artifact, cash, "1".parse()?, "1".parse()?)?;

    // 2. 打开并验证 Binance 官方 BTCUSDT 一分钟行情归档。
    let archive = SpotMinuteArchive::open(
        File::open(csv)?,
        ARCHIVE_SHA256,
        ARCHIVE_START_MS,
        ARCHIVE_ROWS,
    )?;

    // 3. 装配 Crypto 现货规则和日历，以同一标的规格归一化行情。
    let mut rules = Vec::new();
    File::open(exchange_info)?
        .take(8 * 1024 * 1024 + 1)
        .read_to_end(&mut rules)?;
    let market =
        market::Market::load(&fs::read(market_artifact)?, &market_sha, rules, observed_at)?;
    let instrument = &market.instrument;
    let calendar = &market.calendar;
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

    // 4. 冻结双均线、目标持仓和输入语义，装载 Rust 策略。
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
    static STRATEGIES: [NativeInstrumentEntry; 1] =
        [NativeInstrumentEntry::of::<MovingAverageStrategy>()];
    let registry = NativeInstrumentRegistry::install(&artifact, &STRATEGIES)?;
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

    // 5. 执行回测，读取经复演核验的账户和策略资金簇结果。
    let run = BoundCallbackBacktest::new(
        &replay,
        &broker,
        configuration,
        &calendar,
        &baseline,
        &artifact,
        &strategy,
        &policy,
    )?;
    let runtime = OnlyAlphaRuntime::new()?;
    let mut task = runtime.backtest_callback(run.request(&factors)?, Box::new(policy))?;
    task.run(|_, _| Ok(()))?;
    let result = task.finish()?;
    let summary = result.summary()?;
    let sample_end = OnlyTimestamp::from_unix_millis(SAMPLE_END_MS.into());
    println!(
        "BTCUSDT 1m 样本开盘区间 [{}, {})，预热 {} 根",
        sample_start.to_datetime_exact()?,
        sample_end.to_datetime_exact()?,
        replay.panel().warmup()
    );
    println!(
        "MODEL_NEXT_OPEN，规则采集于 {}，模拟费率 {}",
        observed_at, fee_rate
    );
    println!(
        "初始资金 {} USDT，成交 {} 笔，期末现金 {} USDT",
        broker.initial_cash().amount(),
        summary.trade_count,
        summary.final_cash.amount()
    );
    println!(
        "策略资金簇 {}，期末权益 {} USDT，累计费用 {} USDT",
        summary.cluster.value(),
        summary.cluster_equity.amount(),
        summary.cluster_fees.amount()
    );
    println!("运行绑定 {}", result.binding().fingerprint());
    println!("执行绑定 {}", result.execution_binding().fingerprint());
    println!("Crypto WASM 工件 {market_sha}");
    if let Some(fill) = result
        .execution_facts()
        .iter()
        .filter(|row| row["family"] == "OPEN")
        .filter_map(|row| row["body"]["venue_facts"].as_array())
        .flatten()
        .find(|fact| fact["kind"] == "TRADE")
    {
        let price = fill["payload"]["fill"]["price"]["value"]
            .as_str()
            .ok_or("成交价格缺失")?;
        let time = &fill["ts_event"];
        println!("首笔成交 {price} USDT，时间 {time} ns");
    }
    Ok(())
}

fn frozen_factor(alias: &str, source: &str) -> Result<FrozenFactor, Error> {
    let expression = NamedFactorExpr::compile(alias, source)?;
    let revision = sha256_hex(expression.expr().canonical().as_bytes());
    Ok(FrozenFactor {
        revision,
        expression,
    })
}
