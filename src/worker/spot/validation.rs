//! 准备验证只消费原窗口并检查回调输出，执行端口无下单和入账能力。
use super::*;
use onlyalpha_calculation::factor_expr::{FactorExpr, Instruction};
use onlyalpha_domain::{
    enums::{OnlyOrderSide, OnlyTimeInForce},
    identifiers::OnlyInstrumentId,
    numeric::OnlyDecimal,
    strategy::{NamedFactor, OrderIntent, ReadonlyAccountState},
    trading::{OnlyPositionEffect, OnlyPositionMode, OnlyPositionSide},
};
use onlyalpha_operators::algebra::{Decimal, Operator};
use onlyalpha_runtime::{
    Error as RuntimeError, EventOutcome, ExecutionPort, OnlyAlphaRuntime, StrategyPort, Submission,
    TradingEvent, TradingEventPort, TradingRunState,
    trading::{
        backtest::{FrozenReplay, MinuteReplay},
        callback::{FrozenFactor, InstrumentCallback},
    },
};
use onlyalpha_strategy::callback::{
    CallbackStrategy, DecisionTime, InstrumentDecision, NativeInstrumentStrategy, StrategyParameter,
};
use sha2::{Digest, Sha256};
use std::{cell::RefCell, collections::BTreeMap};

type RuntimeResult<T> = std::result::Result<T, RuntimeError>;

fn mismatch() -> RuntimeError {
    RuntimeError("BACKTEST_PREPARATION_VALIDATION".into())
}

struct ReadOnly<'a>(&'a OnlyDecimal);

impl ExecutionPort for ReadOnly<'_> {
    fn account(&self, at: &OnlyTimestamp) -> RuntimeResult<ReadonlyAccountState> {
        ReadonlyAccountState::new(at.clone(), self.0.clone(), self.0.clone(), vec![])
            .map_err(|_| mismatch())
    }

    fn submit(&mut self, _: &OrderIntent, _: &OnlyTimestamp) -> RuntimeResult<Submission> {
        Err(mismatch())
    }

    fn observe_venue(&mut self, _: &onlyalpha_broker::Fact) -> RuntimeResult<()> {
        Err(mismatch())
    }
}

#[derive(Clone, Copy)]
enum Window<'a> {
    Average(&'a OnlyDecimal),
    MinuteAverage,
    ContractAverage,
    MinuteConditions,
    MinuteDual,
    MinuteThreshold,
    MinuteBlend,
    Minute,
}

// 与紧凑 JSON 数组逐字节一致，回调完成即释放当前记录。
struct CallbackRows {
    clock: onlyalpha_strategy::conditions::ConditionClock,
    previous: Option<onlyalpha_strategy::callback::StrategyFactors>,
    count: usize,
    hash: Sha256,
}

impl CallbackRows {
    fn new() -> Self {
        Self {
            count: 0,
            previous: None,
            clock: Default::default(),
            hash: Sha256::new_with_prefix(b"["),
        }
    }

    fn push(&mut self, row: Value) {
        if self.count > 0 {
            self.hash.update(b",");
        }
        self.hash.update(onlyalpha_json::compact_bytes(&row));
        self.count += 1;
    }

    fn finish(mut self) -> String {
        self.hash.update(b"]");
        onlyalpha_domain::execution_history::digest_hex(&self.hash.finalize())
    }
}

struct ValidateCallback<'a> {
    callback: InstrumentCallback<'a>,
    window: Window<'a>,
    rows: RefCell<CallbackRows>,
    basis: Option<(
        &'a onlyalpha_domain::market_rules::OnlyStaticLimitRules,
        RefCell<onlyalpha_runtime::trading::backtest::MinuteReplayCursor<'a>>,
    )>,
}

