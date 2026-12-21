//! Explicit experimental Spot model inputs. No venue admission, I/O or mutable economics.
use bigdecimal::{BigDecimal, Zero};
#[cfg(not(target_arch = "wasm32"))]
use onlyalpha_domain::execution::OnlyOrderSnapshot;
use onlyalpha_domain::{
    base::OnlyDomainModel,
    calendar::OnlyTradingCalendar,
    enums::{OnlyCurrencyType, OnlyInstrumentType, OnlyOrderSide, OnlyOrderType},
    execution::OnlyOrderRequest,
    fee::{
        OnlyBrokerFeeContractIdentity, OnlyFeeAssessment, OnlyFeeAssessmentInput,
        OnlyFeeComponentIdentity, OnlyFeeScheduleIdentity, OnlyFeeSubject, OnlyFeeTargetComponent,
        OnlyLocalFeeFinality, OnlyMarketFeePackIdentity, OnlyOrderFeeApplicabilityScopeIdentity,
        OnlyOrderFeeApplicabilityScopeIdentityInput, OnlyOrderFeeEstimate,
        OnlyOrderFeeEstimateInput, OnlyOrderFeePolicyBinding, OnlyOrderFeePolicyBindingInput,
        OnlyOrderFundingPlan, OnlyOrderFundingPlanInput,
    },
    identifiers::{
        OnlyAccountId, OnlyClusterId, OnlyIdentifier, OnlyInstrumentId, OnlyOrderId, OnlyRuntimeId,
        OnlyTradeId,
    },
    instrument::OnlyInstrument,
    market_rules::OnlyStaticLimitRules,
    numeric::{OnlyDecimal, only_add, only_multiply, only_quantize},
    time::{OnlyTimestamp, OnlyTradingDay},
    trading::{OnlyPositionEffect, OnlyPositionMode, OnlyPositionSide},
    value::{OnlyCurrency, OnlyMoney, OnlyPrice, OnlyQuantity},
};
use onlyalpha_fee::{Binding, Catalog, digest};
use serde_json::{Value, json};
use std::{fmt, str::FromStr};

const PROFILE: &str = "BINANCE_SPOT_EXPERIMENTAL_NEXT_OPEN";
const MARKET: &str = "BINANCE_SPOT_MODEL";
const BROKER: &str = "BINANCE_SPOT_SIMULATION";
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error(pub String);
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Error {}
fn bad(code: &str) -> Error {
    Error(format!("SPOT_SIMULATION_{code}"))
}
fn boundary<T, E: fmt::Display>(result: Result<T, E>) -> Result<T, Error> {
    result.map_err(|e| Error(e.to_string()))
}
fn fields(v: &Value, keys: &[&str]) -> Result<(), Error> {
    if v.as_object()
        .is_none_or(|m| m.len() != keys.len() || keys.iter().any(|k| !m.contains_key(*k)))
    {
        return Err(bad("FIELDS"));
    }
    Ok(())
}
fn text(v: &Value) -> Result<&str, Error> {
    v.as_str()
        .filter(|s| !s.is_empty() && s.len() <= 256)
        .ok_or_else(|| bad("TEXT"))
}
fn sha(v: &Value) -> Result<&str, Error> {
    let s = text(v)?;
    if s.len() != 64
        || !s
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(bad("FINGERPRINT"));
    }
    Ok(s)
}
fn number(v: &Value) -> Result<BigDecimal, Error> {
    let s = text(v)?;
    if s.len() > 128 {
        return Err(bad("DECIMAL_BOUND"));
    }
    let n = BigDecimal::from_str(s).map_err(|_| bad("DECIMAL"))?;
    let (coefficient, scale) = n.as_bigint_and_exponent();
    if coefficient.to_string().len() > 128 || !(-18..=18).contains(&scale) || n < BigDecimal::zero()
    {
        return Err(bad("DECIMAL_BOUND"));
    }
    Ok(n)
}
fn precision(v: &Value) -> Result<u8, Error> {
    v.as_u64()
        .filter(|n| *n <= 18)
        .map(|n| n as u8)
        .ok_or_else(|| bad("PRECISION"))
}
fn boolean(v: &Value) -> Result<bool, Error> {
    v.as_bool().ok_or_else(|| bad("BOOLEAN"))
}
fn filter<'a>(raw: &'a Value, name: &str) -> Result<Option<&'a Value>, Error> {
    let mut values = raw["filters"]
        .as_array()
        .filter(|a| a.len() <= 64)
        .ok_or_else(|| bad("FILTERS"))?
        .iter()
        .filter(|f| f["filterType"] == name);
    let first = values.next();
    if values.next().is_some() {
        return Err(bad("DUPLICATE_FILTER"));
    }
    Ok(first)
}
fn money(value: &BigDecimal, currency: &OnlyCurrency) -> Result<OnlyMoney, Error> {
    let n: OnlyDecimal = boundary(value.to_plain_string().parse())?;
    let quantum: OnlyDecimal = boundary(format!("1E-{}", currency.precision()).parse())?;
    boundary(OnlyMoney::new(
        boundary(only_quantize(&n, &quantum))?,
        currency.clone(),
    ))
}
fn exact_money(value: &Value, currency: &OnlyCurrency) -> Result<OnlyMoney, Error> {
    let n = number(value)?;
    let m = money(&n, currency)?;
    if BigDecimal::from_str(&m.amount().to_string()).map_err(|_| bad("MONEY"))? != n {
        return Err(bad("MONEY_PRECISION"));
    }
    Ok(m)
}

