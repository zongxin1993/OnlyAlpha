use crate::config::{ResourceBudget, WasmHostEngine};
use crate::contract::{
    CallOutcome, Error, HOST_RUNTIME_VERSION, MAX_CANONICAL_PARAMETERS, Result,
    is_valid_sha256_hex, order_side_wit_name, parse_guest_domain_decimal, sha256_hex,
};
use crate::sandbox::{
    CALLBACK_INTERFACE, CompiledComponent, METADATA_CALL_LIFT_BYTES, SandboxInstance, expect_enum,
    expect_list, expect_record, expect_string, record_field, unwrap_plugin_result,
};
use onlyalpha_domain::{
    enums::OnlyOrderStatus, identifiers::OnlyInstrumentId, numeric::OnlyDecimal,
    strategy::ReadonlyPosition, time::OnlyTimestamp,
};
use onlyalpha_strategy::{
    callback::{
        CallbackStrategy, DecisionTime, InstrumentContext, InstrumentDecision, MissingFactor,
        OpenOrder, OpenOrderStatus, PortfolioContext, PortfolioDecision, StrategyError,
        StrategyFactor, StrategyFactors, StrategyParameter, StrategyResult, StrategySchedule,
        StrategyUniverse, TargetWeight, canonical_decimal,
    },
    definition::StrategyDefinition,
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc};
use wasmtime::component::Val;

const MAX_REQUIRED_FACTORS: usize = 256;
const MAX_CONTEXT_ROWS: usize = 100_000;
const MAX_FACTOR_CELLS: usize = 200_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallbackExecutionBinding {
    definition_fingerprint: String,
    host_version: String,
    budget: ResourceBudget,
}

impl CallbackExecutionBinding {
    pub fn new(definition: &StrategyDefinition, budget: ResourceBudget) -> Result<Self> {
        budget.validate()?;
        Ok(Self {
            definition_fingerprint: definition.fingerprint().to_owned(),
            host_version: HOST_RUNTIME_VERSION.to_owned(),
            budget,
        })
    }

    pub fn budget(&self) -> ResourceBudget {
        self.budget
    }

    pub fn to_record(&self) -> Value {
        json!({
            "schema_version": 1,
            "definition_fingerprint": self.definition_fingerprint,
            "host_version": self.host_version,
            "resource_budget": self.budget.to_record(),
        })
    }

    pub fn fingerprint(&self) -> String {
        sha256_hex(&onlyalpha_json::compact_bytes(&self.to_record()))
    }

    pub fn from_record(record: &Value) -> Result<Self> {
        let invalid =
            || Error::InvalidHostInput("invalid callback execution binding record".into());
        let definition_fingerprint = record["definition_fingerprint"]
            .as_str()
            .filter(|value| is_valid_sha256_hex(value))
            .ok_or_else(invalid)?;
        let host_version = record["host_version"]
            .as_str()
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(invalid)?;
        let binding = Self {
            definition_fingerprint: definition_fingerprint.to_owned(),
            host_version: host_version.to_owned(),
            budget: ResourceBudget::from_record(&record["resource_budget"])?,
        };
        if binding.to_record() != *record {
            return Err(invalid());
        }
        Ok(binding)
    }

    fn verify(&self, definition: &StrategyDefinition, budget: ResourceBudget) -> Result<()> {
        if self.host_version != HOST_RUNTIME_VERSION {
            return Err(Error::UnsupportedContractVersion {
                expected: HOST_RUNTIME_VERSION.to_owned(),
                actual: self.host_version.clone(),
            });
        }
        let mismatch = |detail: &str| Error::BindingMismatch {
            plugin_id: definition.fingerprint().to_owned(),
            detail: detail.to_owned(),
        };
        if self.definition_fingerprint != definition.fingerprint() {
            return Err(mismatch("callback definition fingerprint mismatch"));
        }
        if self.budget != budget {
            return Err(mismatch("callback resource budget mismatch"));
        }
        Ok(())
    }
}

