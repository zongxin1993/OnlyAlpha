//! The typed component boundary for the experimental BTCUSDT next-open model.
use onlyalpha_domain::{
    base::OnlyDomainModel,
    identifiers::OnlyClientOrderId,
    numeric::OnlyDecimal,
    time::{OnlyTimestamp, OnlyUtcDateTime},
    trading::OnlyPositionMode,
    value::{OnlyCurrency, OnlyMoney, OnlyPrice, OnlyQuantity},
};
use onlyalpha_json::{JsonError, JsonLimits};
use onlyalpha_market_crypto::{
    reference::raw_sha256,
    spot::{
        Error, SpotRuleSnapshot as NativeSnapshot, SpotSimulationConfig, SpotSimulationOrder,
        SpotSimulationPolicy,
    },
};
use onlyalpha_wasm_guest::{market::exports::onlyalpha::provider::market::*, market_fees::catalog};
use serde_json::{Value, json};
use std::{fmt::Display, str::FromStr};

mod records;

type Result<T> = std::result::Result<T, MarketError>;

pub(super) struct Rules {
    snapshot: NativeSnapshot,
    description: SpotRuleSnapshot,
}

impl GuestSpotRules for Rules {
    fn snapshot(&self) -> SpotRuleSnapshot {
        self.description.clone()
    }

    fn model_instrument(&self) -> Result<SpotInstrumentModel> {
        let model = self.snapshot.model_instrument().map_err(native_error)?;
        let spec = model.specification();
        Ok(SpotInstrumentModel {
            instrument: spec.instrument_id().to_string(),
            raw_symbol: spec.raw_symbol().value().into(),
            base_currency: records::currency(
                spec.base_currency()
                    .as_ref()
                    .ok_or_else(|| invalid("SPOT_MODEL_BASE_CURRENCY"))?,
            ),
            quote_currency: records::currency(spec.quote_currency()),
            tick: price_value(spec.tick_size()),
            step: quantity_value(spec.step_size()),
            minimum_quantity: spec.minimum_quantity().as_ref().map(quantity_value),
            maximum_quantity: spec.maximum_quantity().as_ref().map(quantity_value),
            minimum_notional: spec.minimum_notional().as_ref().map(records::money),
            maximum_notional: spec.maximum_notional().as_ref().map(records::money),
        })
    }
}

pub(super) fn load(evidence: SpotSymbolEvidence) -> Result<SpotRules> {
    const BYTE_LIMIT: usize = 8 * 1024 * 1024;
    let size = evidence.exchange_info.len();
    if size > BYTE_LIMIT || evidence.source_ref.len() > 256 {
        return Err(error(ErrorKind::ResourceLimit, "SPOT_RULE_EVIDENCE_LIMIT"));
    }
    if raw_sha256(&evidence.exchange_info) != evidence.original_sha256 {
        return Err(error(ErrorKind::Conflict, "SPOT_RULE_EVIDENCE_DIGEST"));
    }
    if !evidence
        .source_ref
        .ends_with(&format!("#{}", evidence.original_sha256))
    {
        return Err(error(ErrorKind::Conflict, "SPOT_RULE_SOURCE_DIGEST"));
    }
    let captured_at: OnlyUtcDateTime = canonical(&evidence.captured_at, "SPOT_RULE_CAPTURE_TIME")?;
    let limits = JsonLimits {
        max_input_bytes: BYTE_LIMIT,
        max_output_bytes: BYTE_LIMIT,
        max_depth: 64,
        max_nodes: size,
        max_object_members: size,
        max_errors: 1,
        max_number_bytes: size,
        max_abs_exponent: Some(4096),
    };
    let value =
        onlyalpha_json::parse_value(&evidence.exchange_info, &limits).map_err(|failure| {
            if matches!(failure, JsonError::ResourceLimit | JsonError::Unavailable) {
                error(ErrorKind::ResourceLimit, "SPOT_RULE_EVIDENCE_LIMIT")
            } else {
                invalid("SPOT_RULE_EVIDENCE_JSON")
            }
        })?;
    let symbols = value["symbols"]
        .as_array()
        .filter(|rows| rows.len() == 1)
        .ok_or_else(|| invalid("SPOT_RULE_EVIDENCE_SYMBOLS"))?;
    let symbol = &symbols[0];
    if symbol["baseCommissionPrecision"]
        .as_u64()
        .is_none_or(|digits| digits > 18)
    {
        return Err(invalid("SPOT_RULE_EVIDENCE_COMMISSION_PRECISION"));
    }
    let snapshot = NativeSnapshot::capture(
        symbol.clone(),
        OnlyTimestamp::from_datetime(captured_at),
        &evidence.source_ref,
    )
    .map_err(native_error)?;
    let record = snapshot.record();
    let description = SpotRuleSnapshot {
        captured_at: evidence.captured_at,
        source_ref: evidence.source_ref,
        symbol_json: onlyalpha_json::compact_bytes(symbol),
        symbol_sha256: records::text(&record["source_digest"])?,
        fingerprint: records::text(&record["fingerprint"])?,
    };
    Ok(SpotRules::new(Rules {
        snapshot,
        description,
    }))
}