impl ValidateCallback<'_> {
    // 验证账户始终空仓，不合成成交来触发平仓分支。仅核对并记录实际返回的开仓意图。
    fn minute_action(
        &self,
        instrument: &OnlyInstrumentId,
        open: bool,
        decision: &InstrumentDecision,
        basis: Option<onlyalpha_strategy::limits::LimitBasis<'_>>,
        equity: &OnlyDecimal,
        atr: Option<&OnlyDecimal>,
    ) -> RuntimeResult<Value> {
        let params = self.callback.definition().params();
        if !open {
            if decision.quantity().is_some() || decision.order_intent().is_some() {
                return Err(mismatch());
            }
            return Ok(Value::Null);
        }
        let decimal = |name: &str| match params.get(name) {
            Some(StrategyParameter::Decimal(value)) => Ok(value),
            _ => Err(mismatch()),
        };
        let price = if let Some(offset) =
            onlyalpha_strategy::limits::CloseOffsets::from_params(params).map_err(|_| mismatch())?
        {
            offset
                .price(OnlyOrderSide::Buy, basis.ok_or_else(mismatch)?)
                .map_err(|_| mismatch())?
        } else {
            decimal("buy_limit")?.clone()
        };
        let policy = onlyalpha_strategy::management::Management::validate_plan(params)
            .map_err(|_| mismatch())?;
        if let Some(reason) = policy.entry_block(&price, atr).map_err(|_| mismatch())? {
            return if decision.reason() == reason
                && decision.quantity().is_none()
                && decision.order_intent().is_none()
            {
                Ok(Value::Null)
            } else {
                Err(mismatch())
            };
        }
        let mode = params
            .get("target_quantity")
            .or_else(|| params.get("quantity"))
            .ok_or_else(mismatch)?;
        let size = match mode {
            StrategyParameter::Decimal(q) => q.clone(),
            _ => {
                let rules = basis.and_then(|b| b.rules).ok_or_else(mismatch)?;
                mode.managed_size(
                    equity,
                    &price,
                    rules.quantity_step(),
                    rules.multiplier(),
                    policy,
                    atr,
                )
                .map_err(|_| mismatch())?
            }
        };
        if let Some(reason) = onlyalpha_strategy::sizing::opening_hold_reason(&size) {
            return if decision.reason() == reason
                && decision.quantity().is_none()
                && decision.order_intent().is_none()
            {
                Ok(Value::Null)
            } else {
                Err(mismatch())
            };
        }
        if matches!(
            decision.reason(),
            "size-below-step" | "size-out-of-range" | "atr-not-ready" | "invalid-stop-distance"
        ) {
            return Err(mismatch());
        }
        if let Some(target) = decision.quantity() {
            if !params.contains_key("target_quantity") || target != &size {
                return Err(mismatch());
            }
            return Ok(json!(target.to_string()));
        }
        let order = decision.order_intent().ok_or_else(mismatch)?;
        let execution = order.execution_intent().ok_or_else(mismatch)?;
        let quantity = order.contract_quantity().ok_or_else(mismatch)?;
        let limit = order.limit_price().ok_or_else(mismatch)?;
        if order.instrument() != instrument
            || order.side() != OnlyOrderSide::Buy
            || order.time_in_force() != OnlyTimeInForce::Gtc
            || execution.position_effect() != OnlyPositionEffect::Open
            || execution.position_side() != OnlyPositionSide::Long
            || execution.position_mode() != OnlyPositionMode::Netting
            || !params.contains_key("quantity")
            || quantity != &size
            || *limit != price
        {
            return Err(mismatch());
        }
        Ok(
            json!({"instrument":instrument.to_record(),"execution":execution.to_record(),
            "quantity":quantity.to_string(),"limit":limit.to_string(),"time_in_force":order.time_in_force().as_str()}),
        )
    }
}