/// 已校验工件、执行绑定、回调签名和声明的冻结策略句柄。
#[derive(Clone)]
pub struct WasmCallbackStrategy {
    compiled: Arc<CompiledComponent>,
    definition: Arc<StrategyDefinition>,
    binding: Arc<CallbackExecutionBinding>,
    execution_fingerprint: Arc<str>,
}

impl CallbackStrategy for WasmCallbackStrategy {
    fn definition(&self) -> &StrategyDefinition {
        self.definition()
    }

    fn execution_fingerprint(&self) -> &str {
        &self.execution_fingerprint
    }

    fn on_bar(&self, ctx: &InstrumentContext<'_>) -> StrategyResult<InstrumentDecision> {
        self.on_bar(ctx)
            .map(|outcome| outcome.value)
            .map_err(|error| StrategyError::Callback(error.to_string()))
    }

    fn on_rebalance(&self, ctx: &PortfolioContext<'_>) -> StrategyResult<PortfolioDecision> {
        self.on_rebalance(ctx)
            .map(|outcome| outcome.value)
            .map_err(|error| StrategyError::Callback(error.to_string()))
    }
}

impl WasmCallbackStrategy {
    pub(crate) fn load(
        engine: Arc<WasmHostEngine>,
        definition: StrategyDefinition,
        binding: CallbackExecutionBinding,
        wasm_bytes: &[u8],
        effective_budget: ResourceBudget,
    ) -> Result<Self> {
        binding.verify(&definition, effective_budget)?;
        let budget = binding.budget();
        if definition.factors().len() > MAX_REQUIRED_FACTORS {
            return Err(Error::InvalidHostInput(format!(
                "callback definition exceeds {MAX_REQUIRED_FACTORS} required factors"
            )));
        }
        if definition.params().len() > MAX_CANONICAL_PARAMETERS {
            return Err(Error::InvalidHostInput(format!(
                "callback definition exceeds {MAX_CANONICAL_PARAMETERS} parameters"
            )));
        }
        let compiled = Arc::new(CompiledComponent::compile_callback(
            engine,
            wasm_bytes,
            definition.artifact_sha256(),
            budget,
        )?);
        let (_, _, metadata) = SandboxInstance::instantiate_and_call(
            Arc::clone(&compiled),
            budget,
            budget.max_fuel_per_call,
            CALLBACK_INTERFACE,
            "metadata",
            &[],
            METADATA_CALL_LIFT_BYTES,
        )?;
        verify_declaration(&definition, &metadata.value)?;
        let execution_fingerprint = binding.fingerprint();
        Ok(Self {
            compiled,
            definition: Arc::new(definition),
            binding: Arc::new(binding),
            execution_fingerprint: execution_fingerprint.into(),
        })
    }

    pub fn definition(&self) -> &StrategyDefinition {
        &self.definition
    }

    pub fn binding(&self) -> &CallbackExecutionBinding {
        &self.binding
    }

    pub fn budget(&self) -> ResourceBudget {
        self.binding.budget()
    }

