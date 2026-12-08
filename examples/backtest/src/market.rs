//! App-owned adapter between the frozen Crypto component and the Backtest policy port.
use onlyalpha_domain::{
    base::OnlyDomainModel,
    calendar::OnlyTradingCalendar,
    execution::OnlyOrderSnapshot,
    instrument::{
        OnlyInstrument, OnlyInstrumentKind, OnlyInstrumentSpecification,
        OnlyInstrumentSpecificationInput,
    },
    numeric::OnlyDecimal,
    time::{OnlyTimestamp, OnlyUtcDateTime},
    value::{OnlyCurrency, OnlyMoney, OnlyPrice, OnlyQuantity},
};
use onlyalpha_fee::digest;
use onlyalpha_runtime::{
    RunConfiguration,
    trading::backtest::{Error, NextOpenPolicy},
};
use onlyalpha_wasm_host::{
    ResourceBudget, WasmPluginManager,
    market_provider::{MarketInstallation, SpotRules, SpotSimulation, wit},
    sha256_hex,
};
use serde_json::{Value, json};
use std::{cell::RefCell, fmt::Display};

mod fee;

type Result<T> = std::result::Result<T, Error>;
const PRODUCT: &str = "BINANCE_SPOT_EXPERIMENTAL_NEXT_OPEN";
const MARKET_FUEL_PER_CALL: u64 = 50_000_000;

pub(super) struct Market {
    _manager: WasmPluginManager,
    rules: SpotRules,
    artifact: String,
    pub(super) instrument: OnlyInstrument,
    pub(super) calendar: OnlyTradingCalendar,
}

impl Market {
    pub(super) fn load(
        bytes: &[u8],
        artifact: &str,
        original: Vec<u8>,
        at: OnlyUtcDateTime,
    ) -> Result<Self> {
        let budget = ResourceBudget {
            max_fuel_per_call: MARKET_FUEL_PER_CALL,
            ..ResourceBudget::default()
        };
        let manager = checked(WasmPluginManager::new(budget))?;
        let mut session = checked(manager.load_market_provider(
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
            None,
        ))?;
        let calendar = calendar_record(checked(
            session.continuous_calendar("binance-spot-example", "BINANCE"),
        )?)?;
        let original_sha256 = sha256_hex(&original);
        let source_ref =
            format!("binance.spot.market_data.live:/api/v3/exchangeInfo:BTCUSDT#{original_sha256}");
        let mut rules = checked(session.spot_rules(&wit::SpotSymbolEvidence {
            exchange_info: original,
            original_sha256,
            captured_at: at.to_string(),
            source_ref,
        }))?;
        let instrument = instrument(checked(rules.model_instrument())?)?;
        Ok(Self {
            _manager: manager,
            rules,
            artifact: artifact.into(),
            instrument,
            calendar,
        })
    }

