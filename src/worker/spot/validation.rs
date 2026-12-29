//! 准备验证只消费原窗口并检查回调输出，执行端口无下单和入账能力。
use super::*;
use onlyalpha_domain::{
    enums::{OnlyOrderSide, OnlyTimeInForce},
    identifiers::OnlyInstrumentId,
    numeric::OnlyDecimal,
    strategy::{NamedFactor, OrderIntent, ReadonlyAccountState},
    trading::{OnlyPositionEffect, OnlyPositionMode, OnlyPositionSide},
};
use onlyalpha_runtime::{
    Error as RuntimeError, EventOutcome, ExecutionPort, OnlyAlphaRuntime, StrategyPort, Submission,
    TradingEvent, TradingEventPort, TradingRunState,
    trading::{
        backtest::{FrozenReplay, MinuteReplay, MinuteReplayCursor},
        callback::{FrozenFactor, InstrumentCallback},
    },
};
use onlyalpha_strategy::callback::{
    CallbackStrategy, DecisionTime, InstrumentDecision, NativeInstrumentStrategy, StrategyParameter,
};
use sha2::{Digest, Sha256};
use std::cell::RefCell;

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
    MinuteAverage(&'a OnlyDecimal),
    Minute,
}

// 与紧凑 JSON 数组逐字节一致，回调完成即释放当前记录。
struct CallbackRows {
    count: usize,
    hash: Sha256,
}

impl CallbackRows {
    fn new() -> Self {
        Self {
            count: 0,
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
}

impl ValidateCallback<'_> {
    // 验证账户始终空仓，不合成成交来触发平仓分支。仅核对并记录实际返回的开仓意图。
    fn minute_action(
        &self,
        instrument: &OnlyInstrumentId,
        at: &OnlyTimestamp,
        decision: &InstrumentDecision,
    ) -> RuntimeResult<Value> {
        let params = self.callback.definition().params();
        let Some(StrategyParameter::Integer(open)) = params.get("open_at_ns") else {
            return Err(mismatch());
        };
        if at != &OnlyTimestamp::from_unix_nanos((*open).into()) {
            if decision.quantity().is_some() || decision.order_intent().is_some() {
                return Err(mismatch());
            }
            return Ok(Value::Null);
        }
        let decimal = |name: &str| match params.get(name) {
            Some(StrategyParameter::Decimal(value)) => Ok(value),
            _ => Err(mismatch()),
        };
        if let Some(target) = decision.quantity() {
            if target != decimal("target_quantity")? {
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
            || quantity != decimal("quantity")?
            || limit != decimal("buy_limit")?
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
        let decision = self.callback.on_bar(
            DecisionTime {
                as_of: at,
                visible_until: at,
                calendar_version: &self.callback.definition().input().calendar_version,
            },
            instrument,
            &factors,
            account,
            &[],
        )?;
        let action = match self.window {
            Window::Average(target) | Window::MinuteAverage(target) => {
                if decision.order_intent().is_some()
                    || decision.quantity().is_some_and(|q| {
                        (!q.is_zero() && q != target) || values.iter().any(|v| v.value().is_none())
                    })
                {
                    return Err(mismatch());
                }
                json!(decision.quantity().map(ToString::to_string))
            }
            Window::Minute => self.minute_action(instrument, at, &decision)?,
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
        )
    }
}

pub(crate) fn validate_minute(
    replay: &dyn MinuteReplay,
    strategy: &NativeInstrumentStrategy,
    factors: &[FrozenFactor],
    initial_cash: &OnlyDecimal,
) -> Result<Value> {
    let mut source = checked(replay.verification_replay())?;
    validate_window(
        replay,
        &mut source,
        strategy,
        factors,
        initial_cash,
        if factors.len() == 2 {
            let Some(StrategyParameter::Decimal(q)) =
                strategy.definition().params().get("target_quantity")
            else {
                return Err(Error::Invalid);
            };
            Window::MinuteAverage(q)
        } else {
            Window::Minute
        },
    )
}

fn window_values(
    expr: &onlyalpha_calculation::factor_expr::FactorExpr,
    columns: &std::collections::BTreeMap<
        String,
        Vec<Option<onlyalpha_operators::algebra::Decimal>>,
    >,
    window: Window<'_>,
    through: usize,
) -> Result<Vec<Option<onlyalpha_operators::algebra::Decimal>>> {
    // 分页仅用于已验证的 $close 和单层收盘均线。每页只重算其首个输出所需的过去输入。
    let width = match window {
        Window::Average(_) => through.max(1),
        Window::Minute | Window::MinuteAverage(_) => 1440,
    };
    let overlap = expr.minimum_observations().saturating_sub(1);
    let mut values = Vec::with_capacity(through);
    for begin in (0..through).step_by(width) {
        let end = through.min(begin + width);
        let from = begin.saturating_sub(overlap);
        let page = columns
            .iter()
            .map(|(name, cells)| (name.clone(), cells[from..end].to_vec()))
            .collect();
        let evaluated = checked(expr.evaluate_vector(&page))?;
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
    let target = "1".parse().unwrap();
    let values = window_values(&mean, &columns, Window::MinuteAverage(&target), n).unwrap();
    assert_eq!(values.len(), n);
    assert_eq!(values[1439], None);
    assert_eq!(values[1440], Some(Decimal::from(2)));
    assert_eq!(values[n - 1], Some(Decimal::from(2)));
    assert_eq!(values.iter().flatten().count(), 2);
}

// 此分支仅允许已验证的单列 $close。独立重开原柱做向量核对，
// 检查点切在页内时仍单独计算截断前缀。
fn close_page(
    cursor: &mut MinuteReplayCursor<'_>,
    factor: &FrozenFactor,
    first: usize,
    count: usize,
    split: usize,
) -> RuntimeResult<Vec<Option<onlyalpha_operators::algebra::Decimal>>> {
    let end = (first + 1440).min(count);
    let close = (first..end)
        .map(|index| {
            let raw = cursor.get(index)?.bar().close().value();
            Ok(Some(raw.to_string().parse().map_err(|_| mismatch())?))
        })
        .collect::<RuntimeResult<Vec<_>>>()?;
    let columns = std::collections::BTreeMap::from([("close".into(), close)]);
    let evaluate = |through| {
        window_values(factor.expression.expr(), &columns, Window::Minute, through)
            .map_err(|_| mismatch())
    };
    let values = evaluate(end - first)?;
    let prefix = split.saturating_sub(first).min(values.len());
    if columns.get("close") != Some(&values)
        || (prefix > 0 && evaluate(prefix)? != values[..prefix])
    {
        return Err(mismatch());
    }
    Ok(values)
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
        (Window::MinuteAverage(_), [fast, slow])
            if n >= 3
                && fast < slow
                && n >= *slow
                && factors
                    .iter()
                    .all(|f| crate::factor_build::is_close_mean(f.expression.expr())) =>
        {
            ("ONLYALPHA_MINUTE_WINDOW_VALIDATION_V1", *slow)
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
        Err(_) if matches!(window, Window::Minute) => true,
        Err(_) => return Err(Error::Invalid),
    };
    let strategy = ValidateCallback {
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
    let mut compare = |_: &TradingEvent, outcome: EventOutcome| {
        let EventOutcome::Market(outcome) = outcome else {
            return Err(mismatch());
        };
        let [values] = outcome.values() else {
            return Err(mismatch());
        };
        if paged && row % 1440 == 0 {
            offset = row;
            vectors.clear();
            vectors.push(close_page(&mut cursor, &factors[0], row, n, split)?);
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
