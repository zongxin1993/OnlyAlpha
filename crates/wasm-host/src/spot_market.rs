//! Bind the frozen Spot market-provider to Runtime's next-open policy.
use crate::{
    ResourceBudget,
    market_provider::{MarketDefinition, MarketInstallation, SpotRules, SpotSimulation, wit},
    sha256_hex,
};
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
    trading::backtest::{BacktestFinishError, Error, NextOpenPolicy},
};
use serde_json::{Value, json};
use std::{cell::RefCell, fmt::Display};

mod fee;

type Result<T> = std::result::Result<T, Error>;
const MAX_EXCHANGE_INFO_BYTES: usize = 8 * 1024 * 1024;

/// A verified market installation and a single frozen observation of its rules.
pub struct SpotMarket {
    rules: SpotRules,
    artifact: String,
    fuel: u64,
    product: String,
    instrument: OnlyInstrument,
    calendar: OnlyTradingCalendar,
    original_rules: wit::SpotRuleSnapshot,
    snapshot: Value,
}

impl SpotMarket {
    /// Verify the installer-supplied artifact and declaration, then project the
    /// provider's calendar, rule snapshot and instrument from the same Store.
    pub fn load(
        bytes: &[u8],
        installation: MarketInstallation,
        budget: ResourceBudget,
        product: &str,
        evidence: &wit::SpotSymbolEvidence,
        calendar_id: &str,
        venue: &str,
    ) -> Result<Self> {
        let products = &installation.declaration.products;
        if product.is_empty()
            || products.iter().filter(|p| *p == product).count() != 1
            || evidence.exchange_info.len() > MAX_EXCHANGE_INFO_BYTES
            || evidence.source_ref.len() > 256
        {
            return Err(err("SPOT_INSTALLATION"));
        }
        let artifact = installation.artifact_sha256.clone();
        let mut session = checked(MarketDefinition::open_frozen(bytes, installation, budget))?;
        let calendar = checked(session.continuous_calendar(calendar_id, venue))?;
        if calendar.id != calendar_id || calendar.venue != venue {
            return Err(err("SPOT_CALENDAR"));
        }
        let calendar = calendar_record(calendar)?;
        let mut rules = checked(session.spot_rules(evidence))?;
        let original_rules = checked(rules.snapshot())?;
        let snapshot = snapshot_record(evidence, &original_rules)?;
        let instrument = instrument(
            checked(rules.model_instrument())?,
            &snapshot["raw_symbol"],
            venue,
        )?;
        Ok(Self {
            rules,
            artifact,
            fuel: budget.max_fuel_per_call,
            product: product.into(),
            instrument,
            calendar,
            original_rules,
            snapshot,
        })
    }

    pub fn instrument(&self) -> &OnlyInstrument {
        &self.instrument
    }

    pub fn calendar(&self) -> &OnlyTradingCalendar {
        &self.calendar
    }

    /// Includes the precise observation time, source reference and canonical
    /// symbol digest. The installer separately retains the original document.
    pub fn snapshot(&self) -> &Value {
        &self.snapshot
    }