impl StrategyPort for ValidateCallback<'_> {
    fn decide(
        &self,
        instrument: &OnlyInstrumentId,
        values: &[NamedFactor],
        account: &ReadonlyAccountState,
    ) -> RuntimeResult<Vec<OrderIntent>> {
        let mut rows = self.rows.borrow_mut();
        let factors = self.callback.factor_values(values, rows.count + 1)?;
        let at = account.timestamp();
        let price = if let Some((tick, cursor)) = &self.basis {
            let mut cursor = cursor.borrow_mut();
            let input = cursor.get(rows.count)?;
            if &input.visible_ns() != at.unix_nanos() {
                return Err(mismatch());
            }
            Some((input.bar().close().value().clone(), *tick))
        } else {
            None
        };
        let basis = price
            .as_ref()
            .map(|(close, rules)| onlyalpha_strategy::limits::LimitBasis {
                close,
                tick: rules.price_tick(),
                rules: Some(rules),
            });
        let decision = self.callback.on_bar_with_limits(
            DecisionTime {
                as_of: at,
                visible_until: at,
                calendar_version: &self.callback.definition().input().calendar_version,
            },
            instrument,
            &factors,
            account,
            &[],
            basis,
        )?;
        let atr = if onlyalpha_strategy::management::Management::parse(
            self.callback.definition().params(),
        )
        .map_err(|_| mismatch())?
        .uses_atr()
        {
            factors.get("atr").map_err(|_| mismatch())?
        } else {
            None
        };
        let size_hold = matches!(
            decision.reason(),
            "size-below-step" | "size-out-of-range" | "atr-not-ready" | "invalid-stop-distance"
        );
        let action = match self.window {
            Window::Average(target) => {
                if decision.order_intent().is_some()
                    || decision.quantity().is_some_and(|q| {
                        (!q.is_zero() && q != target) || values.iter().any(|v| v.value().is_none())
                    })
                {
                    return Err(mismatch());
                }
                json!(decision.quantity().map(ToString::to_string))
            }
            Window::MinuteAverage => {
                let [fast, slow] = values else {
                    return Err(mismatch());
                };
                match fast.value().zip(slow.value()) {
                    Some((a, b)) if a > b => self.minute_action(
                        instrument,
                        true,
                        &decision,
                        basis,
                        account.total_equity(),
                        atr,
                    )?,
                    Some((a, b))
                        if a < b && decision.quantity().is_some_and(OnlyDecimal::is_zero) =>
                    {
                        json!("0")
                    }
                    Some((a, b)) if a != b => return Err(mismatch()),
                    _ => self.minute_action(
                        instrument,
                        false,
                        &decision,
                        basis,
                        account.total_equity(),
                        atr,
                    )?,
                }
            }
            Window::Minute => {
                let Some(StrategyParameter::Integer(open)) =
                    self.callback.definition().params().get("open_at_ns")
                else {
                    return Err(mismatch());
                };
                self.minute_action(
                    instrument,
                    at == &OnlyTimestamp::from_unix_nanos((*open).into()),
                    &decision,
                    basis,
                    account.total_equity(),
                    atr,
                )?
            }
            Window::ContractAverage => {
                let [fast, slow] = values else {
                    return Err(mismatch());
                };
                let open = fast
                    .value()
                    .zip(slow.value())
                    .is_some_and(|(fast, slow)| fast > slow);
                if !(open && size_hold)
                    && decision.reason() != if open { "average-open" } else { "average-hold" }
                {
                    return Err(mismatch());
                }
                self.minute_action(
                    instrument,
                    open,
                    &decision,
                    basis,
                    account.total_equity(),
                    atr,
                )?
            }
            Window::MinuteConditions => {
                let plan =
                    onlyalpha_strategy::conditions::plan(self.callback.definition().params())
                        .map_err(|_| mismatch())?;
                let state = &mut *rows;
                let open = state
                    .clock
                    .advance(plan, &factors, state.previous.as_ref(), false, false)
                    .map_err(|_| mismatch())?
                    .triggers
                    .0;
                if !(open && size_hold)
                    && decision.reason()
                        != if open {
                            "condition-open"
                        } else {
                            "condition-hold"
                        }
                {
                    return Err(mismatch());
                }
                rows.previous = Some(factors.clone());
                self.minute_action(
                    instrument,
                    open,
                    &decision,
                    basis,
                    account.total_equity(),
                    atr,
                )?
            }
            Window::MinuteDual => {
                let [entry, exit] = values else {
                    return Err(mismatch());
                };
                let bounds = onlyalpha_strategy::weighted::DualSignals::new(
                    self.callback.definition().params(),
                )
                .map_err(|_| mismatch())?;
                let open = bounds.triggers(entry.value(), exit.value()).0;
                if !(open && size_hold)
                    && decision.reason() != if open { "dual-open" } else { "dual-hold" }
                {
                    return Err(mismatch());
                }
                self.minute_action(
                    instrument,
                    open,
                    &decision,
                    basis,
                    account.total_equity(),
                    atr,
                )?
            }
            Window::MinuteThreshold => {
                let [signal] = values else {
                    return Err(mismatch());
                };
                let bounds =
                    onlyalpha_strategy::weighted::thresholds(self.callback.definition().params())
                        .map_err(|_| mismatch())?;
                let open = signal.value().is_some_and(|v| {
                    if bounds.reverse {
                        v < bounds.open
                    } else {
                        v > bounds.open
                    }
                });
                if !(open && size_hold)
                    && decision.reason()
                        != if open {
                            "threshold-open"
                        } else {
                            "threshold-hold"
                        }
                {
                    return Err(mismatch());
                }
                self.minute_action(
                    instrument,
                    open,
                    &decision,
                    basis,
                    account.total_equity(),
                    atr,
                )?
            }
            Window::MinuteBlend => {
                let signals = values
                    .iter()
                    .map(|value| (value.name().to_owned(), value.value().cloned()))
                    .collect();
                let signal =
                    crate::admission::blend_value(self.callback.definition().params(), &signals)
                        .map_err(|_| mismatch())?;
                let bounds = onlyalpha_strategy::weighted::blend_thresholds(
                    self.callback.definition().params(),
                )
                .map_err(|_| mismatch())?;
                let open = signal.is_some_and(|v| match bounds {
                    Some(b) if b.reverse => &v < b.open,
                    Some(b) => &v > b.open,
                    None => !v.is_zero() && !v.is_negative(),
                });
                if !(open && size_hold)
                    && decision.reason() != if open { "blend-open" } else { "blend-hold" }
                {
                    return Err(mismatch());
                }
                self.minute_action(
                    instrument,
                    open,
                    &decision,
                    basis,
                    account.total_equity(),
                    atr,
                )?
            }
        };
        rows.push(json!([
            at.to_record(),
            values
                .iter()
                .map(|v| (v.name(), v.value().map(ToString::to_string)))
                .collect::<Vec<_>>(),
            action,
            decision.reason()
        ]));
        Ok(Vec::new())
    }
}