pub(super) struct Simulation {
    policy: SpotSimulationPolicy,
    description: SpotModelBinding,
}

pub(super) fn bind(rules: SpotRulesBorrow<'_>, config: SpotModelConfig) -> Result<SpotSimulation> {
    let rules = rules.get::<Rules>();
    let fee_rate = canonical(&config.fee_rate, "SPOT_MODEL_FEE_RATE")?;
    let policy = SpotSimulationPolicy::from_model_config(
        rules.snapshot.clone(),
        SpotSimulationConfig {
            engine: config.engine,
            runtime: canonical(&config.runtime, "SPOT_MODEL_RUNTIME")?,
            gateway: config.gateway,
            account: canonical(&config.account, "SPOT_MODEL_ACCOUNT")?,
            generation: config.generation,
            currency: currency(&config.currency)?,
            cluster: canonical(&config.cluster, "SPOT_MODEL_CLUSTER")?,
            revision: config.revision,
            instrument: canonical(&config.instrument, "SPOT_MODEL_INSTRUMENT")?,
            price_precision: config.price_precision,
            quantity_precision: config.quantity_precision,
            multiplier: canonical(&config.multiplier, "SPOT_MODEL_MULTIPLIER")?,
            execution_fingerprint: config.execution_fingerprint,
        },
        &fee_rate,
    )
    .map_err(native_error)?;
    let record = policy.binding();
    let description = SpotModelBinding {
        execution_fingerprint: records::text(&record["configuration"])?,
        rules: rules.description.clone(),
        settlement_currency: records::currency_record(&record["settlement_currency"])?,
        catalog: catalog(&record["fee_catalog"])?,
        settlement: records::settlement(&record["settlement_policy"])?,
        fingerprint: raw_sha256(&onlyalpha_json::compact_bytes(&record)),
    };
    Ok(SpotSimulation::new(Simulation {
        policy,
        description,
    }))
}

impl GuestSpotSimulation for Simulation {
    fn binding(&self) -> SpotModelBinding {
        self.description.clone()
    }

    fn quote(
        &self,
        at_price: Price,
        size: Quantity,
        context: SimulationContext,
    ) -> Result<SimulationQuote> {
        let value = self
            .policy
            .analytical_entry_quote(
                &price(&at_price)?,
                &quantity(&size)?,
                &context_record(&context),
            )
            .map_err(native_error)?;
        records::quote(&value, at_price, size, context)
    }

    fn admit(
        &self,
        order: SpotOrder,
        reference: Price,
        context: SimulationContext,
    ) -> Result<SimulationAdmission> {
        let value = self
            .policy
            .admit_model_order(
                &model_order(order)?,
                &price(&reference)?,
                &context_record(&context),
            )
            .map_err(native_error)?;
        records::admission(&value, &self.description.rules.fingerprint)
    }

    fn fill(
        &self,
        order: SpotOrder,
        at_price: Price,
        size: Quantity,
        context: SimulationContext,
        trade_id: String,
    ) -> Result<SimulationFill> {
        let mut context = context_record(&context);
        context["trade"] = json!(trade_id);
        let value = self
            .policy
            .fill_model_order(
                &model_order(order)?,
                &price(&at_price)?,
                &quantity(&size)?,
                &context,
            )
            .map_err(native_error)?;
        let currency = currency(&self.description.settlement_currency)?;
        Ok(SimulationFill {
            assessment: records::native_assessment(&value["native_fee_assessment"])?,
            charges: target(&value["charge_target"], &currency)?,
            rebates: target(&value["rebate_target"], &currency)?,
            gross_notional: records::money_record(&value["gross_notional"])?,
            settlement: records::settlement(&value["settlement_policy"])?,
        })
    }
}