/// 根据冻结的静态模型检查限价委托，并为零手续费现货模拟生成准入输入。
/// `rules` 必须由装配方冻结并绑定到 Run。该模型只证明模拟准入。
pub fn zero_fee_limit_replay_admission(
    rules: &OnlyStaticLimitRules,
    instrument: &OnlyInstrument,
    request: &OnlyOrderRequest,
    at: &OnlyTimestamp,
) -> Result<Value, Error> {
    let spec = instrument.specification();
    let base = spec
        .base_currency()
        .as_ref()
        .ok_or_else(|| bad("LIMIT_MODEL_INSTRUMENT"))?;
    if spec.instrument_type() != &OnlyInstrumentType::CryptoSpot
        || spec.instrument_id() != request.instrument_id()
        || spec.instrument_id() != rules.instrument_id()
        || spec.tick_size().value() != rules.price_tick()
        || spec.step_size().value() != rules.quantity_step()
        || spec.contract_multiplier().value() != rules.multiplier()
        || rules.multiplier() != &boundary("1".parse())?
        || request.order_type() != &OnlyOrderType::Limit
    {
        return Err(bad("LIMIT_MODEL_INSTRUMENT"));
    }
    let price = request
        .price()
        .as_ref()
        .ok_or_else(|| bad("LIMIT_MODEL_PRICE"))?;
    let quantity = request
        .quantity()
        .as_ref()
        .ok_or_else(|| bad("LIMIT_MODEL_QUANTITY"))?;
    if !boundary(spec.validates_price(price))?
        || !boundary(spec.validates_quantity(quantity))?
        || !boundary(rules.validates_at(price, quantity, boundary(at.to_datetime_exact())?))?
    {
        return Err(bad("LIMIT_MODEL_RULES"));
    }
    let principal = match request.side() {
        OnlyOrderSide::Buy => boundary(OnlyMoney::new(
            boundary(only_multiply(quantity.value(), price.value()))?,
            spec.quote_currency().clone(),
        ))?,
        OnlyOrderSide::Sell => boundary(OnlyMoney::new(quantity.value().clone(), base.clone()))?,
    };
    let request = request.to_record();
    let request_digest = digest(&request);
    let source_ref = format!(
        "SPOT-LIMIT-MODEL-{}",
        digest(&json!([
            rules.content_fingerprint(),
            request_digest,
            at.to_record(),
        ]))
    );
    Ok(json!({
        "schema_version":1,"request":request,"principal":principal.to_record(),"fee_budget":[],
        "market":{"schema_version":1,"verdict":"ACCEPT","source_ref":source_ref,
            "request_digest":request_digest},
    }))
}