    pub(super) fn bind(
        self,
        configuration: &RunConfiguration,
        fee_rate: &OnlyDecimal,
    ) -> Result<Policy> {
        let execution = configuration.record();
        let profiles = execution["profiles"]
            .as_object()
            .ok_or_else(|| err("SPOT_PROFILE"))?;
        if profiles.len() != 1 {
            return Err(err("SPOT_PROFILE"));
        }
        let (cluster, profile) = profiles.iter().next().ok_or_else(|| err("SPOT_PROFILE"))?;
        let spec = self.instrument.specification();
        let mut rules = self.rules;
        let snapshot = checked(rules.snapshot())?;
        let mut simulation = checked(rules.bind(&wit::SpotModelConfig {
            engine: text(&execution["engine"])?.into(),
            runtime: text(&execution["runtime"])?.into(),
            gateway: text(&execution["gateway"])?.into(),
            account: text(&execution["account"])?.into(),
            generation: text(&execution["generation"])?.into(),
            currency: currency_value(spec.settlement_currency()),
            cluster: cluster.clone(),
            revision: text(&profile["revision"])?.into(),
            instrument: spec.instrument_id().to_string(),
            price_precision: *spec.price_precision(),
            quantity_precision: *spec.quantity_precision(),
            multiplier: spec.contract_multiplier().value().to_string(),
            fee_rate: fee_rate.to_string(),
            execution_fingerprint: configuration.fingerprint().into(),
        }))?;
        let binding = checked(simulation.binding())?;
        if binding.execution_fingerprint != configuration.fingerprint()
            || binding.rules != snapshot
            || binding.settlement_currency != currency_value(spec.settlement_currency())
        {
            return Err(err("SPOT_COMPONENT_BINDING"));
        }
        let snapshot = snapshot_record(&snapshot)?;
        let catalog = fee::catalog_record(&binding.catalog)?;
        let mut record = json!({
            "schema_version": 1, "kind": PRODUCT, "reference_policy": "MODEL_NEXT_OPEN",
            "configuration": binding.execution_fingerprint, "rules_snapshot": snapshot,
            "rules_fingerprint": binding.rules.fingerprint,
            "settlement_currency": config_currency(&binding.settlement_currency)?,
            "fee_catalog": catalog, "settlement_policy": settlement(&binding.settlement),
        });
        if digest(&record) != binding.fingerprint {
            return Err(err("SPOT_COMPONENT_BINDING_DIGEST"));
        }
        record["market_artifact_sha256"] = json!(self.artifact);
        record["market_fuel_per_call"] = json!(MARKET_FUEL_PER_CALL);
        Ok(Policy {
            simulation: RefCell::new(simulation),
            _manager: self._manager,
            guest_fingerprint: binding.fingerprint,
            binding: record,
        })
    }
}

pub(super) struct Policy {
    simulation: RefCell<SpotSimulation>,
    _manager: WasmPluginManager,
    guest_fingerprint: String,
    binding: Value,
}

impl NextOpenPolicy for Policy {
    fn binding(&self) -> Value {
        self.binding.clone()
    }

    fn analytical_entry_quote(
        &self,
        price: &OnlyPrice,
        size: &OnlyQuantity,
        ctx: &Value,
    ) -> Result<Value> {
        let context = context(ctx)?;
        let raw_price = price_value(price);
        let raw_size = quantity_value(size);
        let quote = checked(
            self.simulation
                .borrow_mut()
                .quote(&raw_price, &raw_size, &context),
        )?;
        let fee_quote = fee::quote_record(&quote.quote)?;
        if quote.context != context
            || quote.execution_price != raw_price
            || quote.size != raw_size
            || quote.policy_fingerprint != self.guest_fingerprint
            || self.binding["rules_fingerprint"] != quote.rules_fingerprint
            || digest(&fee_quote) != quote.fee_quote_fingerprint
        {
            return Err(err("SPOT_COMPONENT_QUOTE"));
        }
        Ok(json!({
            "schema_version":1,"kind":"ANALYTICAL_ESTIMATE","reference_policy":"MODEL_NEXT_OPEN",
            "venue_acceptance_proven":false,"policy_fingerprint":digest(&self.binding),
            "rules_fingerprint":quote.rules_fingerprint,"execution_price":price.to_record(),
            "quantity":size.to_record(),"context":ctx,"gross_notional":money(&quote.notional)?,
            "charges":money(&quote.charges)?,"rebates":money(&quote.rebates)?,
            "fee_quote":fee_quote,"fee_quote_fingerprint":quote.fee_quote_fingerprint,
        }))
    }

