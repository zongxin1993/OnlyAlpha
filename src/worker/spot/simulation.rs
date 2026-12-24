//! 固定的六根模拟分钟线。仅供映像探针与私有传输验证使用，不持有业务授权。
use super::{
    Error, MOVING_AVERAGE_ENTRY, PROBE_SHA256,
    calculation::{Result, Run, checked, factors},
    registry_for_executable, sha256_hex,
};
use onlyalpha_domain::{
    base::OnlyDomainModel,
    enums::{OnlyAdjustmentType, OnlySessionType},
    market::{OnlyBar, OnlyBarInput, OnlyBarSemantic, OnlyBarType, OnlyBarTypeInput},
    time::OnlyTimestamp,
    value::{OnlyPrice, OnlyQuantity},
};
use onlyalpha_json::{Value, encode_record, json};
use onlyalpha_runtime::trading::backtest::{SingleInstrumentReplay, Source};
use onlyalpha_strategy::{
    callback::{StrategyParameter, StrategySchedule},
    definition::{FactorBinding, StrategyDefinition},
};
use onlyalpha_wasm_host::{
    ResourceBudget,
    market_provider::{MarketInstallation, wit},
    spot_market::{SpotMarket, SpotPolicy},
};
const PRODUCT: &str = "BINANCE_SPOT_EXPERIMENTAL_NEXT_OPEN";
pub(super) const START: i64 = 1_736_207_640_000_000_000;
const BAR: i64 = 60_000_000_000;
pub(super) const LIMIT: usize = 4 * 1024 * 1024;
pub(super) fn minimum_notional() -> Value {
    json!({"filterType":"MIN_NOTIONAL","minNotional":"0.10","applyToMarket":true,"avgPriceMins":0})
}

fn market(bytes: &[u8], notional: Value) -> Result<SpotMarket> {
    let exchange_info = checked(encode_record(
        &json!({"symbols":[{
            "symbol":"BTCUSDT","status":"TRADING","isSpotTradingAllowed":true,
            "baseAsset":"BTC","baseAssetPrecision":8,"baseCommissionPrecision":8,
            "quoteAsset":"USDT","quoteAssetPrecision":8,"quoteCommissionPrecision":8,
            "orderTypes":["MARKET"],
            "filters":[
                {"filterType":"PRICE_FILTER","tickSize":"0.01"},
                {"filterType":"LOT_SIZE","minQty":"0.00001","maxQty":"10","stepSize":"0.00001"},
                notional
            ]
        }]}),
        4096,
    ))?;
    let original_sha256 = sha256_hex(&exchange_info);
    SpotMarket::load(
        bytes,
        MarketInstallation {
            artifact_sha256: PROBE_SHA256.into(),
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
            exchange_info,
            source_ref: format!("exchangeInfo#{original_sha256}"),
            original_sha256,
            captured_at: "2025-01-06T23:54:00Z".into(),
        },
        "CRYPTO_UTC",
        "BINANCE",
    )
    .map_err(|_| Error::RuleInstallation)
}

pub(super) fn simulated_run(
    bytes: &[u8],
    image_sha: &str,
    work_id: &str,
    target: &str,
    notional: Value,
) -> Result<(Run, SpotPolicy)> {
    simulated_prices(
        bytes,
        image_sha,
        work_id,
        target,
        notional,
        ["100.00", "100.00", "103.00", "100.00", "100.00", "100.00"],
    )
}

pub(super) fn simulated_prices(
    bytes: &[u8],
    image_sha: &str,
    work_id: &str,
    target: &str,
    notional: Value,
    prices: [&str; 6],
) -> Result<(Run, SpotPolicy)> {
    let market = market(bytes, notional)?;
    let bar_type = checked(OnlyBarType::new(OnlyBarTypeInput {
        instrument_id: market.instrument().specification().instrument_id().clone(),
        semantic: checked(OnlyBarSemantic::fixed_duration(1.into(), None))?,
    }))?;
    let clock = |i: i64| OnlyTimestamp::from_unix_nanos((START + i * BAR).into());
    let mut bars = Vec::new();
    for (i, price) in (0..).zip(prices) {
        let price = checked(OnlyPrice::new(checked(price.parse())?, 2))?;
        let bar_start = checked(clock(i).to_datetime_exact())?;
        let bar_end = checked(clock(i + 1).to_datetime_exact())?;
        bars.push(checked(OnlyBar::new(OnlyBarInput {
            bar_type: bar_type.clone(),
            open: price.clone(),
            high: price.clone(),
            low: price.clone(),
            close: price,
            volume: checked(OnlyQuantity::new(checked("1".parse())?, 5))?,
            quote_volume: None,
            turnover: None,
            trade_count: None,
            open_interest: None,
            bar_start,
            bar_end,
            ts_event: bar_end,
            ts_init: bar_end,
            is_closed: true,
            revision: 0.into(),
            adjustment_type: OnlyAdjustmentType::Raw,
            trading_day: bar_start.date(),
            session_type: OnlySessionType::Continuous,
        }))?);
    }
    let snapshot = sha256_hex(&checked(encode_record(
        &Value::Array(bars.iter().map(OnlyDomainModel::to_record).collect()),
        LIMIT,
    ))?);
    let source = checked(Source::new(
        &sha256_hex(b"spot-probe-clock"),
        &snapshot,
        &sha256_hex(b"spot-probe-dataset"),
        "simulated-v1",
        0,
        6,
    ))?;
    let replay = checked(SingleInstrumentReplay::new_for_window(
        source,
        bars,
        &clock(0),
        &clock(6),
    ))?;
    let mut input = json!({
        "runtime_work_id":work_id,"generation":sha256_hex(b"spot-probe-scope"),
        "factors":{
            "fast":{"revision":sha256_hex(b"spot-probe-fast"),"expression":"Mean($close, 2)"},
            "slow":{"revision":sha256_hex(b"spot-probe-slow"),"expression":"Mean($close, 3)"}
        }
    });
    let bindings = factors(&input["factors"])?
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
    let registry = checked(registry_for_executable(image_sha))?;
    let artifact = checked(registry.artifact_manifest(MOVING_AVERAGE_ENTRY))?;
    input["definition"] = checked(StrategyDefinition::new(
        StrategySchedule::InstrumentBarClose,
        sha256_hex(&artifact),
        bindings,
        [(
            "target_quantity".into(),
            StrategyParameter::Decimal(checked(target.parse())?),
        )]
        .into(),
        checked(replay.strategy_input(market.calendar()))?,
    ))?
    .to_record();
    let simulation = json!({
        "basis":"FROZEN_SIMULATION","reference_policy":"MODEL_NEXT_OPEN",
        "initial_cash":"10000","currency":"USDT","positions":[],
        "buy_multiplier":"1.0002","sell_multiplier":"0.9998",
        "fee_rate":"0.001","fee_currency":"USDT",
    });
    Run::assemble(&input, market, replay, &simulation, image_sha)
}