/// Frozen original exchangeInfo occurrence. Current rules are not historical venue evidence.
#[derive(Clone, Debug)]
pub struct SpotRuleSnapshot {
    value: Value,
}
impl SpotRuleSnapshot {
    pub fn capture(
        raw_symbol: Value,
        captured_at: OnlyTimestamp,
        source_ref: &str,
    ) -> Result<Self, Error> {
        if raw_symbol.to_string().len() > 65536
            || source_ref.len() > 256
            || boundary(OnlyIdentifier::new(source_ref))?.value() != source_ref
            || captured_at
                .to_unix_nanos()
                .to_string()
                .parse::<u64>()
                .is_err()
        {
            return Err(bad("SNAPSHOT_BOUND"));
        }
        if raw_symbol["symbol"] != "BTCUSDT"
            || raw_symbol["baseAsset"] != "BTC"
            || raw_symbol["quoteAsset"] != "USDT"
            || raw_symbol["status"] != "TRADING"
            || raw_symbol["isSpotTradingAllowed"] != true
            || raw_symbol["orderTypes"]
                .as_array()
                .is_none_or(|a| !a.iter().any(|v| v == "MARKET"))
        {
            return Err(bad("SYMBOL_CAPABILITY"));
        }
        precision(&raw_symbol["baseAssetPrecision"])?;
        precision(&raw_symbol["quoteAssetPrecision"])?;
        precision(&raw_symbol["quoteCommissionPrecision"])?;
        let lot = filter(&raw_symbol, "LOT_SIZE")?.ok_or_else(|| bad("LOT_SIZE_REQUIRED"))?;
        for f in [Some(lot), filter(&raw_symbol, "MARKET_LOT_SIZE")?]
            .into_iter()
            .flatten()
        {
            let minimum = number(&f["minQty"])?;
            let maximum = number(&f["maxQty"])?;
            number(&f["stepSize"])?;
            if minimum > maximum {
                return Err(bad("QUANTITY_RANGE"));
            }
        }
        if number(&lot["stepSize"])?.is_zero() || number(&lot["maxQty"])?.is_zero() {
            return Err(bad("LOT_SIZE_UNAVAILABLE"));
        }
        let min = filter(&raw_symbol, "MIN_NOTIONAL")?;
        let range = filter(&raw_symbol, "NOTIONAL")?;
        if min.is_none() && range.is_none() {
            return Err(bad("NOTIONAL_REQUIRED"));
        }
        if let Some(f) = min {
            number(&f["minNotional"])?;
            boolean(&f["applyToMarket"])?;
        }
        if let Some(f) = range {
            if number(&f["minNotional"])? > number(&f["maxNotional"])? {
                return Err(bad("NOTIONAL_RANGE"));
            }
            boolean(&f["applyMinToMarket"])?;
            boolean(&f["applyMaxToMarket"])?;
        }
        for f in [min, range].into_iter().flatten() {
            if f["avgPriceMins"].as_u64().is_none_or(|n| n > 1440) {
                return Err(bad("NOTIONAL_REFERENCE"));
            }
        }
        let mut value = json!({"schema_version":1,"kind":"BINANCE_SPOT_RULE_SNAPSHOT","captured_at":captured_at.to_record(),"source_ref":source_ref,"source_digest":digest(&raw_symbol),"raw_symbol":raw_symbol});
        value["fingerprint"] = json!(digest(&value));
        Ok(Self { value })
    }
    /// A fresh simulation configuration from this capture, never a metadata/history update.
    pub fn model_instrument(&self) -> Result<OnlyInstrument, Error> {
        let raw = &self.value["raw_symbol"];
        let mut model = boundary(instrument(raw))?.to_record();
        let currency = |code: &Value, digits: &Value| -> Result<Value, Error> {
            let value = json!({"schema_version":1,"code":text(code)?,"precision":precision(digits)?,"currency_type":"CRYPTO"});
            Ok(boundary(OnlyCurrency::from_record(&value))?.to_record())
        };
        let quote = currency(&raw["quoteAsset"], &raw["quoteAssetPrecision"])?;
        model["quote_currency"] = quote.clone();
        model["settlement_currency"] = quote;
        model["base_currency"] = currency(&raw["baseAsset"], &raw["baseAssetPrecision"])?;
        boundary(OnlyInstrument::from_record(&model))
    }
    pub fn record(&self) -> Value {
        self.value.clone()
    }
    pub fn from_record(v: &Value) -> Result<Self, Error> {
        fields(
            v,
            &[
                "schema_version",
                "kind",
                "captured_at",
                "source_ref",
                "raw_symbol",
                "source_digest",
                "fingerprint",
            ],
        )?;
        let result = Self::capture(
            v["raw_symbol"].clone(),
            boundary(OnlyTimestamp::from_record(&v["captured_at"]))?,
            text(&v["source_ref"])?,
        )?;
        if result.value != *v {
            return Err(bad("SNAPSHOT_CONFLICT"));
        }
        Ok(result)
    }
    fn rule_reason(
        &self,
        quantity: &BigDecimal,
        reference: &BigDecimal,
    ) -> Result<Option<&'static str>, Error> {
        if quantity <= &BigDecimal::zero() || reference <= &BigDecimal::zero() {
            return Err(bad("POSITIVE_REQUIRED"));
        }
        let raw = &self.value["raw_symbol"];
        for name in ["LOT_SIZE", "MARKET_LOT_SIZE"] {
            if let Some(f) = filter(raw, name)? {
                let step = number(&f["stepSize"])?;
                if quantity < &number(&f["minQty"])?
                    || quantity > &number(&f["maxQty"])?
                    || (!step.is_zero() && !(quantity % &step).is_zero())
                {
                    return Ok(Some(if name == "LOT_SIZE" {
                        "LOT_SIZE"
                    } else {
                        "MARKET_LOT_SIZE"
                    }));
                }
            }
        }
        let notional = quantity * reference;
        if let Some(f) = filter(raw, "MIN_NOTIONAL")?
            && boolean(&f["applyToMarket"])?
            && notional < number(&f["minNotional"])?
        {
            return Ok(Some("MIN_NOTIONAL"));
        }
        if let Some(f) = filter(raw, "NOTIONAL")?
            && ((boolean(&f["applyMinToMarket"])? && notional < number(&f["minNotional"])?)
                || (boolean(&f["applyMaxToMarket"])? && notional > number(&f["maxNotional"])?))
        {
            return Ok(Some("NOTIONAL"));
        }
        Ok(None)
    }
}

/// Immutable explicit model configuration. Fee targets come from the canonical Fee Catalog.
#[derive(Clone)]
pub struct SpotSimulationPolicy {
    snapshot: SpotRuleSnapshot,
    config: SpotSimulationConfig,
    catalog: Catalog,
    binding: Value,
}

/// The single-instrument Backtest configuration consumed by the Spot model.
#[derive(Clone)]
pub struct SpotSimulationConfig {
    pub engine: String,
    pub runtime: OnlyRuntimeId,
    pub gateway: String,
    pub account: OnlyAccountId,
    pub generation: String,
    pub currency: OnlyCurrency,
    pub cluster: OnlyClusterId,
    pub revision: String,
    pub instrument: OnlyInstrumentId,
    pub price_precision: u8,
    pub quantity_precision: u8,
    pub multiplier: OnlyDecimal,
    pub execution_fingerprint: String,
}

/// The economic projection of an order supplied by the Backtest owner.
pub struct SpotSimulationOrder {
    pub order_id: OnlyOrderId,
    pub instrument: OnlyInstrumentId,
    pub runtime: OnlyRuntimeId,
    pub account: OnlyAccountId,
    pub cluster: OnlyClusterId,
    pub side: OnlyOrderSide,
    pub position_mode: OnlyPositionMode,
    pub position_side: OnlyPositionSide,
    pub effect: OnlyPositionEffect,
    pub order_type: OnlyOrderType,
    pub limit_price: Option<OnlyPrice>,
    pub quantity: OnlyQuantity,
    pub filled: OnlyQuantity,
    pub remaining: OnlyQuantity,
    pub fill_count: bigdecimal::num_bigint::BigInt,
    pub cumulative_price_quantity: OnlyDecimal,
    pub installed_fee_binding: Option<OnlyOrderFeePolicyBinding>,
}