    /// Consume the same rules resource and pin the run and its simulated fee.
    pub fn bind(
        self,
        configuration: &RunConfiguration,
        fee_rate: &OnlyDecimal,
    ) -> Result<SpotPolicy> {
        let execution = configuration.record();
        let profiles = execution["profiles"]
            .as_object()
            .ok_or_else(|| err("SPOT_PROFILE"))?;
        if profiles.len() != 1 {
            return Err(err("SPOT_PROFILE"));
        }
        let (cluster, profile) = profiles.iter().next().ok_or_else(|| err("SPOT_PROFILE"))?;
        let spec = self.instrument.specification();
        let id = spec.instrument_id().to_string();
        let instruments = &execution["instruments"];
        let multiplier = spec.contract_multiplier().value().to_string();
        if execution["runtime_kind"] != "BACKTEST"
            || execution["currency"] != spec.settlement_currency().to_record()
            || instruments.as_array().is_none_or(|rows| rows.len() != 1)
            || instruments[0]["id"] != id
            || instruments[0]["price_precision"] != *spec.price_precision()
            || instruments[0]["quantity_precision"] != *spec.quantity_precision()
            || instruments[0]["multiplier"] != multiplier
            || profile["instruments"] != json!([id])
        {
            return Err(err("SPOT_PROFILE"));
        }
        let config = wit::SpotModelConfig {
            engine: text(&execution["engine"])?.into(),
            runtime: text(&execution["runtime"])?.into(),
            gateway: text(&execution["gateway"])?.into(),
            account: text(&execution["account"])?.into(),
            generation: text(&execution["generation"])?.into(),
            currency: currency_value(spec.settlement_currency()),
            cluster: cluster.clone(),
            revision: text(&profile["revision"])?.into(),
            instrument: id,
            price_precision: *spec.price_precision(),
            quantity_precision: *spec.quantity_precision(),
            multiplier,
            fee_rate: fee_rate.to_string(),
            execution_fingerprint: configuration.fingerprint().into(),
        };
        let mut simulation = checked(self.rules.bind(&config))?;
        let binding = checked(simulation.binding())?;
        if binding.execution_fingerprint != configuration.fingerprint()
            || binding.rules != self.original_rules
            || binding.settlement_currency != currency_value(spec.settlement_currency())
        {
            return Err(err("SPOT_COMPONENT_BINDING"));
        }
        let fees = fee::Fees::new(
            fee::catalog_from_wit(&binding.catalog)?,
            execution,
            cluster,
            Some(fee_rate),
        )?;
        let mut terms = settlement(&binding.settlement);
        terms
            .as_object_mut()
            .ok_or_else(|| err("SPOT_SETTLEMENT"))?
            .remove("version");
        if digest(&terms) != binding.settlement.version {
            return Err(err("SPOT_SETTLEMENT"));
        }
        let mut record = json!({
            "schema_version": 1, "kind": self.product, "reference_policy": "MODEL_NEXT_OPEN",
            "configuration": binding.execution_fingerprint, "rules_snapshot": self.snapshot,
            "rules_fingerprint": binding.rules.fingerprint,
            "settlement_currency": config_currency(&binding.settlement_currency)?,
            "fee_catalog": fees.catalog.record(), "settlement_policy": settlement(&binding.settlement),
        });
        if digest(&record) != binding.fingerprint {
            return Err(err("SPOT_COMPONENT_BINDING_DIGEST"));
        }
        record["market_artifact_sha256"] = json!(self.artifact);
        record["market_fuel_per_call"] = json!(self.fuel);
        Ok(SpotPolicy {
            simulation: RefCell::new(simulation),
            guest_fingerprint: binding.fingerprint,
            config,
            fees,
            binding: record,
        })
    }
}

/// Next-open policy backed by the verified instance and the original run scope.
pub struct SpotPolicy {
    simulation: RefCell<SpotSimulation>,
    guest_fingerprint: String,
    config: wit::SpotModelConfig,
    fees: fee::Fees,
    binding: Value,
}

impl SpotPolicy {
    /// 按冻结执行配置、费表和已核对的基准价量复算整份分析报价，不启动组件。
    pub fn verify_retained_entry_fee(execution: &Value, quote: &Value) -> Result<()> {
        let config = &execution["configuration"];
        let catalog = &execution["resolver"]["fee_catalog"];
        let fees = fee::Fees::new(
            checked(onlyalpha_fee::Catalog::new(catalog.clone()))?,
            config,
            text(&execution["cluster"])?,
            None,
        )?;
        let price = checked(OnlyPrice::from_record(&quote["execution_price"]))?;
        let quantity = checked(OnlyQuantity::from_record(&quote["quantity"]))?;
        let (_, basis) = fee::basis_for(
            &price_value(&price),
            &quantity_value(&quantity),
            text(&config["currency"]["code"])?,
        )?;
        let expected = fees.quote(&context(&quote["context"], false)?, basis)?;
        if expected["catalog"] != *catalog
            || quote["fee_quote"] != expected
            || quote["fee_quote_fingerprint"] != digest(&expected)
        {
            return Err(err("SPOT_COMPONENT_QUOTE"));
        }
        Ok(())
    }
}

fn baseline_quote_error(error: wit::MarketError) -> BacktestFinishError {
    // Preserve the original WIT discriminant before the general host error
    // conversion. Only the product with the frozen policy can interpret a code.
    let invalid = matches!(error.kind, wit::ErrorKind::Invalid).then(|| error.code.clone());
    let source = Error(crate::market_provider::guest_error(error).to_string());
    match invalid {
        Some(code) => BacktestFinishError::InvalidBaselineQuote { code, source },
        None => BacktestFinishError::Execution(source),
    }
}

impl NextOpenPolicy for SpotPolicy {
    fn binding(&self) -> Value {
        self.binding.clone()
    }

    fn analytical_entry_quote(
        &self,
        price: &OnlyPrice,
        size: &OnlyQuantity,
        ctx: &Value,
    ) -> Result<Value> {
        self.required_baseline_quote(price, size, ctx)
            .map_err(BacktestFinishError::into_error)
    }

