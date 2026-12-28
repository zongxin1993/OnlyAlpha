use super::{
    EventOutcome, ExecutionPort, MarketBar, Result, StrategyPort, TradingCheckpointPosition,
    TradingEngine, TradingEvent, TradingEventPort, TradingRunError, TradingRunState, error,
    execution::{EconomicOwner, VirtualExecution, VirtualVenue},
};
use crate::{RunConfiguration, durability::TradingBinding};
use onlyalpha_broker::Scope;
use onlyalpha_calculation::factor_expr::BoundFactorGroup;
use serde_json::Value;

type NextEvent = std::result::Result<Option<TradingEvent>, TradingRunError>;
type ReadEvent<P, S, E> = fn(&mut P, &TradingEngine, &S, &mut E) -> NextEvent;

pub(super) enum FactorCheckpointRecovery {
    FiniteReplay,
    HostPositioned,
}

pub struct TradingTask<P, S, E> {
    engine: TradingEngine,
    source: P,
    strategy: S,
    execution: E,
    warmup: u64,
    checkpoint_recovery: FactorCheckpointRecovery,
    read: ReadEvent<P, S, E>,
}

impl<P, S: StrategyPort, E: ExecutionPort> TradingTask<P, S, E> {
    pub(super) fn new(
        engine: TradingEngine,
        source: P,
        strategy: S,
        execution: E,
        warmup: u64,
        checkpoint_recovery: FactorCheckpointRecovery,
        read: ReadEvent<P, S, E>,
    ) -> Self {
        Self {
            engine,
            source,
            strategy,
            execution,
            warmup,
            checkpoint_recovery,
            read,
        }
    }

    pub fn engine(&self) -> &TradingEngine {
        &self.engine
    }
    pub fn source(&self) -> &P {
        &self.source
    }
    pub fn execution(&self) -> &E {
        &self.execution
    }

    /// 恢复 SIM／LIVE 的因子状态。宿主按原任务绑定校验可信证据，并将事件源和执行端口定位至同一输入位置。
    /// 有限回测返回 `TRADING_CHECKPOINT_FINITE_REPLAY_REQUIRED`，由宿主从冻结输入重放。
    pub fn restore_group_checkpoint(
        &mut self,
        record: &Value,
        expected_group: &BoundFactorGroup,
        expected_position: &TradingCheckpointPosition,
        trusted_digest: &str,
    ) -> Result<()> {
        if self.execution.requires_durable_input() {
            return Err(error("TRADING_CHECKPOINT_DURABLE_RECOVERY_REQUIRED"));
        }
        if matches!(
            self.checkpoint_recovery,
            FactorCheckpointRecovery::FiniteReplay
        ) {
            return Err(error("TRADING_CHECKPOINT_FINITE_REPLAY_REQUIRED"));
        }
        self.engine.restore_group_checkpoint(
            record,
            expected_group,
            expected_position,
            trusted_digest,
        )
    }

    pub fn into_parts(self) -> (TradingEngine, P, S, E) {
        (self.engine, self.source, self.strategy, self.execution)
    }

    pub fn run(
        &mut self,
        consume: impl FnMut(&TradingEvent, EventOutcome) -> Result<()>,
    ) -> std::result::Result<TradingRunState, TradingRunError> {
        self.engine.drive(
            |engine, execution| (self.read)(&mut self.source, engine, &self.strategy, execution),
            &self.strategy,
            &mut self.execution,
            self.warmup,
            consume,
        )
    }

    // 仅由有限回放门面调用。读满一段时不再向原事件源取值，特别不能用 EOF
    // 通知模拟场所。策略、因子、时钟、未回报订单和账户仍属于同一任务。
    pub(super) fn market_segment(
        &mut self,
        rows: std::num::NonZeroUsize,
        consume: impl FnMut(&TradingEvent, EventOutcome) -> Result<()>,
    ) -> std::result::Result<Option<TradingRunState>, TradingRunError> {
        let mut remaining = rows.get();
        let mut paused = false;
        let state = self.engine.drive(
            |engine, execution| {
                if remaining == 0 {
                    paused = true;
                    return Ok(None);
                }
                let event = (self.read)(&mut self.source, engine, &self.strategy, execution)?;
                if matches!(event, Some(TradingEvent::Market(_))) {
                    remaining -= 1;
                }
                Ok(event)
            },
            &self.strategy,
            &mut self.execution,
            self.warmup,
            consume,
        )?;
        Ok((!paused).then_some(state))
    }

    /// Give the trusted transport driver access to its original running execution port.
    pub fn execution_mut(&mut self) -> &mut E {
        &mut self.execution
    }