impl SpotSimulationPolicy {
    #[cfg(not(target_arch = "wasm32"))]
    pub fn new(
        snapshot: SpotRuleSnapshot,
        execution: Value,
        fee_rate: &OnlyDecimal,
    ) -> Result<Self, Error> {
        let currency = boundary(OnlyCurrency::from_record(&execution["currency"]))?;
        if execution.to_string().len() > 65536
            || execution["runtime_kind"] != "BACKTEST"
            || execution["currency"] != currency.to_record()
            || execution["instruments"]
                .as_array()
                .is_none_or(|a| a.len() != 1)
            || execution["instruments"][0]["multiplier"] != "1"
            || execution["profiles"]
                .as_object()
                .is_none_or(|m| m.len() != 1)
        {
            return Err(bad("EXPERIMENTAL_PROFILE"));
        }
        let (cluster, profile) = execution["profiles"]
            .as_object()
            .and_then(|profiles| profiles.iter().next())
            .ok_or_else(|| bad("EXPERIMENTAL_PROFILE"))?;
        let instrument = &execution["instruments"][0];
        let config = SpotSimulationConfig {
            engine: text(&execution["engine"])?.into(),
            runtime: boundary(text(&execution["runtime"])?.parse())?,
            gateway: text(&execution["gateway"])?.into(),
            account: boundary(text(&execution["account"])?.parse())?,
            generation: sha(&execution["generation"])?.into(),
            currency,
            cluster: boundary(cluster.parse())?,
            revision: sha(&profile["revision"])?.into(),
            instrument: boundary(text(&instrument["id"])?.parse())?,
            price_precision: precision(&instrument["price_precision"])?,
            quantity_precision: precision(&instrument["quantity_precision"])?,
            multiplier: boundary(text(&instrument["multiplier"])?.parse())?,
            execution_fingerprint: digest(&execution),
        };
        if config.runtime.value() != execution["runtime"]
            || config.account.value() != execution["account"]
            || config.cluster.value() != cluster
            || config.instrument.to_string() != instrument["id"]
        {
            return Err(bad("EXPERIMENTAL_PROFILE"));
        }
        Self::from_model_config(snapshot, config, fee_rate)
    }