    pub fn on_bar(
        &self,
        context: &InstrumentContext<'_>,
    ) -> Result<CallOutcome<InstrumentDecision>> {
        if context.limit_basis.is_some() {
            return Err(Error::InvalidHostInput(
                "limit basis is not part of the WASM callback contract".into(),
            ));
        }
        self.definition
            .validate_context(
                StrategySchedule::InstrumentBarClose,
                &context.time,
                context.params,
            )
            .map_err(|error| Error::InvalidHostInput(error.to_string()))?;
        self.validate_factors(context.factors)?;
        check_context_size(
            0,
            usize::from(context.position.is_some()),
            context.open_orders.len(),
            context.factors.iter().len(),
        )?;
        if context
            .position
            .is_some_and(|position| position.instrument() != context.instrument)
            || context
                .open_orders
                .iter()
                .any(|order| &order.instrument != context.instrument)
        {
            return Err(Error::InvalidHostInput(
                "single-instrument context contains another instrument's position or order".into(),
            ));
        }
        let input = record([
            ("time", encode_time(&context.time)?),
            ("instrument-id", text(context.instrument.to_string())),
            ("factors", encode_factors(context.factors)?),
            (
                "position",
                encode_option(context.position, encode_position)?,
            ),
            ("open-orders", encode_open_orders(context.open_orders)?),
            (
                "account",
                encode_account(
                    context.account.timestamp,
                    context.account.cash_available,
                    context.account.total_equity,
                    context.time.visible_until,
                )?,
            ),
            ("params", encode_parameters(self.definition.params())?),
        ]);
        let CallOutcome {
            value,
            fuel_consumed,
        } = self.call("on-bar", input)?;
        Ok(CallOutcome {
            value: decode_instrument_decision(&value)?,
            fuel_consumed,
        })
    }

    pub fn on_rebalance(
        &self,
        context: &PortfolioContext<'_>,
    ) -> Result<CallOutcome<PortfolioDecision>> {
        self.definition
            .validate_context(
                StrategySchedule::PortfolioWeeklyClose,
                &context.time,
                context.params,
            )
            .map_err(|error| Error::InvalidHostInput(error.to_string()))?;
        if !context
            .universe
            .aliases()
            .eq(self.definition.factors().keys().map(String::as_str))
        {
            return Err(Error::InvalidHostInput(
                "universe factor aliases do not match definition".into(),
            ));
        }
        let rows = context.universe.rows();
        let cells = rows.len().saturating_mul(self.definition.factors().len());
        check_context_size(
            rows.len(),
            context.positions.len(),
            context.open_orders.len(),
            cells,
        )?;
        for row in rows {
            self.validate_factors(&row.factors)?;
        }
        if context.allocatable_equity.is_negative() {
            return Err(Error::InvalidHostInput(
                "negative allocatable equity".into(),
            ));
        }
        let candidates = encode_list(rows, |row| {
            Ok(record([
                ("instrument-id", text(row.instrument.to_string())),
                ("factors", encode_factors(&row.factors)?),
            ]))
        })?;
        let input = record([
            ("time", encode_time(&context.time)?),
            ("candidates", candidates),
            ("positions", encode_positions(context.positions)?),
            ("open-orders", encode_open_orders(context.open_orders)?),
            (
                "allocatable-equity",
                decimal(context.allocatable_equity, "allocatable-equity")?,
            ),
            (
                "account",
                encode_account(
                    context.account.timestamp,
                    context.account.cash_available,
                    context.account.total_equity,
                    context.time.visible_until,
                )?,
            ),
            ("params", encode_parameters(self.definition.params())?),
        ]);
        let CallOutcome {
            value,
            fuel_consumed,
        } = self.call("on-rebalance", input)?;
        let decision = decode_portfolio_decision(
            &value,
            context.universe,
            self.budget().max_output_items.min(rows.len()),
        )?;
        Ok(CallOutcome {
            value: decision,
            fuel_consumed,
        })
    }

    fn validate_factors(&self, factors: &StrategyFactors) -> Result<()> {
        self.definition
            .validate_factors(factors)
            .map_err(|error| Error::InvalidHostInput(error.to_string()))
    }

    fn call(&self, function: &str, input: Val) -> Result<CallOutcome<Val>> {
        let budget = self.budget();
        let (_, startup_fuel, outcome) = SandboxInstance::instantiate_and_call(
            Arc::clone(&self.compiled),
            budget,
            budget.max_fuel_per_call,
            CALLBACK_INTERFACE,
            function,
            &[input],
            budget.max_host_lift_bytes,
        )?;
        let value = unwrap_plugin_result(outcome.value, function)?.ok_or_else(|| {
            Error::InvalidGuestOutput(format!("{function} returned an empty decision"))
        })?;
        Ok(CallOutcome {
            value,
            fuel_consumed: startup_fuel + outcome.fuel_consumed,
        })
    }
}