    fn admission(&self, order: &Value, reference: &OnlyPrice, ctx: &Value) -> Result<Value> {
        let context = context(ctx)?;
        let reference = price_value(reference);
        let admission = checked(self.simulation.borrow_mut().admit(
            &order_value(order)?,
            &reference,
            &context,
        ))?;
        let (provenance, reason) = match &admission {
            wit::SimulationAdmission::Accepted(value) => (&value.provenance, None),
            wit::SimulationAdmission::Rejected(value) => {
                (&value.provenance, Some(value.code.as_str()))
            }
        };
        if provenance.reference != reference
            || provenance.at_ns != context.at_ns
            || provenance.cause != context.cause
            || self.binding["rules_fingerprint"] != provenance.rules_fingerprint
        {
            return Err(err("SPOT_COMPONENT_ADMISSION_PROVENANCE"));
        }
        let (price, precision) = reference;
        let market = json!({
            "schema_version":1,"kind":"MODEL_RULE_DECISION",
            "verdict":if reason.is_some() { "MODEL_REJECT" } else { "MODEL_ACCEPT" },
            "reference_policy":"MODEL_NEXT_OPEN","venue_acceptance_proven":false,
            "rules_snapshot":self.binding["rules_snapshot"],
            "reference_price":checked(OnlyPrice::new(checked(price.parse())?, precision))?.to_record(),
            "exact_notional":provenance.exact_notional,"reason":reason,
            "time":provenance.at_ns,"cause":provenance.cause,
        });
        match admission {
            wit::SimulationAdmission::Rejected(value) => Ok(json!({
                "schema_version":1,"accepted":false,"reason":value.code,"market_provenance":market,
            })),
            wit::SimulationAdmission::Accepted(value) => {
                let contract = json!({
                    "binding":fee::binding_record(&value.binding)?,
                    "estimate":fee::estimate_record(&value.estimate)?,
                    "funding":fee::funding_record(&value.funding)?,
                });
                Ok(json!({
                    "schema_version":1,"accepted":true,"contract":contract,
                    "fee_budget":value.fee_budget,"notional":money(&value.gross_notional)?,
                    "settlement_policy":settlement(&value.settlement),"market_provenance":market,
                    "native_fee_binding":fee::native_binding_record(&value.native_binding)?,
                    "native_fee_estimate":fee::native_estimate_record(&value.native_estimate),
                }))
            }
        }
    }

    fn fill(
        &self,
        order: &Value,
        price: &OnlyPrice,
        size: &OnlyQuantity,
        ctx: &Value,
    ) -> Result<Value> {
        let fill = checked(self.simulation.borrow_mut().fill(
            &order_value(order)?,
            &price_value(price),
            &quantity_value(size),
            &context(ctx)?,
            text(&ctx["trade"])?,
        ))?;
        Ok(json!({
            "schema_version":1,"charge_target":money(&fill.charges)?["amount"],
            "rebate_target":money(&fill.rebates)?["amount"],
            "gross_notional":money(&fill.gross_notional)?,
            "settlement_policy":settlement(&fill.settlement),
            "native_fee_assessment":fee::native_assessment_record(&fill.assessment)?,
        }))
    }
}

fn snapshot_record(snapshot: &wit::SpotRuleSnapshot) -> Result<Value> {
    if sha256_hex(&snapshot.symbol_json) != snapshot.symbol_sha256 {
        return Err(err("SPOT_COMPONENT_SYMBOL_DIGEST"));
    }
    let at = OnlyTimestamp::from_datetime(checked(snapshot.captured_at.parse())?);
    let symbol: Value = checked(serde_json::from_slice(&snapshot.symbol_json))?;
    let mut record = json!({
        "schema_version":1, "kind":"BINANCE_SPOT_RULE_SNAPSHOT","captured_at":at.to_record(),
        "source_ref":snapshot.source_ref,"source_digest":snapshot.symbol_sha256,"raw_symbol":symbol,
    });
    if digest(&record) != snapshot.fingerprint {
        return Err(err("SPOT_COMPONENT_RULE_DIGEST"));
    }
    record["fingerprint"] = json!(snapshot.fingerprint);
    Ok(record)
}