struct Prefix<'a> {
    replay: &'a mut dyn TradingEventPort,
    remaining: usize,
}

impl TradingEventPort for Prefix<'_> {
    fn next_event(&mut self) -> RuntimeResult<Option<TradingEvent>> {
        if self.remaining == 0 {
            return Ok(None);
        }
        self.remaining -= 1;
        self.replay.next_event()
    }
}

impl Run {
    pub(super) fn validate(&self, policy: &SpotPolicy) -> Result<Value> {
        let bound = self.bound(policy)?;
        let mut request = checked(bound.request(&self.factors))?;
        validate_window(
            &self.replay,
            &mut request.replay,
            &self.strategy,
            &self.factors,
            self.broker.initial_cash().amount(),
            Window::Average(self.quantity.value()),
            None,
        )
    }
}

pub(crate) fn validate_minute(
    replay: &dyn MinuteReplay,
    strategy: &NativeInstrumentStrategy,
    factors: &[FrozenFactor],
    initial_cash: &OnlyDecimal,
    model: &Value,
) -> Result<Value> {
    let mut source = checked(replay.verification_replay())?;
    let params = strategy.definition().params();
    let rules = if params.contains_key("buy_offset_bps")
        || params.values().any(StrategyParameter::dynamic_size)
    {
        Some(checked(
            onlyalpha_domain::market_rules::OnlyStaticLimitRules::from_record(
                &model["limit_rules"],
            ),
        )?)
    } else {
        None
    };
    validate_window(
        replay,
        &mut source,
        strategy,
        factors,
        initial_cash,
        if strategy
            .definition()
            .params()
            .keys()
            .any(|k| k.starts_with("weight_q18_"))
        {
            Window::MinuteBlend
        } else if strategy.definition().params().contains_key("conditions") {
            Window::MinuteConditions
        } else if strategy
            .definition()
            .params()
            .contains_key("entry_direction")
        {
            Window::MinuteDual
        } else if strategy
            .definition()
            .params()
            .contains_key("open_threshold")
        {
            Window::MinuteThreshold
        } else if factors.len() == 2 && strategy.definition().params().contains_key("quantity") {
            Window::ContractAverage
        } else if factors.len() == 2 {
            Window::MinuteAverage
        } else {
            Window::Minute
        },
        rules.as_ref(),
    )
}

