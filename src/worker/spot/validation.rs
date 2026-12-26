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
        backtest::FrozenReplay,
        callback::{FrozenFactor, InstrumentCallback},
    },
};
use onlyalpha_strategy::callback::{
    CallbackStrategy, DecisionTime, InstrumentDecision, NativeInstrumentStrategy, StrategyParameter,
};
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
    Minute,
}

struct ValidateCallback<'a> {
    callback: InstrumentCallback<'a>,
    window: Window<'a>,
    rows: RefCell<Vec<Value>>,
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
        let factors = self.callback.factor_values(values, rows.len() + 1)?;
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
    replay: &SingleInstrumentReplay,
    strategy: &NativeInstrumentStrategy,
    factors: &[FrozenFactor; 1],
    initial_cash: &OnlyDecimal,
) -> Result<Value> {
    let panel = replay.panel();
    let mut source = checked(FrozenReplay::new(
        panel,
        panel.snapshot(),
        panel.content_digest(),
    ))?;
    validate_window(
        replay,
        &mut source,
        strategy,
        factors,
        initial_cash,
        Window::Minute,
    )
}

fn validate_window(
    replay: &SingleInstrumentReplay,
    source: &mut FrozenReplay<'_>,
    native: &NativeInstrumentStrategy,
    factors: &[FrozenFactor],
    initial_cash: &OnlyDecimal,
    window: Window<'_>,
) -> Result<Value> {
    let panel = replay.panel();
    let [columns] = panel.instruments() else {
        return Err(Error::Invalid);
    };
    let n = panel.periods();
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
        (Window::Minute, [1])
            if n == 1440
                && factors[0].expression.name() == "close"
                && factors[0].expression.expr().canonical() == "$close" =>
        {
            ("ONLYALPHA_MINUTE_WINDOW_VALIDATION_V1", 1)
        }
        _ => return Err(Error::Invalid),
    };
    let split = n / 2;
    let prefix = columns
        .iter()
        .map(|(name, cells)| (name.clone(), cells[..split].to_vec()))
        .collect();
    let mut vectors = Vec::new();
    for (factor, &minimum) in factors.iter().zip(&minima) {
        let expr = factor.expression.expr();
        let values = checked(expr.evaluate_vector(columns))?;
        if values.len() != n
            || (matches!(window, Window::Minute) && columns.get("close") != Some(&values))
            || values
                .iter()
                .enumerate()
                .any(|(i, value)| value.is_some() != (i + 1 >= minimum))
            || checked(expr.evaluate_vector(&prefix))? != values[..split]
        {
            return Err(Error::RuleExecution);
        }
        vectors.push(values);
    }
    let strategy = ValidateCallback {
        callback: checked(InstrumentCallback::new(native, factors))?,
        window,
        rows: RefCell::new(Vec::with_capacity(n)),
    };
    let mut execution = ReadOnly(initial_cash);
    let runtime = checked(OnlyAlphaRuntime::new())?;
    let engine = || {
        runtime.trading_engine(
            panel.instrument_ids().to_vec(),
            factors.iter().map(|f| f.expression.clone()).collect(),
        )
    };
    let mut row = 0;
    let mut compare = |_: &TradingEvent, outcome: EventOutcome| {
        let EventOutcome::Market(outcome) = outcome else {
            return Err(mismatch());
        };
        let [values] = outcome.values() else {
            return Err(mismatch());
        };
        if panel.timestamps().get(row) != Some(outcome.timestamp())
            || values.len() != vectors.len()
            || vectors
                .iter()
                .zip(values)
                .any(|(column, value)| column.get(row) != Some(value))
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
        || rows.len() != n
        || resumed.events() != n as u64
    {
        return Err(Error::RuleExecution);
    }
    let digest = |record: &Value| sha256_hex(&onlyalpha_json::compact_bytes(record));
    Ok(json!({
        "schema_version":1,"contract":contract,
        "observations":n,"minimum_observations":minima,"complete_rows":n+1-complete_after,
        "callback_count":rows.len(),"panel_sha256":panel.content_digest(),
        "strategy_fingerprint":native.definition().fingerprint(),
        "checkpoint_split":split,"checkpoint_sha256":digest(&checkpoint),
        "values_and_callbacks_sha256":digest(&Value::Array(rows)),
    }))
}