fn verify_declaration(definition: &StrategyDefinition, value: &Val) -> Result<()> {
    let context = "callback#metadata";
    let fields = expect_record(value, context)?;
    let schedule = match expect_enum(record_field(&fields, "schedule", context)?, context)? {
        "instrument-bar-close" => StrategySchedule::InstrumentBarClose,
        "portfolio-weekly-close" => StrategySchedule::PortfolioWeeklyClose,
        _ => {
            return Err(Error::InvalidGuestOutput(
                "invalid callback schedule".into(),
            ));
        }
    };
    let aliases = expect_list(record_field(&fields, "required-factors", context)?, context)?;
    if aliases.len() > MAX_REQUIRED_FACTORS {
        return Err(Error::InvalidGuestOutput(format!(
            "callback declaration exceeds {MAX_REQUIRED_FACTORS} required factors"
        )));
    }
    let aliases = aliases
        .iter()
        .map(|alias| expect_string(alias, context))
        .collect::<Result<Vec<_>>>()?;
    definition
        .verify_declaration(schedule, aliases)
        .map_err(|error| Error::BindingMismatch {
            plugin_id: definition.fingerprint().to_owned(),
            detail: error.to_string(),
        })
}

fn check_context_size(
    candidates: usize,
    positions: usize,
    orders: usize,
    cells: usize,
) -> Result<()> {
    if candidates.saturating_add(positions).saturating_add(orders) > MAX_CONTEXT_ROWS {
        return Err(Error::InvalidHostInput(format!(
            "callback context exceeds {MAX_CONTEXT_ROWS} combined rows"
        )));
    }
    if cells > MAX_FACTOR_CELLS {
        return Err(Error::InvalidHostInput(format!(
            "callback context exceeds {MAX_FACTOR_CELLS} factor cells"
        )));
    }
    Ok(())
}

fn record<const N: usize>(fields: [(&str, Val); N]) -> Val {
    Val::Record(
        fields
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value))
            .collect(),
    )
}

fn text(value: impl Into<String>) -> Val {
    Val::String(value.into())
}

fn decimal(value: &OnlyDecimal, field: &str) -> Result<Val> {
    canonical_decimal(value).map(Val::String).ok_or_else(|| {
        Error::InvalidHostInput(format!("{field} is outside the callback decimal range"))
    })
}

fn timestamp(value: &OnlyTimestamp) -> Result<Val> {
    i64::try_from(value.unix_nanos())
        .map(Val::S64)
        .map_err(|_| {
            Error::InvalidHostInput(
                "callback timestamp is outside the signed 64-bit Unix nanosecond range".into(),
            )
        })
}

fn encode_option<T>(value: Option<T>, encode: impl FnOnce(T) -> Result<Val>) -> Result<Val> {
    Ok(Val::Option(value.map(encode).transpose()?.map(Box::new)))
}

fn encode_list<T>(
    values: impl IntoIterator<Item = T>,
    encode: impl FnMut(T) -> Result<Val>,
) -> Result<Val> {
    values
        .into_iter()
        .map(encode)
        .collect::<Result<Vec<_>>>()
        .map(Val::List)
}

fn encode_time(time: &DecisionTime<'_>) -> Result<Val> {
    Ok(record([
        ("as-of", timestamp(time.as_of)?),
        ("visible-until", timestamp(time.visible_until)?),
        ("calendar-version", text(time.calendar_version)),
    ]))
}