fn calendar_record(value: wit::Calendar) -> Result<OnlyTradingCalendar> {
    let sessions: Vec<_> = value.sessions.iter().map(session_record).collect();
    let special: Vec<_> = value.special.iter().map(|day| {
        let sessions: Vec<_> = day.sessions.iter().map(session_record).collect();
        json!({"schema_version":1,"trading_day":id(&day.day),"is_closed":day.closed,"sessions":sessions})
    }).collect();
    let holidays: Vec<_> = value.holidays.iter().map(|day| id(day)).collect();
    checked(OnlyTradingCalendar::from_record(&json!({
        "schema_version":1,"calendar_id":id(&value.id),"venue_id":id(&value.venue),
        "timezone":{"schema_version":1,"name":value.timezone},"sessions":sessions,
        "holidays":holidays,"weekend_days":value.weekend,"session_profile_id":value.profile.as_deref().map(id),
        "special_schedules":special,"calendar_version":checked(value.version.parse::<u64>())?,
        "effective_from":value.effective_from.as_deref().map(id),"effective_to":value.effective_to.as_deref().map(id),
    })))
}

fn session_record(value: &wit::Session) -> Value {
    json!({
        "schema_version":1,"name":value.name,"opens_at":value.opens_at,"closes_at":value.closes_at,
        "session_type":value.kind,"belongs_to_trading_day_offset":value.trading_day_offset,
        "allows_orders":value.orders,"allows_market_data":value.market_data,
    })
}

fn instrument(value: wit::SpotInstrumentModel) -> Result<OnlyInstrument> {
    let quote = currency(&value.quote_currency)?;
    let spec = checked(OnlyInstrumentSpecification::new(
        OnlyInstrumentSpecificationInput {
            instrument_id: checked(value.instrument.parse())?,
            raw_symbol: checked(value.raw_symbol.parse())?,
            asset_class: checked("CRYPTOCURRENCY".parse())?,
            instrument_type: checked("CRYPTO_SPOT".parse())?,
            market_type: checked("CASH".parse())?,
            quote_currency: quote.clone(),
            settlement_currency: quote,
            base_currency: Some(currency(&value.base_currency)?),
            margin_currency: None,
            price_precision: value.tick.1,
            quantity_precision: value.step.1,
            tick_size: checked(OnlyPrice::new(checked(value.tick.0.parse())?, value.tick.1))?,
            step_size: quantity(&value.step)?,
            contract_multiplier: checked(onlyalpha_domain::value::OnlyMultiplier::new(
                checked("1".parse())?,
                0,
            ))?,
            minimum_quantity: value.minimum_quantity.as_ref().map(quantity).transpose()?,
            maximum_quantity: value.maximum_quantity.as_ref().map(quantity).transpose()?,
            minimum_notional: value
                .minimum_notional
                .as_ref()
                .map(money_value)
                .transpose()?,
            maximum_notional: value
                .maximum_notional
                .as_ref()
                .map(money_value)
                .transpose()?,
            minimum_price: None,
            maximum_price: None,
            lot_size: None,
            instrument_version: 1.into(),
            activation_time: None,
            effective_from: None,
            effective_to: None,
            timezone: "UTC".into(),
            trading_calendar_id: None,
            session_profile_id: None,
            status: checked("ACTIVE".parse())?,
        },
    ))?;
    checked(OnlyInstrument::new(spec, OnlyInstrumentKind::CryptoSpot))
}

