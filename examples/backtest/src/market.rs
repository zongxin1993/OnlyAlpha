//! The demonstration owns the installation, budget, calendar and observation identity.
use onlyalpha_domain::time::OnlyUtcDateTime;
use onlyalpha_runtime::trading::backtest::Error;
use onlyalpha_wasm_host::{
    ResourceBudget,
    market_provider::{MarketInstallation, wit},
    sha256_hex,
    spot_market::SpotMarket,
};

const PRODUCT: &str = "BINANCE_SPOT_EXPERIMENTAL_NEXT_OPEN";

pub(super) fn load(
    bytes: &[u8],
    artifact: &str,
    original: Vec<u8>,
    at: OnlyUtcDateTime,
) -> Result<SpotMarket, Error> {
    let original_sha256 = sha256_hex(&original);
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
            exchange_info: original,
            original_sha256,
            captured_at: at.to_string(),
            source_ref,
        },
        "binance-spot-example",
        "BINANCE",
    )
}