fn encode_account(
    observed_at: &OnlyTimestamp,
    cash: &OnlyDecimal,
    equity: &OnlyDecimal,
    visible_until: &OnlyTimestamp,
) -> Result<Val> {
    if observed_at > visible_until {
        return Err(Error::InvalidHostInput(
            "account snapshot is later than the strategy visibility cutoff".into(),
        ));
    }
    Ok(record([
        ("timestamp-ns", timestamp(observed_at)?),
        ("cash-available", decimal(cash, "cash-available")?),
        ("total-equity", decimal(equity, "total-equity")?),
    ]))
}

fn encode_position(position: &ReadonlyPosition) -> Result<Val> {
    Ok(record([
        ("instrument-id", text(position.instrument().to_string())),
        (
            "quantity",
            decimal(position.quantity(), "position quantity")?,
        ),
        (
            "average-cost",
            encode_option(position.average_cost(), |cost| {
                decimal(cost, "position average cost")
            })?,
        ),
    ]))
}

fn encode_positions(positions: &[ReadonlyPosition]) -> Result<Val> {
    let mut positions: Vec<_> = positions.iter().collect();
    positions.sort_by_cached_key(|position| position.instrument().to_string());
    if positions
        .windows(2)
        .any(|pair| pair[0].instrument() == pair[1].instrument())
    {
        return Err(Error::InvalidHostInput(
            "duplicate strategy position instrument".into(),
        ));
    }
    encode_list(positions, encode_position)
}

fn encode_open_orders(orders: &[OpenOrder]) -> Result<Val> {
    let mut orders: Vec<_> = orders.iter().collect();
    orders.sort_by(|left, right| left.request_id.cmp(&right.request_id));
    if orders
        .windows(2)
        .any(|pair| pair[0].request_id == pair[1].request_id)
    {
        return Err(Error::InvalidHostInput(
            "duplicate open order request ID".into(),
        ));
    }
    encode_list(orders, |order| {
        let status = match order.status {
            OpenOrderStatus::Known(OnlyOrderStatus::Created) => "created",
            OpenOrderStatus::Known(OnlyOrderStatus::Submitted) => "submitted",
            OpenOrderStatus::Known(OnlyOrderStatus::Accepted) => "accepted",
            OpenOrderStatus::Known(OnlyOrderStatus::PartiallyFilled) => "partially-filled",
            OpenOrderStatus::Known(OnlyOrderStatus::PendingCancel) => "pending-cancel",
            OpenOrderStatus::Unknown => "unknown",
            OpenOrderStatus::Known(_) => {
                return Err(Error::InvalidHostInput(
                    "terminal status in open order list".into(),
                ));
            }
        };
        if order.filled_quantity.is_negative()
            || order
                .remaining_quantity
                .as_ref()
                .is_some_and(OnlyDecimal::is_negative)
        {
            return Err(Error::InvalidHostInput(
                "negative quantity in open order list".into(),
            ));
        }
        Ok(record([
            ("request-id", text(order.request_id.value())),
            ("instrument-id", text(order.instrument.to_string())),
            (
                "side",
                Val::Enum(order_side_wit_name(order.side).to_owned()),
            ),
            ("status", Val::Enum(status.to_owned())),
            (
                "filled-quantity",
                decimal(&order.filled_quantity, "filled-quantity")?,
            ),
            (
                "remaining-quantity",
                encode_option(order.remaining_quantity.as_ref(), |quantity| {
                    decimal(quantity, "remaining-quantity")
                })?,
            ),
        ]))
    })
}

fn encode_parameters(params: &BTreeMap<String, StrategyParameter>) -> Result<Val> {
    encode_list(params, |(name, value)| {
        let (case, payload) = match value {
            StrategyParameter::Conditions(_)
            | StrategyParameter::Notional(_)
            | StrategyParameter::RiskBps(_)
            | StrategyParameter::EquityBps(_) => {
                return Err(Error::InvalidHostInput(
                    "conditions require a native callback".into(),
                ));
            }
            StrategyParameter::Integer(value) => ("integer", Val::S64(*value)),
            StrategyParameter::Decimal(value) => ("decimal", decimal(value, "parameter")?),
        };
        Ok(record([
            ("name", text(name.as_str())),
            (
                "value",
                Val::Variant(case.to_owned(), Some(Box::new(payload))),
            ),
        ]))
    })
}