fn order_value(value: &Value) -> Result<wit::SpotOrder> {
    let order = checked(OnlyOrderSnapshot::from_record(value))?;
    let intent = order
        .execution_intent()
        .as_ref()
        .ok_or_else(|| err("SPOT_ORDER_INTENT"))?;
    if order.to_record() != *value {
        return Err(err("SPOT_ORDER_RECORD"));
    }
    let mode = match intent.position_mode().as_str() {
        "NETTING" => wit::PositionMode::Netting,
        "HEDGING" => wit::PositionMode::Hedging,
        _ => return Err(err("SPOT_POSITION_MODE")),
    };
    Ok(wit::SpotOrder {
        order: order.order_id().value().into(),
        client: order.client_order_id().value().into(),
        instrument: order.instrument_id().to_string(),
        runtime: order.runtime_id().value().into(),
        account: order.account_id().value().into(),
        cluster: order.cluster_id().value().into(),
        side: order.side().as_str().into(),
        mode,
        position_side: intent.position_side().as_str().into(),
        effect: intent.position_effect().as_str().into(),
        order_type: order.order_type().as_str().into(),
        limit_price: order.price().as_ref().map(price_value),
        quantity: quantity_value(
            order
                .quantity()
                .as_ref()
                .ok_or_else(|| err("SPOT_ORDER_QUANTITY"))?,
        ),
        filled: quantity_value(order.filled_quantity()),
        remaining: quantity_value(
            order
                .remaining_quantity()
                .as_ref()
                .ok_or_else(|| err("SPOT_ORDER_QUANTITY"))?,
        ),
        fill_count: order.fill_count().to_string(),
        cumulative_price_quantity: order.cumulative_price_quantity().to_string(),
        installed_fee_binding: order
            .fee_policy_binding()
            .as_ref()
            .map(|binding| fee::binding_value(&binding.to_record()))
            .transpose()?,
    })
}

fn context(value: &Value) -> Result<wit::SimulationContext> {
    Ok(wit::SimulationContext {
        at_ns: integer(&value["time"])?,
        day_index: integer(&value["day_index"])?,
        trading_day: text(&value["trading_day"])?.into(),
        cause: text(&value["cause"])?.into(),
    })
}

fn settlement(value: &wit::SettlementPolicy) -> Value {
    json!({
        "id":value.id,"version":value.version,"asset_booked":value.asset_booked,
        "asset_trade_available":value.asset_trade_available,"cash_booked":value.cash_booked,
        "cash_trade_available":value.cash_trade_available,"cash_withdrawable":value.cash_withdrawable,
        "legal_settled":value.legal_settled,
    })
}

fn price_value(value: &OnlyPrice) -> wit::Price {
    (value.value().to_string(), value.precision())
}
fn quantity_value(value: &OnlyQuantity) -> wit::Quantity {
    (value.value().to_string(), value.precision())
}
fn quantity(value: &wit::Quantity) -> Result<OnlyQuantity> {
    checked(OnlyQuantity::new(checked(value.0.parse())?, value.1))
}
fn currency(value: &wit::Currency) -> Result<OnlyCurrency> {
    checked(OnlyCurrency::new(
        &value.code,
        value.precision,
        checked(value.kind.parse())?,
    ))
}
fn currency_value(value: &OnlyCurrency) -> wit::Currency {
    wit::Currency {
        code: value.code().into(),
        precision: value.precision(),
        kind: value.currency_type().as_str().into(),
    }
}
fn config_currency(value: &wit::Currency) -> Result<Value> {
    Ok(currency(value)?.to_record())
}
fn money_value(value: &wit::Money) -> Result<OnlyMoney> {
    checked(OnlyMoney::new(
        checked(value.value.parse())?,
        currency(&value.unit)?,
    ))
}
fn money(value: &wit::Money) -> Result<Value> {
    Ok(money_value(value)?.to_record())
}
fn id(value: &str) -> Value {
    json!({"schema_version":1,"value":value})
}
fn text(value: &Value) -> Result<&str> {
    value.as_str().ok_or_else(|| err("SPOT_TEXT"))
}
fn integer(value: &Value) -> Result<u64> {
    value.as_u64().ok_or_else(|| err("SPOT_INTEGER"))
}
fn checked<T, E: Display>(value: std::result::Result<T, E>) -> Result<T> {
    value.map_err(|error| Error(error.to_string()))
}
fn err(code: &str) -> Error {
    Error(code.into())
}