// 滚动窗口重算上页尾部，递推和累计图按原始精度延续向量状态。
#[derive(Clone)]
struct FactorPages<'a> {
    expr: &'a FactorExpr,
    continuous: Option<onlyalpha_calculation::factor_expr::VectorPages>,
}

impl<'a> FactorPages<'a> {
    fn new(expr: &'a FactorExpr) -> Result<Self> {
        let recursive=expr.instructions().iter().any(|i| matches!(i,Instruction::Op{kernel,..} if matches!(kernel.operator(),Operator::ExponentialFilter|Operator::WilderFilter|Operator::SignedAccumulation|Operator::CumSum|Operator::ExactRollingStd)));
        let continuous = recursive
            .then(|| checked(expr.vector_pages()))
            .transpose()?;
        Ok(Self { expr, continuous })
    }

    fn overlap(&self) -> usize {
        if self.continuous.is_some() {
            0
        } else {
            self.expr.minimum_observations().saturating_sub(1)
        }
    }

    fn evaluate(
        &mut self,
        columns: &PriceColumns,
        range: std::ops::Range<usize>,
    ) -> RuntimeResult<Vec<Option<Decimal>>> {
        let slice = |field: &str| {
            columns
                .get(field)
                .and_then(|col| col.get(range.clone()))
                .ok_or_else(mismatch)
        };
        let mut inputs = BTreeMap::new();
        for field in self.expr.inputs() {
            inputs.insert(field.clone(), slice(field)?.to_vec());
        }
        match &mut self.continuous {
            Some(pages) => pages.evaluate(&inputs),
            None => self.expr.evaluate_vector(&inputs),
        }
        .map_err(|_| mismatch())
    }
}

type PriceColumns = BTreeMap<String, Vec<Option<Decimal>>>;

fn window_values(
    expr: &FactorExpr,
    columns: &PriceColumns,
    window: Window<'_>,
    through: usize,
) -> Result<Vec<Option<Decimal>>> {
    if matches!(window, Window::Average(_)) {
        let prefix = columns
            .iter()
            .map(|(name, cells)| (name.clone(), cells[..through].to_vec()))
            .collect();
        return checked(expr.evaluate_vector(&prefix));
    }
    let mut pages = FactorPages::new(expr)?;
    let mut values = Vec::with_capacity(through);
    for begin in (0..through).step_by(1440) {
        let end = through.min(begin + 1440);
        let from = begin.saturating_sub(pages.overlap());
        let evaluated = checked(pages.evaluate(columns, from..end))?;
        if evaluated.len() != end - from {
            return Err(Error::RuleExecution);
        }
        values.extend(evaluated.into_iter().skip(begin - from));
    }
    Ok(values)
}