fn encode_factors(factors: &StrategyFactors) -> Result<Val> {
    encode_list(factors.iter(), |(name, factor)| {
        let (case, payload) = match factor {
            StrategyFactor::Value(value) => ("value", decimal(value, "factor value")?),
            StrategyFactor::Missing(reason) => {
                let reason = match reason {
                    MissingFactor::Warmup => "warmup",
                    MissingFactor::MissingObservation => "missing-observation",
                    MissingFactor::MissingInput => "missing-input",
                };
                ("missing", Val::Enum(reason.to_owned()))
            }
        };
        Ok(record([
            ("name", text(name)),
            (
                "value",
                Val::Variant(case.to_owned(), Some(Box::new(payload))),
            ),
        ]))
    })
}

fn decode_instrument_decision(value: &Val) -> Result<InstrumentDecision> {
    let context = "on-bar decision";
    let decision = match value {
        Val::Variant(case, Some(payload)) if case == "hold" => {
            InstrumentDecision::hold(expect_string(payload, context)?)
        }
        Val::Variant(case, Some(payload)) if case == "target-quantity" => {
            let fields = expect_record(payload, context)?;
            let quantity = expect_string(record_field(&fields, "quantity", context)?, context)?;
            let reason = expect_string(record_field(&fields, "reason", context)?, context)?;
            InstrumentDecision::target_quantity(
                parse_guest_domain_decimal(quantity, "target quantity")?,
                reason,
            )
        }
        _ => return Err(Error::InvalidGuestOutput("invalid on-bar decision".into())),
    };
    decision.map_err(|error| Error::InvalidGuestOutput(error.to_string()))
}

fn decode_portfolio_decision(
    value: &Val,
    universe: &StrategyUniverse,
    max_items: usize,
) -> Result<PortfolioDecision> {
    let context = "on-rebalance decision";
    let decision = match value {
        Val::Variant(case, Some(payload)) if case == "hold" => {
            PortfolioDecision::hold(expect_string(payload, context)?)
        }
        Val::Variant(case, Some(payload)) if case == "target-weights-unlisted-zero" => {
            let fields = expect_record(payload, context)?;
            let weights = expect_list(record_field(&fields, "weights", context)?, context)?;
            if weights.len() > max_items {
                return Err(Error::InvalidGuestOutput(format!(
                    "portfolio target count exceeds {max_items}"
                )));
            }
            let weights = weights
                .iter()
                .map(decode_target_weight)
                .collect::<Result<Vec<_>>>()?;
            let reason = expect_string(record_field(&fields, "reason", context)?, context)?;
            PortfolioDecision::target_weights_unlisted_zero(universe, weights, reason)
        }
        _ => {
            return Err(Error::InvalidGuestOutput(
                "invalid on-rebalance decision".into(),
            ));
        }
    };
    decision.map_err(|error| Error::InvalidGuestOutput(error.to_string()))
}

fn decode_target_weight(value: &Val) -> Result<TargetWeight> {
    let context = "target weight";
    let fields = expect_record(value, context)?;
    let key = expect_string(record_field(&fields, "instrument-id", context)?, context)?;
    let instrument = key
        .parse::<OnlyInstrumentId>()
        .map_err(|error| Error::InvalidGuestOutput(error.to_string()))?;
    if instrument.to_string() != key {
        return Err(Error::InvalidGuestOutput(
            "target instrument must use canonical SYMBOL.VENUE".into(),
        ));
    }
    let weight = expect_string(record_field(&fields, "weight", context)?, context)?;
    Ok(TargetWeight {
        instrument,
        weight: parse_guest_domain_decimal(weight, context)?,
    })
}