    fn required_baseline_quote(
        &self,
        price: &OnlyPrice,
        size: &OnlyQuantity,
        ctx: &Value,
    ) -> std::result::Result<Value, BacktestFinishError> {
        let context = context(ctx, false)?;
        let raw_price = price_value(price);
        let raw_size = quantity_value(size);
        let quote = checked(
            self.simulation
                .borrow_mut()
                .quote_result(&raw_price, &raw_size, &context),
        )?
        .map_err(baseline_quote_error)?;
        let fee_quote = fee::quote_record(&quote.quote)?;
        let (_, basis) = fee::basis_for(&raw_price, &raw_size, &self.config.currency.code)?;
        if quote.context != context
            || size.precision() != self.config.quantity_precision
            || quote.execution_price != raw_price
            || quote.size != raw_size
            || quote.policy_fingerprint != self.guest_fingerprint
            || self.binding["rules_fingerprint"] != quote.rules_fingerprint
            || digest(&fee_quote) != quote.fee_quote_fingerprint
            || self.fees.quote(&context, basis)? != fee_quote
        {
            return Err(err("SPOT_COMPONENT_QUOTE").into());
        }
        fee::verify_money(&quote.charges, &fee_quote["charges"], &self.config.currency)?;
        fee::verify_money(&quote.rebates, &fee_quote["rebates"], &self.config.currency)?;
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
        let context = context(ctx, false)?;
        let order = order_value(order, &self.config)?;
        let reference = price_value(reference);
        let (exact, basis) =
            fee::basis_for(&reference, &order.quantity, &self.config.currency.code)?;
        let admission = checked(
            self.simulation
                .borrow_mut()
                .admit(&order, &reference, &context),
        )?;
        let (provenance, reason) = match &admission {
            wit::SimulationAdmission::Accepted(value) => (&value.provenance, None),
            wit::SimulationAdmission::Rejected(value) => {
                (&value.provenance, Some(value.code.as_str()))
            }
        };
        if provenance.reference != reference
            || provenance.exact_notional != exact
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
                let native = self.fees.bind(&order, context.day_index)?;
                let estimate = checked(self.fees.catalog.estimate(
                    &native,
                    context.day_index,
                    basis.clone(),
                    basis,
                    1,
                    Some(1),
                ))?;
                if fee::native_binding_record(&value.native_binding)? != native.record()
                    || fee::native_estimate_record(&value.native_estimate) != estimate
                    || estimate["reservation_charge"] != value.fee_budget
                    || value.binding.bound_at_ns != context.at_ns
                    || value.binding.subject.order != order.order
                    || value.estimate.expected.binding != value.binding
                    || value.estimate.maximum.binding != value.binding
                    || estimate["assumptions"] != value.estimate.assumptions_fingerprint
                    || value.funding.binding_fingerprint != value.binding.fingerprint
                    || value.funding.estimate_fingerprint != value.estimate.assumptions_fingerprint
                    || value.funding.order != order.order
                    || settlement(&value.settlement) != self.binding["settlement_policy"]
                {
                    return Err(err("SPOT_COMPONENT_FEE_ESTIMATE"));
                }
                fee::verify_money(
                    &value.estimate.reservation_charge,
                    &estimate["reservation_charge"],
                    &self.config.currency,
                )?;
                fee::verify_money(
                    &value.funding.fee_reserve,
                    &estimate["reservation_charge"],
                    &self.config.currency,
                )?;
                let contract = json!({
                    "binding":fee::binding_record(&value.binding)?,
                    "estimate":fee::estimate_record(&value.estimate)?,
                    "funding":fee::funding_record(&value.funding)?,
                });
                Ok(json!({
                    "schema_version":1,"accepted":true,"contract":contract,
                    "fee_budget":value.fee_budget,"notional":money(&value.gross_notional)?,
                    "settlement_policy":settlement(&value.settlement),"market_provenance":market,
                    "native_fee_binding":native.record(),
                    "native_fee_estimate":estimate,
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
        let order = order_value(order, &self.config)?;
        let context = context(ctx, true)?;
        let trade = text(&ctx["trade"])?;
        let price = price_value(price);
        let size = quantity_value(size);
        if order.quantity != size
            || order
                .installed_fee_binding
                .as_ref()
                .is_none_or(|binding| binding.bound_at_ns != context.at_ns)
        {
            return Err(err("SPOT_WHOLE_FILL_BINDING"));
        }
        let fill = checked(
            self.simulation
                .borrow_mut()
                .fill(&order, &price, &size, &context, trade),
        )?;
        let (_, basis) = fee::basis_for(&price, &size, &self.config.currency.code)?;
        let native = self.fees.bind(&order, context.day_index)?;
        let assessment = checked(self.fees.catalog.assess(
            &native,
            context.day_index,
            trade,
            context.at_ns,
            basis.clone(),
            basis,
            None,
        ))?
        .record();
        if fee::native_assessment_record(&fill.assessment)? != assessment
            || settlement(&fill.settlement) != self.binding["settlement_policy"]
        {
            return Err(err("SPOT_COMPONENT_ASSESSMENT"));
        }
        fee::verify_totals(&fill, &self.config.currency)?;
        Ok(json!({
            "schema_version":1,"charge_target":money(&fill.charges)?["amount"],
            "rebate_target":money(&fill.rebates)?["amount"],
            "gross_notional":money(&fill.gross_notional)?,
            "settlement_policy":settlement(&fill.settlement),
            "native_fee_assessment":assessment,
        }))
    }
}

fn snapshot_record(
    input: &wit::SpotSymbolEvidence,
    snapshot: &wit::SpotRuleSnapshot,
) -> Result<Value> {
    let captured_at: OnlyUtcDateTime = checked(input.captured_at.parse())?;
    if input.exchange_info.len() > MAX_EXCHANGE_INFO_BYTES
        || sha256_hex(&input.exchange_info) != input.original_sha256
        || !input
            .source_ref
            .ends_with(&format!("#{}", input.original_sha256))
        || snapshot.source_ref != input.source_ref
        || snapshot.captured_at != input.captured_at
        || captured_at.to_string() != input.captured_at
    {
        return Err(err("SPOT_COMPONENT_RULE_SOURCE"));
    }
    let original = checked(onlyalpha_json::parse_record(
        &input.exchange_info,
        MAX_EXCHANGE_INFO_BYTES,
    ))?;
    let symbol = original["symbols"]
        .as_array()
        .filter(|rows| rows.len() == 1)
        .and_then(|rows| rows.first())
        .filter(|symbol| symbol.is_object())
        .ok_or_else(|| err("SPOT_COMPONENT_SYMBOL"))?;
    if onlyalpha_json::compact_bytes(symbol) != snapshot.symbol_json
        || sha256_hex(&snapshot.symbol_json) != snapshot.symbol_sha256
    {
        return Err(err("SPOT_COMPONENT_SYMBOL_DIGEST"));
    }
    let at = OnlyTimestamp::from_datetime(captured_at);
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

fn instrument(value: wit::SpotInstrumentModel, raw: &Value, venue: &str) -> Result<OnlyInstrument> {
    let instrument_id: onlyalpha_domain::identifiers::OnlyInstrumentId =
        checked(value.instrument.parse())?;
    if value.instrument != instrument_id.to_string()
        || instrument_id.venue().value() != venue
        || instrument_id.symbol().value() != value.raw_symbol
        || raw["symbol"] != value.raw_symbol
        || raw["baseAsset"] != value.base_currency.code
        || raw["quoteAsset"] != value.quote_currency.code
        || raw["baseAssetPrecision"] != value.base_currency.precision
        || raw["quoteAssetPrecision"] != value.quote_currency.precision
    {
        return Err(err("SPOT_COMPONENT_INSTRUMENT"));
    }
    let quote = currency(&value.quote_currency)?;
    let spec = checked(OnlyInstrumentSpecification::new(
        OnlyInstrumentSpecificationInput {
            instrument_id,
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

fn order_value(value: &Value, config: &wit::SpotModelConfig) -> Result<wit::SpotOrder> {
    let order = checked(OnlyOrderSnapshot::from_record(value))?;
    let intent = order
        .execution_intent()
        .as_ref()
        .ok_or_else(|| err("SPOT_ORDER_INTENT"))?;
    if order.to_record() != *value
        || order.instrument_id().to_string() != config.instrument
        || order.runtime_id().value() != config.runtime
        || order.account_id().value() != config.account
        || order.cluster_id().value() != config.cluster
        || order
            .quantity()
            .as_ref()
            .is_none_or(|q| q.precision() != config.quantity_precision)
    {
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

fn context(value: &Value, fill: bool) -> Result<wit::SimulationContext> {
    if value["schema_version"] != 1
        || value
            .as_object()
            .is_none_or(|fields| fields.len() != 5 + usize::from(fill))
        || value.get("trade").is_some() != fill
    {
        return Err(err("SPOT_CONTEXT"));
    }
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

#[cfg(test)]
#[path = "tests/spot_market.rs"]
mod tests;