    /// Apply a safety fact supplied in the Broker's verified journal order after strategy input
    /// has paused. The normal ordered event source remains untouched.
    pub fn observe_recovery(&mut self, fact: onlyalpha_broker::Fact) -> Result<()> {
        if !self.engine.recovery_only {
            return Err(error("TRADING_RECOVERY_NOT_ACTIVE"));
        }
        self.engine.handle_event(
            &TradingEvent::Venue(fact),
            &self.strategy,
            &mut self.execution,
        )?;
        Ok(())
    }
}

pub(super) fn check_scope(config: &RunConfiguration, mode: &str, actual: &Scope) -> Result<()> {
    let config = config.record();
    let scope = actual.record();
    if config["runtime_kind"] != mode
        || [
            "engine",
            "runtime",
            "gateway",
            "account",
            "generation",
            "runtime_kind",
        ]
        .iter()
        .any(|key| config[*key] != scope[*key])
    {
        return Err(error("TRADING_TASK_SCOPE_MISMATCH"));
    }
    Ok(())
}

pub(super) fn check_binding(
    expected: &TradingBinding,
    actual: &TradingBinding,
    mode: &str,
    scope: &Scope,
) -> Result<()> {
    check_scope(expected.configuration(), mode, scope)?;
    if expected.fingerprint() != actual.fingerprint() {
        return Err(error("TRADING_TASK_BINDING_MISMATCH"));
    }
    Ok(())
}

pub struct VirtualEvents<P> {
    source: P,
    next_market: Option<MarketBar>,
    input_ended: bool,
    prepared_market: Option<MarketBar>,
    exhausted: bool,
}

impl<P> VirtualEvents<P> {
    pub(super) fn new(source: P) -> Self {
        Self {
            source,
            next_market: None,
            input_ended: false,
            prepared_market: None,
            exhausted: false,
        }
    }
    pub fn source(&self) -> &P {
        &self.source
    }
    pub fn into_parts(self) -> (P, Option<MarketBar>) {
        (self.source, self.prepared_market.or(self.next_market))
    }
}

impl<P: TradingEventPort> VirtualEvents<P> {
    pub(super) fn next<O: EconomicOwner, V: VirtualVenue<O>>(
        &mut self,
        engine: &TradingEngine,
        execution: &mut VirtualExecution<O, V>,
    ) -> NextEvent {
        loop {
            if let Some(fact) = execution.pending_venue().map_err(TradingRunError::Source)? {
                return Ok(Some(TradingEvent::Venue(fact)));
            }
            execution
                .settle_reference()
                .map_err(TradingRunError::Source)?;
            if self.prepared_market.is_some() {
                return self.deliver_prepared(execution);
            }
            if self.exhausted {
                return execution
                    .verify_deferred_drained()
                    .map(|()| None)
                    .map_err(TradingRunError::Source);
            }
            if self.next_market.is_none() && !self.input_ended {
                match self.source.next_event().map_err(TradingRunError::Source)? {
                    Some(TradingEvent::Market(bar)) => self.next_market = Some(bar),
                    event @ Some(TradingEvent::Venue(_)) => return Ok(event),
                    None => self.input_ended = true,
                }
            }
            if execution
                .advance_reference(self.next_market.as_ref())
                .map_err(TradingRunError::Source)?
            {
                continue;
            }
            let Some(bar) = self.next_market.take() else {
                execution
                    .venue_mut()
                    .finish_market_input()
                    .map_err(TradingRunError::Source)?;
                self.exhausted = true;
                continue;
            };
            if let Err(error) = engine.validate_bar(&bar).and_then(|()| {
                if execution.requires_durable_input() {
                    self.source.verify_market_input(&bar)?;
                }
                execution.prepare_market(&bar)
            }) {
                return Err(TradingRunError::Processing {
                    event: Box::new(TradingEvent::Market(bar)),
                    error,
                });
            }
            // 保留截面，直至原场所回报与具备证据的参考事实处理完毕。
            self.prepared_market = Some(bar);
        }
    }

    fn deliver_prepared<O: EconomicOwner, V: VirtualVenue<O>>(
        &mut self,
        execution: &mut VirtualExecution<O, V>,
    ) -> NextEvent {
        let bar = self
            .prepared_market
            .as_ref()
            .expect("market already prepared");
        while execution
            .admit_next_deferred(bar)
            .map_err(TradingRunError::Source)?
        {
            if let Some(fact) = execution.pending_venue().map_err(TradingRunError::Source)? {
                return Ok(Some(TradingEvent::Venue(fact)));
            }
        }
        execution
            .close_market_prefix(bar)
            .map_err(|error| TradingRunError::Processing {
                event: Box::new(TradingEvent::Market(bar.clone())),
                error,
            })?;
        Ok(self.prepared_market.take().map(TradingEvent::Market))
    }
}