    pub fn from_model_config(
        snapshot: SpotRuleSnapshot,
        config: SpotSimulationConfig,
        fee_rate: &OnlyDecimal,
    ) -> Result<Self, Error> {
        let raw = &snapshot.value["raw_symbol"];
        let instrument = snapshot.model_instrument()?;
        let spec = instrument.specification();
        let currency = &config.currency;
        if currency.code() != "USDT"
            || currency.precision() != precision(&raw["quoteAssetPrecision"])?
            || currency.precision() != precision(&raw["quoteCommissionPrecision"])?
            || currency.currency_type() != OnlyCurrencyType::Crypto
            || config.instrument != *spec.instrument_id()
            || config.price_precision != *spec.price_precision()
            || config.quantity_precision != *spec.quantity_precision()
            || config.multiplier.to_string() != "1"
        {
            return Err(bad("EXPERIMENTAL_PROFILE"));
        }
        text(&json!(config.engine))?;
        text(&json!(config.gateway))?;
        sha(&json!(config.generation))?;
        sha(&json!(config.revision))?;
        sha(&json!(config.execution_fingerprint))?;
        let account = config.account.value();
        let rate = fee_rate
            .to_bounded_plain_string(19, 18)
            .filter(|_| !fee_rate.is_negative())
            .ok_or_else(|| bad("FEE_RATE"))?;
        if number(&json!(rate))? > BigDecimal::from(1) {
            return Err(bad("FEE_RATE"));
        }
        let quantum = format!("1E-{}", currency.precision());
        let rule = |zero: bool| json!({"id":if zero{"explicit-zero-broker"}else{"model-spot-commission"},"type":if zero{"BROKER_COMMISSION"}else{"EXCHANGE_FEE"},"authority":if zero{"BROKER"}else{"VENUE"},"direction":"CHARGE","scope":"FILL","resolution":"ORDER_FIXED","terms":if zero{json!([{"kind":"FIXED","amount":"0"}])}else{json!([{"kind":"RATE","basis":"NOTIONAL","amount":rate}])},"minimum":null,"maximum":null,"quantum":quantum,"rounding":"HALF_EVEN","pipeline":"BOUNDS_THEN_ROUND","side":null,"offset":null,"liquidity":null});
        let market_schedule = json!({
            "namespace":"MARKET","family":"spot-model-fee","from":1,"to":null,
            "scope":{"market":MARKET,"venue":"BINANCE","instrument_class":"CASH","currency":"USDT"},
            "rules":[rule(false)],
        });
        let schedule_version = digest(&market_schedule);
        let mut market_schedule = market_schedule;
        market_schedule["version"] = json!(schedule_version);
        let catalog = boundary(Catalog::new(json!({
            "schema_version":1,
            "market_pack":{"id":"BINANCE_SPOT_MODEL_FEE","version":digest(&market_schedule),"families":["spot-model-fee"]},
            "broker_contract":{"id":"BACKTEST_EXPLICIT_ZERO_BROKER","version":"1","broker":BROKER,"account":account,"families":["explicit-zero"]},
            "schedules":[market_schedule,{"namespace":"BROKER","family":"explicit-zero","version":"1","from":1,"to":null,"scope":{"broker":BROKER,"account":account,"currency":"USDT"},"rules":[rule(true)]}],
        })))?;
        let mut settlement = json!({"id":"BINANCE_SPOT_MODEL_CASH","asset_booked":0,"asset_trade_available":0,"cash_booked":0,"cash_trade_available":0,"cash_withdrawable":0,"legal_settled":0});
        settlement["version"] = json!(digest(&settlement));
        let binding = json!({"schema_version":1,"kind":PROFILE,"configuration":config.execution_fingerprint,"reference_policy":"MODEL_NEXT_OPEN","rules_snapshot":snapshot.record(),"rules_fingerprint":snapshot.value["fingerprint"],"settlement_currency":currency.to_record(),"fee_catalog":catalog.record(),"settlement_policy":settlement});
        Ok(Self {
            snapshot,
            config,
            catalog,
            binding,
        })
    }
    pub fn binding(&self) -> Value {
        self.binding.clone()
    }
    fn context(&self, v: &Value, fill: bool) -> Result<(u64, u64), Error> {
        let mut keys = vec![
            "schema_version",
            "time",
            "day_index",
            "trading_day",
            "cause",
        ];
        if fill {
            keys.push("trade");
        }
        fields(v, &keys)?;
        let time = v["time"].as_u64().ok_or_else(|| bad("TIME"))?;
        let day = v["day_index"]
            .as_u64()
            .filter(|n| *n > 0)
            .ok_or_else(|| bad("DAY"))?;
        if v["schema_version"] != 1 {
            return Err(bad("SCHEMA"));
        }
        sha(&v["cause"])?;
        let trading_day = boundary(OnlyTradingDay::from_record(
            &json!({"schema_version":1,"value":v["trading_day"]}),
        ))?;
        if trading_day.to_record()["value"] != v["trading_day"] {
            return Err(bad("DAY_CANONICAL"));
        }
        if fill {
            let id = boundary(OnlyTradeId::new(text(&v["trade"])?))?;
            if id.value() != text(&v["trade"])? {
                return Err(bad("TRADE_CANONICAL"));
            }
        }
        Ok((time, day))
    }
    #[cfg(not(target_arch = "wasm32"))]
    fn order(v: &Value) -> Result<SpotSimulationOrder, Error> {
        if v.to_string().len() > 65536 {
            return Err(bad("ORDER_BOUND"));
        }
        for key in ["quantity", "remaining_quantity", "filled_quantity"] {
            number(&v[key]["value"])?;
        }
        number(&v["cumulative_price_quantity"])?;
        let s = boundary(OnlyOrderSnapshot::from_record(v))?;
        if s.to_record() != *v {
            return Err(bad("ORDER_SCOPE_OR_SHAPE"));
        }
        let intent = s
            .execution_intent()
            .as_ref()
            .ok_or_else(|| bad("ORDER_SCOPE_OR_SHAPE"))?;
        Ok(SpotSimulationOrder {
            order_id: s.order_id().clone(),
            instrument: s.instrument_id().clone(),
            runtime: s.runtime_id().clone(),
            account: s.account_id().clone(),
            cluster: s.cluster_id().clone(),
            side: *s.side(),
            position_mode: intent.position_mode(),
            position_side: intent.position_side(),
            effect: intent.position_effect(),
            order_type: *s.order_type(),
            limit_price: s.price().clone(),
            quantity: s
                .quantity()
                .clone()
                .ok_or_else(|| bad("ORDER_SCOPE_OR_SHAPE"))?,
            filled: s.filled_quantity().clone(),
            remaining: s
                .remaining_quantity()
                .clone()
                .ok_or_else(|| bad("ORDER_SCOPE_OR_SHAPE"))?,
            fill_count: s.fill_count().clone(),
            cumulative_price_quantity: s.cumulative_price_quantity().clone(),
            installed_fee_binding: s.fee_policy_binding().clone(),
        })
    }
    fn validate_order(&self, order: &SpotSimulationOrder) -> Result<(), Error> {
        for quantity in [&order.quantity, &order.filled, &order.remaining] {
            number(&json!(quantity.value().to_string()))?;
        }
        number(&json!(order.cumulative_price_quantity.to_string()))?;
        let intended_effect = match order.side {
            OnlyOrderSide::Buy => OnlyPositionEffect::Open,
            OnlyOrderSide::Sell => OnlyPositionEffect::Close,
        };
        if self.config.runtime != order.runtime
            || self.config.account != order.account
            || self.config.instrument != order.instrument
            || self.config.cluster != order.cluster
            || order.order_type != OnlyOrderType::Market
            || order.limit_price.is_some()
            || order.quantity.precision() != self.config.quantity_precision
            || order.quantity.value().is_zero()
            || !order.fill_count.is_zero()
            || !order.filled.value().is_zero()
            || order.remaining != order.quantity
            || !order.cumulative_price_quantity.is_zero()
            || order.position_side != OnlyPositionSide::Long
            || order.position_mode != OnlyPositionMode::Netting
            || order.effect != intended_effect
        {
            return Err(bad("ORDER_SCOPE_OR_SHAPE"));
        }
        Ok(())
    }
    fn fee_subject(&self, side: OnlyOrderSide, effect: OnlyPositionEffect) -> Value {
        let config = &self.config;
        json!({"engine":config.engine,"runtime":config.runtime.value(),"account":config.account.value(),"broker":BROKER,"gateway":config.gateway,"generation":config.generation,"runtime_kind":"BACKTEST","cluster":config.cluster.value(),"revision":config.revision,"instrument":config.instrument.to_string(),"market":MARKET,"venue":"BINANCE","instrument_class":"CASH","currency":config.currency.to_record(),"side":side.as_str(),"offset":effect.as_str()})
    }
    fn fee_binding(&self, order: &SpotSimulationOrder, day: u64) -> Result<Binding, Error> {
        let mut subject = self.fee_subject(order.side, order.effect);
        subject["order"] = json!(order.order_id.value());
        boundary(self.catalog.bind(subject, day))
    }
    fn domain_binding(
        &self,
        order: &SpotSimulationOrder,
        at: OnlyTimestamp,
    ) -> Result<OnlyOrderFeePolicyBinding, Error> {
        let catalog = self.catalog.record();
        let market: Vec<_> = catalog["schedules"]
            .as_array()
            .expect("validated")
            .iter()
            .filter(|s| s["namespace"] == "MARKET")
            .cloned()
            .collect();
        let broker: Vec<_> = catalog["schedules"]
            .as_array()
            .expect("validated")
            .iter()
            .filter(|s| s["namespace"] == "BROKER")
            .cloned()
            .collect();
        let pack = boundary(OnlyMarketFeePackIdentity::from_record(
            &json!({"schema_version":1,"pack_id":catalog["market_pack"]["id"],"pack_version":catalog["market_pack"]["version"],"fingerprint":digest(&json!([catalog["market_pack"],market]))}),
        ))?;
        let contract = boundary(OnlyBrokerFeeContractIdentity::from_record(
            &json!({"schema_version":1,"contract_id":catalog["broker_contract"]["id"],"contract_version":catalog["broker_contract"]["version"],"broker_id":BROKER,"account_scope":{"schema_version":1,"scope_type":"EXACT_ACCOUNT","account_id":order.account.to_record()},"fingerprint":digest(&json!([catalog["broker_contract"],broker]))}),
        ))?;
        let applicability = boundary(OnlyOrderFeeApplicabilityScopeIdentity::create(
            OnlyOrderFeeApplicabilityScopeIdentityInput {
                market_product_id: PROFILE.into(),
                market: MARKET.into(),
                venue: "BINANCE".into(),
                instrument_class: "CASH".into(),
                broker_id: BROKER.into(),
                account_id: order.account.clone(),
                instrument_id: order.instrument.clone(),
                charge_currency: self.config.currency.clone(),
                fingerprint: String::new(),
            },
        ))?;
        let fixed = catalog["schedules"].as_array().expect("validated").iter().map(|s| boundary(OnlyFeeScheduleIdentity::from_record(&json!({"schema_version":1,"authority":s["namespace"],"schedule_id":s["family"],"version":s["version"],"fingerprint":digest(s)})))).collect::<Result<Vec<_>, _>>()?;
        boundary(OnlyOrderFeePolicyBinding::create(
            OnlyOrderFeePolicyBindingInput {
                runtime_id: order.runtime.clone(),
                account_id: order.account.clone(),
                cluster_id: order.cluster.clone(),
                order_id: order.order_id.clone(),
                instrument_id: order.instrument.clone(),
                market_product_id: PROFILE.into(),
                market_product_version: "1".into(),
                market_fee_pack: pack,
                broker_fee_contract: contract,
                applicability_scope: applicability,
                order_fixed_schedules: fixed,
                fill_effective_families: vec![],
                charge_currency: self.config.currency.clone(),
                bound_at: at,
                fingerprint: String::new(),
            },
        ))
    }
    fn basis(&self, quantity: &BigDecimal, notional: &BigDecimal) -> Value {
        json!({"notional":notional.normalized().to_plain_string(),"quantity":quantity.to_plain_string(),"contracts":null,"currency":self.config.currency.code()})
    }
    fn assessment(
        &self,
        native: &Value,
        binding: &OnlyOrderFeePolicyBinding,
        trade: Option<OnlyTradeId>,
    ) -> Result<OnlyFeeAssessment, Error> {
        let catalog = self.catalog.record();
        let mut charges: OnlyDecimal = boundary("0".parse())?;
        let mut rebates: OnlyDecimal = boundary("0".parse())?;
        let mut components = vec![];
        for c in native["components"]
            .as_array()
            .ok_or_else(|| bad("FEE_COMPONENTS"))?
        {
            let i = &c["identity"];
            let source = if i["namespace"] == "MARKET" {
                &catalog["market_pack"]["id"]
            } else {
                &catalog["broker_contract"]["id"]
            };
            let identity = boundary(OnlyFeeComponentIdentity::from_record(
                &json!({"schema_version":1,"fee_type":i["type"],"authority":i["authority"],"source_id":source,"schedule_id":i["family"],"schedule_version":i["version"],"schedule_fingerprint":i["schedule"],"rule_id":i["rule"],"rule_fingerprint":i["rule_fingerprint"],"calculation_scope":i["scope"],"resolution_policy":i["resolution"],"economic_direction":i["direction"]}),
            ))?;
            let raw = exact_money(&c["raw"], &self.config.currency)?;
            let target = exact_money(&c["target"], &self.config.currency)?;
            if i["direction"] == "CHARGE" {
                charges = boundary(only_add(&charges, target.amount()))?;
            } else {
                rebates = boundary(only_add(&rebates, target.amount()))?;
            }
            components.push(boundary(OnlyFeeTargetComponent::from_record(&json!({"schema_version":1,"identity":identity.to_record(),"raw_amount":raw.to_record(),"bounded_amount":raw.to_record(),"target_amount":target.to_record(),"local_finality":"MODEL_CONFIRMED"})))?);
        }
        let subject = boundary(OnlyFeeSubject::from_record(
            &json!({"schema_version":1,"runtime_id":binding.runtime_id().to_record(),"account_id":binding.account_id().to_record(),"cluster_id":binding.cluster_id().to_record(),"order_id":binding.order_id().to_record(),"instrument_id":binding.instrument_id().to_record()}),
        ))?;
        boundary(OnlyFeeAssessment::new(OnlyFeeAssessmentInput {
            assessment_id: format!("MODEL-FEE-{}", digest(native)),
            subject,
            trade_id: trade,
            components,
            total_charges: exact_money(&json!(charges.to_string()), &self.config.currency)?,
            total_rebates: exact_money(&json!(rebates.to_string()), &self.config.currency)?,
            policy_fingerprint: digest(&catalog),
            resolution_fingerprint: digest(native),
            local_finality: OnlyLocalFeeFinality::ModelConfirmed,
            binding: binding.clone(),
        }))
    }
    /// Pure same-policy entry cost analysis. This is neither venue admission nor an execution fact.
    pub fn analytical_entry_quote(
        &self,
        price: &OnlyPrice,
        quantity: &OnlyQuantity,
        context: &Value,
    ) -> Result<Value, Error> {
        let (time, day) = self.context(context, false)?;
        if quantity.precision() != self.config.quantity_precision {
            return Err(bad("QUANTITY_PRECISION"));
        }
        let q = number(&json!(quantity.value().to_string()))?;
        let p = number(&json!(price.value().to_string()))?;
        if let Some(reason) = self.snapshot.rule_reason(&q, &p)? {
            return Err(bad(reason));
        }
        let notional = &p * &q;
        let subject = self.fee_subject(OnlyOrderSide::Buy, OnlyPositionEffect::Open);
        let quote = boundary(self.catalog.quote_one_fill(
            subject,
            day,
            time,
            self.basis(&q, &notional),
            None,
        ))?;
        let record = quote.record();
        let charges = exact_money(&record["charges"], &self.config.currency)?;
        let rebates = exact_money(&record["rebates"], &self.config.currency)?;
        Ok(
            json!({"schema_version":1,"kind":"ANALYTICAL_ESTIMATE","reference_policy":"MODEL_NEXT_OPEN","venue_acceptance_proven":false,"policy_fingerprint":digest(&self.binding),"rules_fingerprint":self.binding["rules_fingerprint"],"execution_price":price.to_record(),"quantity":quantity.to_record(),"context":context,"gross_notional":money(&notional,&self.config.currency)?.to_record(),"charges":charges.to_record(),"rebates":rebates.to_record(),"fee_quote":record,"fee_quote_fingerprint":quote.fingerprint()}),
        )
    }
    #[cfg(not(target_arch = "wasm32"))]
    pub fn admission(
        &self,
        value: &Value,
        reference: &OnlyPrice,
        context: &Value,
    ) -> Result<Value, Error> {
        self.admit_model_order(&Self::order(value)?, reference, context)
    }
    pub fn admit_model_order(
        &self,
        order: &SpotSimulationOrder,
        reference: &OnlyPrice,
        context: &Value,
    ) -> Result<Value, Error> {
        let (time, day) = self.context(context, false)?;
        self.validate_order(order)?;
        if order.installed_fee_binding.is_some() {
            return Err(bad("ALREADY_BOUND"));
        }
        let price = number(&json!(reference.value().to_string()))?;
        let quantity = number(&json!(order.quantity.value().to_string()))?;
        let reason = self.snapshot.rule_reason(&quantity, &price)?;
        let notional = &price * &quantity;
        let provenance = json!({"schema_version":1,"kind":"MODEL_RULE_DECISION","verdict":if reason.is_none(){"MODEL_ACCEPT"}else{"MODEL_REJECT"},"reference_policy":"MODEL_NEXT_OPEN","venue_acceptance_proven":false,"rules_snapshot":self.snapshot.record(),"reference_price":reference.to_record(),"exact_notional":notional.to_plain_string(),"reason":reason,"time":time,"cause":context["cause"]});
        if let Some(reason) = reason {
            return Ok(
                json!({"schema_version":1,"accepted":false,"reason":reason,"market_provenance":provenance}),
            );
        }
        let native_binding = self.fee_binding(order, day)?;
        let basis = self.basis(&quantity, &notional);
        let estimate = boundary(self.catalog.estimate(
            &native_binding,
            day,
            basis.clone(),
            basis.clone(),
            1,
            Some(1),
        ))?;
        let native = boundary(self.catalog.assess(
            &native_binding,
            day,
            "estimate",
            time,
            basis.clone(),
            basis,
            None,
        ))?
        .record();
        let binding = self.domain_binding(order, OnlyTimestamp::from_unix_nanos(time.into()))?;
        let assessment = self.assessment(&native, &binding, None)?;
        let currency = &self.config.currency;
        let reservation = exact_money(&estimate["reservation_charge"], currency)?;
        let expected = exact_money(&estimate["expected"]["charges"], currency)?;
        let maximum = exact_money(&estimate["maximum"]["charges"], currency)?;
        if assessment.total_charges() != &reservation
            || assessment.total_charges() != &expected
            || assessment.total_charges() != &maximum
        {
            return Err(bad("FEE_ESTIMATE_RELATION"));
        }
        let domain_estimate = boundary(OnlyOrderFeeEstimate::new(OnlyOrderFeeEstimateInput {
            expected: assessment.clone(),
            maximum: assessment.clone(),
            reservation_charge: reservation.clone(),
            estimated_rebate: assessment.total_rebates().clone(),
            assumptions_fingerprint: text(&estimate["assumptions"])?.into(),
        }))?;
        let notional = money(&notional, currency)?;
        let principal = if order.side == OnlyOrderSide::Buy {
            notional.clone()
        } else {
            money(&BigDecimal::zero(), currency)?
        };
        let funding = boundary(OnlyOrderFundingPlan::new(OnlyOrderFundingPlanInput {
            order_id: order.order_id.clone(),
            principal_reservation: principal.clone(),
            fee_reservation: reservation.clone(),
            total_reservation: boundary(principal.checked_add(&reservation))?,
            binding_fingerprint: binding.fingerprint().clone(),
            estimate_fingerprint: domain_estimate.assumptions_fingerprint().clone(),
        }))?;
        Ok(
            json!({"schema_version":1,"accepted":true,"contract":{"binding":binding.to_record(),"estimate":domain_estimate.to_record(),"funding":funding.to_record()},"fee_budget":estimate["reservation_charge"],"notional":notional.to_record(),"settlement_policy":self.binding["settlement_policy"],"market_provenance":provenance,"native_fee_binding":native_binding.record(),"native_fee_estimate":estimate}),
        )
    }
    #[cfg(not(target_arch = "wasm32"))]
    pub fn fill(
        &self,
        value: &Value,
        price: &OnlyPrice,
        quantity: &OnlyQuantity,
        context: &Value,
    ) -> Result<Value, Error> {
        self.fill_model_order(&Self::order(value)?, price, quantity, context)
    }
    pub fn fill_model_order(
        &self,
        order: &SpotSimulationOrder,
        price: &OnlyPrice,
        quantity: &OnlyQuantity,
        context: &Value,
    ) -> Result<Value, Error> {
        let (time, day) = self.context(context, true)?;
        self.validate_order(order)?;
        if *quantity != order.quantity || quantity.value().is_zero() {
            return Err(bad("WHOLE_FILL_REQUIRED"));
        }
        let installed = order
            .installed_fee_binding
            .as_ref()
            .ok_or_else(|| bad("FEE_BINDING_REQUIRED"))?;
        let expected = self.domain_binding(order, installed.bound_at().clone())?;
        if expected != *installed {
            return Err(bad("FEE_BINDING_CONFLICT"));
        }
        let q = number(&json!(quantity.value().to_string()))?;
        let p = number(&json!(price.value().to_string()))?;
        if p.is_zero() {
            return Err(bad("FILL_PRICE"));
        }
        let notional = p * &q;
        let basis = self.basis(&q, &notional);
        let binding = self.fee_binding(order, day)?;
        let native = boundary(self.catalog.assess(
            &binding,
            day,
            text(&context["trade"])?,
            time,
            basis.clone(),
            basis,
            None,
        ))?
        .record();
        let assessment = self.assessment(
            &native,
            installed,
            Some(boundary(OnlyTradeId::new(text(&context["trade"])?))?),
        )?;
        Ok(
            json!({"schema_version":1,"charge_target":assessment.total_charges().amount().to_string(),"rebate_target":assessment.total_rebates().amount().to_string(),"gross_notional":money(&notional,&self.config.currency)?.to_record(),"settlement_policy":self.binding["settlement_policy"],"native_fee_assessment":native}),
        )
    }
}

pub use crate::instrument::{InstrumentError, instrument};

/// An explicit UTC continuous cash-market calendar with caller-supplied identity.
pub fn continuous_calendar(
    calendar_id: &str,
    venue_id: &str,
) -> Result<OnlyTradingCalendar, Error> {
    boundary(OnlyTradingCalendar::from_record(
        &json!({"schema_version":1,"calendar_id":{"schema_version":1,"value":calendar_id},"venue_id":{"schema_version":1,"value":venue_id},"timezone":{"schema_version":1,"name":"UTC"},"sessions":[{"schema_version":1,"name":"continuous","opens_at":"00:00:00","closes_at":"00:00:00","session_type":"CONTINUOUS","belongs_to_trading_day_offset":0,"allows_orders":true,"allows_market_data":true}],"holidays":[],"weekend_days":[],"session_profile_id":null,"special_schedules":[],"calendar_version":1,"effective_from":null,"effective_to":null}),
    ))
}

#[cfg(test)]
#[path = "tests/spot_quantity.rs"]
mod quantity_tests;
