//! 准备验证只消费原窗口并检查回调输出，执行端口无下单和入账能力。
use super::*;
use onlyalpha_domain::{
    identifiers::OnlyInstrumentId,
    numeric::OnlyDecimal,
    strategy::{NamedFactor, OrderIntent, ReadonlyAccountState},
};
use onlyalpha_runtime::{
    Error as RuntimeError, EventOutcome, ExecutionPort, OnlyAlphaRuntime, StrategyPort, Submission,
    TradingEvent, TradingEventPort, TradingRunState, trading::callback::InstrumentCallback,
};
use onlyalpha_strategy::callback::{CallbackStrategy, DecisionTime};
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

struct ValidateCallback<'a> {
    callback: InstrumentCallback<'a>,
    target: &'a OnlyDecimal,
    rows: RefCell<Vec<Value>>,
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
        if decision.order_intent().is_some()
            || decision.quantity().is_some_and(|q| {
                (!q.is_zero() && q != self.target) || values.iter().any(|v| v.value().is_none())
            })
        {
            return Err(mismatch());
        }
        rows.push(json!([
            at.to_record(),
            values
                .iter()
                .map(|v| (v.name(), v.value().map(ToString::to_string)))
                .collect::<Vec<_>>(),
            decision.quantity().map(ToString::to_string),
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
        let panel = self.replay.panel();
        let [columns] = panel.instruments() else {
            return Err(Error::Invalid);
        };
        let n = panel.periods();
        let minima = self
            .factors
            .each_ref()
            .map(|f| f.expression.expr().minimum_observations());
        if !(2..=4).contains(&minima[0]) || minima[0] >= minima[1] || minima[1] > 4 || n < minima[1]
        {
            return Err(Error::Invalid);
        }
        let split = n / 2;
        let prefix = columns
            .iter()
            .map(|(name, cells)| (name.clone(), cells[..split].to_vec()))
            .collect();
        let mut vectors = Vec::new();
        for (factor, minimum) in self.factors.iter().zip(minima) {
            let expr = factor.expression.expr();
            let values = checked(expr.evaluate_vector(columns))?;
            if values.len() != n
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
            callback: checked(InstrumentCallback::new(&self.strategy, &self.factors))?,
            target: self.quantity.value(),
            rows: RefCell::new(Vec::with_capacity(n)),
        };
        let mut execution = ReadOnly(self.broker.initial_cash().amount());
        let runtime = checked(OnlyAlphaRuntime::new())?;
        let engine = || {
            runtime.trading_engine(
                panel.instrument_ids().to_vec(),
                self.factors.iter().map(|f| f.expression.clone()).collect(),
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
        let mut source = Prefix {
            replay: &mut request.replay,
            remaining: split,
        };
        let state = checked(first.run(&mut source, &strategy, &mut execution, &mut compare))?;
        if !matches!(state, TradingRunState::Drained) || first.events() != split as u64 {
            return Err(Error::RuleExecution);
        }
        let checkpoint = checked(first.checkpoint())?;
        let mut resumed = checked(engine())?;
        checked(resumed.restore_checkpoint(&checkpoint))?;
        if checked(resumed.checkpoint())? != checkpoint {
            return Err(Error::RuleExecution);
        }
        let state =
            checked(resumed.run(&mut request.replay, &strategy, &mut execution, &mut compare))?;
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
            "schema_version":1,"contract":"ONLYALPHA_BACKTEST_WINDOW_VALIDATION_V1",
            "observations":n,"minimum_observations":minima,"complete_rows":n+1-minima[1],
            "callback_count":rows.len(),"panel_sha256":panel.content_digest(),
            "strategy_fingerprint":self.strategy.definition().fingerprint(),
            "checkpoint_split":split,"checkpoint_sha256":digest(&checkpoint),
            "values_and_callbacks_sha256":digest(&Value::Array(rows)),
        }))
    }
}
