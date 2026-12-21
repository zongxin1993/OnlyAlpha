//! The issuer freezes model inputs. Only the original preparation can later
//! supply a RunConfiguration, account and exact strategy revision.
use onlyalpha_domain::{base::OnlyDomainModel, time::OnlyTimestamp};
use onlyalpha_json::{Value, json};
use onlyalpha_wasm_host::{
    HOST_RUNTIME_VERSION, ResourceBudget,
    market_provider::{MarketInstallation, wit},
    spot_market::SpotMarket,
};

use super::{ARTIFACT_LIMIT, Error, Result, hash, text};

const PRODUCT: &str = "BINANCE_SPOT_EXPERIMENTAL_NEXT_OPEN";
const PLUGIN: &str = "onlyalpha-market-crypto";
const WORLD: &str = "onlyalpha:provider/market-provider@1.0.0";
const HANDLES: usize = 16;

pub(super) struct ExecutionMarket {
    pub(super) artifact: Vec<u8>,
    pub(super) market: SpotMarket,
    pub(super) binding: Value,
    pub(super) simulation: Value,
}

impl ExecutionMarket {
    pub(super) fn load(
        installation: &Value,
        simulation: &Value,
        artifact: Vec<u8>,
        history: &Value,
        snapshot: &[u8],
    ) -> Result<Self> {
        if artifact.is_empty()
            || artifact.len() > ARTIFACT_LIMIT
            || history["plugin_id"] != PLUGIN
            || *simulation
                != json!({
                    "basis":"FROZEN_SIMULATION","reference_policy":"MODEL_NEXT_OPEN",
                    "initial_cash":"10000","currency":"USDT","positions":[],
                    "buy_multiplier":"1.0002","sell_multiplier":"0.9998",
                    "fee_rate":"0.001","fee_currency":"USDT"
                })
        {
            return Err(Error::RuleInstallation);
        }
        let artifact_sha256 = hash(&artifact);
        let declaration = wit::Declaration {
            plugin_id: PLUGIN.into(),
            implementation: "rust-component".into(),
            version: text(history, "plugin_version")?.into(),
            products: vec!["CRYPTO_SPOT".into(), "CRYPTO_USDM".into(), PRODUCT.into()],
        };
        let budget = ResourceBudget::from_record(&installation["budget"])
            .map_err(|_| Error::RuleInstallation)?;
        let approved = ResourceBudget {
            max_fuel_per_call: 50_000_000,
            ..ResourceBudget::default()
        };
        if budget != approved
            || artifact_sha256 == text(history, "artifact_sha256")?
            || *installation
                != json!({
                    "plugin_id":declaration.plugin_id,"plugin_version":declaration.version,
                    "implementation":declaration.implementation,"products":declaration.products,
                    "selected_product":PRODUCT,"world":WORLD,"artifact_sha256":artifact_sha256,
                    "host_runtime_version":HOST_RUNTIME_VERSION,"component_handles":HANDLES,
                    "budget":budget.to_record()
                })
        {
            return Err(Error::RuleInstallation);
        }
        let evidence = evidence(history, snapshot)?;
        let market = SpotMarket::load(
            &artifact,
            MarketInstallation {
                artifact_sha256,
                declaration,
                component_handles: HANDLES,
            },
            budget,
            PRODUCT,
            &evidence,
            "CRYPTO_UTC",
            "BINANCE",
        )
        .map_err(|_| Error::RuleInstallation)?;

        // The history world returns only a profile. Derive all execution
        // fields from the other world's actual resource and the shared input.
        let rules = market.snapshot();
        let spec = market.instrument().specification();
        let calendar = market.calendar().to_record();
        if history["instrument"] != spec.instrument_id().to_string()
            || spec
                .base_currency()
                .as_ref()
                .is_none_or(|base| base.code() != "BTC")
            || spec.quote_currency().code() != "USDT"
            || spec.settlement_currency() != spec.quote_currency()
            || rules["captured_at"]["unix_nanos"] != history["configuration"]["captured_at_ns"]
            || calendar != continuous_calendar()
        {
            return Err(Error::RuleInstallation);
        }
        let binding = json!({
            "installation":installation,"artifact_size":artifact.len(),
            "snapshot_sha256":evidence.original_sha256,"source_ref":evidence.source_ref,
            "captured_at_ns":rules["captured_at"]["unix_nanos"],
            "symbol_sha256":rules["source_digest"],"rules_fingerprint":rules["fingerprint"],
            "instrument":market.instrument().to_record(),"calendar":calendar,
            "period_minutes":history["period_minutes"],"from_ns":history["from_ns"],
            "until_ns":history["until_ns"]
        });
        Ok(Self {
            artifact,
            market,
            binding,
            simulation: simulation.clone(),
        })
    }
}

fn evidence(history: &Value, snapshot: &[u8]) -> Result<wit::SpotSymbolEvidence> {
    let config = &history["configuration"];
    let captured = config["captured_at_ns"]
        .as_i64()
        .ok_or(Error::RuleInstallation)?;
    if history["market"] != "CRYPTO_SPOT"
        || history["instrument"] != "BTCUSDT.BINANCE"
        || history["basis"] != "FROZEN_SIMULATION"
        || history["period_minutes"] != 1
        || *config
            != json!({
                "schema_version":1,"rule_version":history["rule_version"],"market":history["market"],
                "instrument":history["instrument"],"calendar":"UTC_CONTINUOUS","basis":history["basis"],
                "period_minutes":history["period_minutes"],"from_ns":history["from_ns"],
                "until_ns":history["until_ns"],"captured_at_ns":captured,
                "snapshot_sha256":history["snapshot_sha256"]
            })
    {
        return Err(Error::RuleInstallation);
    }
    let at = OnlyTimestamp::from_unix_nanos(captured.into())
        .to_datetime_exact()
        .map_err(|_| Error::RuleInstallation)?;
    let sha = text(history, "snapshot_sha256")?;
    Ok(wit::SpotSymbolEvidence {
        exchange_info: snapshot.to_owned(),
        original_sha256: sha.into(),
        source_ref: format!("exchangeInfo#{sha}"),
        captured_at: at.to_string(),
    })
}

fn continuous_calendar() -> Value {
    json!({
        "schema_version":1,"calendar_id":{"schema_version":1,"value":"CRYPTO_UTC"},
        "venue_id":{"schema_version":1,"value":"BINANCE"},"timezone":{"schema_version":1,"name":"UTC"},
        "sessions":[{"schema_version":1,"name":"continuous","opens_at":"00:00:00","closes_at":"00:00:00",
            "session_type":"CONTINUOUS","belongs_to_trading_day_offset":0,"allows_orders":true,"allows_market_data":true}],
        "holidays":[],"weekend_days":[],"session_profile_id":null,"special_schedules":[],
        "calendar_version":1,"effective_from":null,"effective_to":null
    })
}