fn model_order(order: SpotOrder) -> Result<SpotSimulationOrder> {
    let _: OnlyClientOrderId = canonical(&order.client, "SPOT_MODEL_CLIENT")?;
    Ok(SpotSimulationOrder {
        order_id: canonical(&order.order, "SPOT_MODEL_ORDER")?,
        instrument: canonical(&order.instrument, "SPOT_MODEL_INSTRUMENT")?,
        runtime: canonical(&order.runtime, "SPOT_MODEL_RUNTIME")?,
        account: canonical(&order.account, "SPOT_MODEL_ACCOUNT")?,
        cluster: canonical(&order.cluster, "SPOT_MODEL_CLUSTER")?,
        side: parse(&order.side, "SPOT_MODEL_SIDE")?,
        position_mode: match order.mode {
            PositionMode::Netting => OnlyPositionMode::Netting,
            PositionMode::Hedging => OnlyPositionMode::Hedging,
        },
        position_side: parse(&order.position_side, "SPOT_MODEL_POSITION_SIDE")?,
        effect: parse(&order.effect, "SPOT_MODEL_POSITION_EFFECT")?,
        order_type: parse(&order.order_type, "SPOT_MODEL_ORDER_TYPE")?,
        limit_price: order.limit_price.as_ref().map(price).transpose()?,
        quantity: quantity(&order.quantity)?,
        filled: quantity(&order.filled)?,
        remaining: quantity(&order.remaining)?,
        fill_count: canonical(&order.fill_count, "SPOT_MODEL_FILL_COUNT")?,
        cumulative_price_quantity: decimal(&order.cumulative_price_quantity)?,
        installed_fee_binding: order
            .installed_fee_binding
            .map(records::read_binding)
            .transpose()?,
    })
}

fn context_record(context: &SimulationContext) -> Value {
    json!({
        "schema_version":1,
        "time":context.at_ns,
        "day_index":context.day_index,
        "trading_day":context.trading_day,
        "cause":context.cause,
    })
}

fn target(value: &Value, currency: &OnlyCurrency) -> Result<Money> {
    let amount = decimal(&records::text(value)?)?;
    let money =
        OnlyMoney::new(amount, currency.clone()).map_err(|_| invalid("SPOT_MODEL_FEE_TARGET"))?;
    Ok(records::money(&money))
}

fn parse<T: FromStr>(value: &str, code: &str) -> Result<T> {
    if value.len() > 512 {
        return Err(error(ErrorKind::ResourceLimit, code));
    }
    value.parse().map_err(|_| invalid(code))
}

fn canonical<T: FromStr + Display>(value: &str, code: &str) -> Result<T> {
    let parsed: T = parse(value, code)?;
    if parsed.to_string() != value {
        return Err(invalid(code));
    }
    Ok(parsed)
}

fn decimal(value: &str) -> Result<OnlyDecimal> {
    canonical(value, "SPOT_MODEL_DECIMAL")
}

fn currency(value: &Currency) -> Result<OnlyCurrency> {
    let parsed = OnlyCurrency::new(
        &value.code,
        value.precision,
        parse(&value.kind, "SPOT_MODEL_CURRENCY")?,
    )
    .map_err(|_| invalid("SPOT_MODEL_CURRENCY"))?;
    if parsed.code() != value.code {
        return Err(invalid("SPOT_MODEL_CURRENCY"));
    }
    Ok(parsed)
}

fn price(value: &Price) -> Result<OnlyPrice> {
    OnlyPrice::new(decimal(&value.0)?, value.1).map_err(|_| invalid("SPOT_MODEL_PRICE"))
}

fn quantity(value: &Quantity) -> Result<OnlyQuantity> {
    OnlyQuantity::new(decimal(&value.0)?, value.1).map_err(|_| invalid("SPOT_MODEL_QUANTITY"))
}

fn price_value(value: &OnlyPrice) -> Price {
    (value.value().to_string(), value.precision())
}

fn quantity_value(value: &OnlyQuantity) -> Quantity {
    (value.value().to_string(), value.precision())
}

fn invalid(code: &str) -> MarketError {
    error(ErrorKind::Invalid, code)
}

fn error(kind: ErrorKind, code: &str) -> MarketError {
    MarketError {
        kind,
        code: code.into(),
    }
}

fn native_error(failure: Error) -> MarketError {
    let kind = match failure.0.as_str() {
        "SPOT_SIMULATION_FEE_BINDING_CONFLICT" | "SPOT_SIMULATION_ALREADY_BOUND" => {
            ErrorKind::Conflict
        }
        "SPOT_SIMULATION_FEE_BINDING_REQUIRED" | "SPOT_SIMULATION_LOT_SIZE_UNAVAILABLE" => {
            ErrorKind::Unavailable
        }
        _ => ErrorKind::Invalid,
    };
    if (1..=96).contains(&failure.0.len())
        && failure
            .0
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
    {
        error(kind, &failure.0)
    } else {
        error(kind, "SPOT_MODEL_DOMAIN")
    }
}