#[test]
fn minute_capacity_rolling_vector_retains_the_previous_close_prefix() {
    use onlyalpha_operators::algebra::{Decimal, MAX_CELLS};
    let mean = onlyalpha_calculation::factor_expr::FactorExpr::compile("Mean($close, 20)").unwrap();
    let n = MAX_CELLS + 1;
    // 仅检验向量预算，稀疏列中插入两个独立的完整窗口，不做历史回测。
    let mut close = vec![None; n];
    for end in [1441, n] {
        close[end - 20..end].fill(Some(Decimal::from(1)));
        close[end - 1] = Some(Decimal::from(21));
    }
    let columns = std::collections::BTreeMap::from([("close".into(), close)]);
    let values = window_values(&mean, &columns, Window::MinuteAverage, n).unwrap();
    assert_eq!(values.len(), n);
    assert_eq!(values[1439], None);
    assert_eq!(values[1440], Some(Decimal::from(2)));
    assert_eq!(values[n - 1], Some(Decimal::from(2)));
    assert_eq!(values.iter().flatten().count(), 2);
}

// 跨页保留各输入列的必要尾部。检查点落在页内时另外验证截断前缀。
fn factor_page(
    history: &mut PriceColumns,
    size: usize,
    pages: &mut [FactorPages<'_>],
    first: usize,
    split: usize,
) -> RuntimeResult<Vec<Vec<Option<Decimal>>>> {
    let end = history.values().next().ok_or_else(mismatch)?.len();
    let retained = end.checked_sub(size).ok_or_else(mismatch)?;
    let prefix = split.saturating_sub(first);
    let mut vectors = Vec::with_capacity(pages.len());
    let mut keep = 0;
    for page in pages {
        let minimum = page.expr.minimum_observations();
        let warmup = page.overlap();
        keep = keep.max(warmup);
        let before = first.min(warmup);
        let start = retained.checked_sub(before).ok_or_else(mismatch)?;
        let partial = (prefix > 0 && prefix < size)
            .then(|| page.clone().evaluate(history, start..retained + prefix))
            .transpose()?;
        let values = page.evaluate(history, start..end)?;
        if values.len() != end - start
            || (page.expr.canonical() == "$close"
                && history.get("close").and_then(|v| v.get(start..end)) != Some(values.as_slice()))
            || partial.is_some_and(|v| v != values[..before + prefix])
        {
            return Err(mismatch());
        }
        let current = values.into_iter().skip(before).collect::<Vec<_>>();
        if current
            .iter()
            .enumerate()
            .any(|(i, cell)| cell.is_some() != (first + i + 1 >= minimum))
        {
            return Err(mismatch());
        }
        vectors.push(current);
    }
    for column in history.values_mut() {
        column.drain(..end.saturating_sub(keep));
    }
    Ok(vectors)
}

#[test]
fn callback_digest_preserves_compact_array_bytes() {
    let rows = [
        json!([1, null, "收盘"]),
        json!({"reason":"a\\b","values":["1.00","2"]}),
    ];
    let mut sink = CallbackRows::new();
    for row in &rows {
        sink.push(row.clone());
    }
    assert_eq!(
        sink.finish(),
        onlyalpha_domain::execution_history::record_digest(&json!(rows))
    );
}

fn validate_window(
    replay: &dyn MinuteReplay,
    source: &mut FrozenReplay<'_>,
    native: &NativeInstrumentStrategy,
    factors: &[FrozenFactor],
    initial_cash: &OnlyDecimal,
    window: Window<'_>,
    tick: Option<&onlyalpha_domain::market_rules::OnlyStaticLimitRules>,
) -> Result<Value> {
    let n = replay.len();
    let minima = factors
        .iter()
        .map(|f| f.expression.expr().minimum_observations())
        .collect::<Vec<_>>();
    let (contract, complete_after) = match (window, minima.as_slice()) {
        (Window::Average(_), [fast, slow])
            if 2 <= *fast && fast < slow && *slow <= 4 && n >= *slow =>
        {
            ("ONLYALPHA_BACKTEST_WINDOW_VALIDATION_V1", *slow)
        }
        (Window::MinuteAverage | Window::ContractAverage, [fast, slow])
            if n >= 3
                && fast < slow
                && n >= *slow
                && factors
                    .iter()
                    .all(|f| crate::factor_build::is_minute_average(f.expression.expr())) =>
        {
            ("ONLYALPHA_MINUTE_WINDOW_VALIDATION_V1", *slow)
        }
        (Window::MinuteThreshold, [minimum])
            if n >= 3 && (1..=n).contains(minimum) && factors[0].expression.name() == "signal" =>
        {
            ("ONLYALPHA_MINUTE_WINDOW_VALIDATION_V1", *minimum)
        }
        (Window::MinuteConditions, minima)
            if n >= 3
                && (1..=8).contains(&minima.len())
                && minima.iter().all(|m| (1..=n).contains(m)) =>
        {
            let rules = onlyalpha_strategy::conditions::plan(native.definition().params())
                .map_err(|_| Error::Invalid)?;
            let minimum = factors
                .iter()
                .zip(minima)
                .map(|(factor, n)| n + usize::from(rules.previous_for(factor.expression.name())))
                .max()
                .ok_or(Error::Invalid)?;
            if n < minimum {
                return Err(Error::Invalid);
            }
            ("ONLYALPHA_MINUTE_WINDOW_VALIDATION_V1", minimum)
        }
        (Window::MinuteDual, [a, b])
            if n >= 3
                && (1..=n).contains(a)
                && (1..=n).contains(b)
                && factors[0].expression.name() == "entry_signal"
                && factors[1].expression.name() == "exit_signal" =>
        {
            ("ONLYALPHA_MINUTE_WINDOW_VALIDATION_V1", *a.max(b))
        }
        (Window::MinuteBlend, minima)
            if n >= 3
                && (2..=8).contains(&minima.len())
                && minima.iter().all(|m| (1..=n).contains(m)) =>
        {
            (
                "ONLYALPHA_MINUTE_WINDOW_VALIDATION_V1",
                *minima.iter().max().ok_or(Error::Invalid)?,
            )
        }
        (Window::Minute, [1])
            if n >= 3
                && factors[0].expression.name() == "close"
                && factors[0].expression.expr().canonical() == "$close" =>
        {
            ("ONLYALPHA_MINUTE_WINDOW_VALIDATION_V1", 1)
        }
        _ => return Err(Error::Invalid),
    };
    let split = n / 2;
    let mut vectors = Vec::new();
    let mut cursor = replay.cursor();
    let paged = match replay.flat() {
        Ok(flat) => {
            let [columns] = flat.panel().instruments() else {
                return Err(Error::Invalid);
            };
            for (factor, &minimum) in factors.iter().zip(&minima) {
                let expr = factor.expression.expr();
                let evaluate = |through| window_values(expr, columns, window, through);
                let values = evaluate(n)?;
                if values.len() != n
                    || (matches!(window, Window::Minute) && columns.get("close") != Some(&values))
                    || values
                        .iter()
                        .enumerate()
                        .any(|(i, value)| value.is_some() != (i + 1 >= minimum))
                    || evaluate(split)? != values[..split]
                {
                    return Err(Error::RuleExecution);
                }
                vectors.push(values);
            }
            false
        }
        Err(_)
            if matches!(
                window,
                Window::Minute
                    | Window::MinuteBlend
                    | Window::MinuteThreshold
                    | Window::MinuteDual
                    | Window::MinuteConditions
                    | Window::ContractAverage
            ) =>
        {
            true
        }
        Err(_) => return Err(Error::Invalid),
    };
    let strategy = ValidateCallback {
        basis: tick.map(|tick| (tick, RefCell::new(replay.cursor()))),
        callback: checked(InstrumentCallback::new(native, factors))?,
        window,
        rows: RefCell::new(CallbackRows::new()),
    };
    let mut execution = ReadOnly(initial_cash);
    let runtime = checked(OnlyAlphaRuntime::new())?;
    let engine = || {
        runtime.trading_engine(
            vec![replay.instrument_id().clone()],
            factors.iter().map(|f| f.expression.clone()).collect(),
        )
    };
    let mut row = 0;
    let mut offset = 0;
    let mut history: PriceColumns = factors
        .iter()
        .flat_map(|factor| factor.expression.expr().inputs())
        .map(|field| (field.clone(), Vec::new()))
        .collect();
    let mut pages = factors
        .iter()
        .map(|f| FactorPages::new(f.expression.expr()))
        .collect::<Result<Vec<_>>>()?;
    let mut compare = |_: &TradingEvent, outcome: EventOutcome| {
        let EventOutcome::Market(outcome) = outcome else {
            return Err(mismatch());
        };
        let [values] = outcome.values() else {
            return Err(mismatch());
        };
        if paged && row % 1440 == 0 {
            offset = row;
            let end = n.min(row + 1440);
            for index in row..end {
                let input = cursor.get(index)?;
                let bar = input.bar();
                for (field, values) in &mut history {
                    let price = match field.as_str() {
                        "volume" => {
                            values.push(Some(bar.volume().value().as_big_decimal().clone()));
                            continue;
                        }
                        "open" => bar.open(),
                        "high" => bar.high(),
                        "low" => bar.low(),
                        "close" => bar.close(),
                        _ => return Err(mismatch()),
                    };
                    values.push(Some(price.value().as_big_decimal().clone()));
                }
            }
            vectors = factor_page(&mut history, end - row, &mut pages, row, split)?;
        }
        if replay.index_of(outcome.timestamp()) != Some(row)
            || values.len() != vectors.len()
            || vectors
                .iter()
                .zip(values)
                .any(|(column, value)| column.get(row - offset) != Some(value))
            || !outcome.intents().is_empty()
            || !outcome.facts().is_empty()
            || outcome.decision_block().is_some()
        {
            return Err(mismatch());
        }
        row += 1;
        Ok(())
    };
    let mut first = checked(engine())?;
    let mut head = Prefix {
        replay: source,
        remaining: split,
    };
    let state = checked(first.run(&mut head, &strategy, &mut execution, &mut compare))?;
    if !matches!(state, TradingRunState::Drained) || first.events() != split as u64 {
        return Err(Error::RuleExecution);
    }
    let checkpoint = checked(first.checkpoint())?;
    let mut resumed = checked(engine())?;
    checked(resumed.restore_checkpoint(&checkpoint))?;
    if checked(resumed.checkpoint())? != checkpoint {
        return Err(Error::RuleExecution);
    }
    let state = checked(resumed.run(source, &strategy, &mut execution, &mut compare))?;
    let rows = strategy.rows.into_inner();
    if !matches!(state, TradingRunState::Drained)
        || row != n
        || rows.count != n
        || resumed.events() != n as u64
    {
        return Err(Error::RuleExecution);
    }
    let digest = onlyalpha_domain::execution_history::record_digest;
    Ok(json!({
        "schema_version":1,"contract":contract,
        "observations":n,"minimum_observations":minima,"complete_rows":n+1-complete_after,
        "callback_count":rows.count,"panel_sha256":replay.panel_content_digest(),
        "strategy_fingerprint":native.definition().fingerprint(),
        "checkpoint_split":split,"checkpoint_sha256":digest(&checkpoint),
        "values_and_callbacks_sha256":rows.finish(),
    }))
}
