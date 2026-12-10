//! 已核验的原生策略与有限线性净仓的回测装配。
use super::{
    Error, FrozenReplay, MemoryBacktestVenue, SingleInstrumentReplay, boundary, err, hash,
    perpetual_reference::PerpetualReferences,
};
use crate::{
    CompletedSession, EventOutcome, OnlyAlphaRuntime, ResearchPanel, RunBinding, RunConfiguration,
    Session, StrategyPort, TradingEvent, TradingRunError, TradingRunState, TradingTask,
    trading::{
        VirtualEvents,
        callback::{FrozenFactor, InstrumentCallback},
        execution::VirtualExecution,
        perpetual_owner::PerpetualSessionOwner,
    },
};
use onlyalpha_broker::{CommandState, Scope};
use onlyalpha_broker_virtual::CompletedMemoryVenue;
use onlyalpha_domain::{
    calendar::OnlyTradingCalendar,
    execution::OnlyCancelOrderRequest,
    identifiers::OnlyInstrumentId,
    strategy::{NamedFactor, OrderIntent, ReadonlyAccountState},
};
use onlyalpha_strategy::callback::{
    CallbackStrategy, DecisionTime, NativeInstrumentStrategy, OpenOrder,
};
use serde_json::{Value, json};

/// 原生 Rust 单标的线性永续任务的冻结装配输入。
pub struct PerpetualBacktestRequest<'a> {
    pub replay: &'a SingleInstrumentReplay,
    pub calendar: &'a OnlyTradingCalendar,
    pub configuration: &'a RunConfiguration,
    pub binding: &'a RunBinding,
    pub strategy: &'a NativeInstrumentStrategy,
    pub factors: &'a [FrozenFactor],
    pub venue_config: &'a Value,
    pub terminal_at: i64,
    /// 严格递增的纯时钟输入，单位为 Unix 纳秒。
    pub clock_steps: &'a [u64],
}

impl PerpetualBacktestRequest<'_> {
    /// Bind the bar/venue-input reference and the explicit non-matching clocks.
    /// The configuration in the Run binding separately pins market reference facts.
    pub fn input_fingerprint(
        replay: &SingleInstrumentReplay,
        terminal_at: i64,
        clock_steps: &[u64],
    ) -> String {
        let binding = json!([
            "LINEAR_PERPETUAL_REPLAY_V1",
            MemoryBacktestVenue::input_fingerprint(replay.panel(), &replay.inputs, terminal_at),
            clock_steps
        ]);
        match replay.report_window {
            Some(window) => hash(&json!([
                "LINEAR_PERPETUAL_REPORT_WINDOW_V1",
                binding,
                window
            ])),
            None => hash(&binding),
        }
    }
}

/// 持有已核验策略、冻结输入及执行端口的有限永续回测任务。
pub struct PerpetualBacktestTask<'a> {
    initial_at: Option<i64>,
    terminal_at: i64,
    task: TradingTask<
        VirtualEvents<FrozenReplay<'a>>,
        PerpetualStrategy<'a>,
        VirtualExecution<PerpetualSessionOwner, MemoryBacktestVenue<'a>>,
    >,
}

impl PerpetualBacktestTask<'_> {
    /// 推进同一份冻结输入，并逐条交付已处理的事件。
    pub fn run(
        &mut self,
        consume: impl FnMut(&TradingEvent, EventOutcome) -> Result<(), Error>,
    ) -> Result<TradingRunState, TradingRunError> {
        self.task.run(consume)
    }

    /// 读取已应用的经济事实和当前账户状态。
    pub fn session(&self) -> &Session {
        self.task.execution().owner().session()
    }

    /// 可信宿主在有限回测场所当前时钟提交撤单。
    /// 返回原派发状态，未成交额度由后续已证实的终态释放。
    pub fn request_cancel(
        &mut self,
        request: &OnlyCancelOrderRequest,
    ) -> Result<CommandState, Error> {
        self.task.execution_mut().request_cancel(request)
    }

    /// 校验场所及经济会话已经闭合，返回两者保留的回测结果。
    pub fn finish(self) -> Result<(CompletedSession, CompletedMemoryVenue), Error> {
        let (_, _, _, execution) = self.task.into_parts();
        let (owner, venue) = execution.into_parts();
        let venue = venue.finish()?;
        let completed = owner.finish_with_broker_source(
            Some(venue.source_fingerprint()),
            self.initial_at,
            Some(self.terminal_at),
        )?;
        Ok((completed, venue))
    }
}

pub(super) struct VerifiedPerpetualStrategy(());

/// Strategy instance produced by the finite backtest constructor.
struct PerpetualStrategy<'a> {
    callback: InstrumentCallback<'a>,
    panel: &'a ResearchPanel,
}

impl StrategyPort for PerpetualStrategy<'_> {
    fn decide(
        &self,
        _: &OnlyInstrumentId,
        _: &[NamedFactor],
        _: &ReadonlyAccountState,
    ) -> Result<Vec<OrderIntent>, Error> {
        Err(err("PERPETUAL_ORDER_VIEW_REQUIRED"))
    }

    fn decide_with_orders(
        &self,
        instrument: &OnlyInstrumentId,
        factors: &[NamedFactor],
        account: &ReadonlyAccountState,
        open_orders: &dyn Fn() -> Result<Vec<OpenOrder>, Error>,
    ) -> Result<Vec<OrderIntent>, Error> {
        let at = account.timestamp();
        let observed = self
            .panel
            .timestamps()
            .binary_search(at)
            .map_err(|_| err("PERPETUAL_STRATEGY_TIME"))?
            + 1;
        let factors = self.callback.factor_values(factors, observed)?;
        let time = DecisionTime {
            as_of: at,
            visible_until: at,
            calendar_version: &self.callback.definition().input().calendar_version,
        };
        let orders = open_orders()?;
        let decision = self
            .callback
            .on_bar(time, instrument, &factors, account, &orders)?;
        if decision.quantity().is_some() {
            return Err(err("PERPETUAL_EXPLICIT_INTENT_REQUIRED"));
        }
        Ok(decision.order_intent().cloned().into_iter().collect())
    }
}

impl OnlyAlphaRuntime {
    /// Assemble a linear perpetual run from a verified native instrument
    /// strategy and pass it through `backtest_with_ports`.
    pub fn backtest_perpetual<'a>(
        &self,
        request: PerpetualBacktestRequest<'a>,
    ) -> Result<PerpetualBacktestTask<'a>, Error> {
        let config = request.configuration.record();
        let run = request.binding.record();
        let terms = &config["perpetual"];
        let cluster = terms["cluster"]
            .as_str()
            .ok_or_else(|| err("PERPETUAL_CONFIG"))?;
        let definition = request.strategy.definition();
        let panel = request.replay.panel();
        let [instrument] = panel.instrument_ids() else {
            return Err(err("PERPETUAL_INSTRUMENT"));
        };
        if config["schema_version"] != 3
            || config["runtime_kind"] != "BACKTEST"
            || terms["instrument"] != instrument.to_string()
            || request.venue_config["matching"]["type"] != "NEXT_BAR_LINEAR_PERPETUAL"
            || run["configuration"] != request.configuration.fingerprint()
            || run["strategy_revision"] != config["profiles"][cluster]["revision"]
            || run["strategy_definition"] != definition.fingerprint()
            || run["callback_execution"] != request.strategy.execution_fingerprint()
            || run["input_pin"]
                != PerpetualBacktestRequest::input_fingerprint(
                    request.replay,
                    request.terminal_at,
                    request.clock_steps,
                )
            || request.calendar.venue_id() != instrument.venue()
            || *definition.input() != request.replay.strategy_input(request.calendar)?
        {
            return Err(err("PERPETUAL_RUN_BINDING"));
        }
        let scope = boundary(Scope::decode(&json!({
            "engine":config["engine"], "runtime":config["runtime"],
            "account":config["account"], "gateway":config["gateway"],
            "generation":config["generation"], "runtime_kind":"BACKTEST"
        })))?;
        let callback = InstrumentCallback::new(request.strategy, request.factors)?;
        let factors = callback.bound_factors();
        let inputs = &request.replay.inputs;
        let venue_pin = MemoryBacktestVenue::input_fingerprint(panel, inputs, request.terminal_at);
        let mut venue = MemoryBacktestVenue::new(
            request.configuration,
            panel,
            run["kernel_artifact"]
                .as_str()
                .ok_or_else(|| err("PERPETUAL_KERNEL"))?,
            request.venue_config,
            terms["execution_source_binding"]
                .as_str()
                .ok_or_else(|| err("PERPETUAL_VENUE"))?,
            inputs,
            request.terminal_at,
            &venue_pin,
        )?;
        venue.bind_perpetual_references(PerpetualReferences::new(
            request.configuration,
            request.clock_steps,
            boundary(u64::try_from(request.replay.initial_ns))?,
            boundary(u64::try_from(request.replay.start_ns))?,
            boundary(u64::try_from(request.replay.end_ns))?,
            boundary(u64::try_from(request.terminal_at))?,
        )?);
        let session = Session::new(request.configuration, request.binding)?;
        let owner = PerpetualSessionOwner::new(session, scope)?;
        let execution = VirtualExecution::new(owner, venue)?;
        let mut replay = FrozenReplay::new(panel, panel.snapshot(), panel.content_digest())?;
        replay.verified_perpetual_strategy = Some(VerifiedPerpetualStrategy(()));
        let task = self.backtest_with_ports(
            replay,
            request.configuration,
            factors,
            PerpetualStrategy { callback, panel },
            execution,
        )?;
        Ok(PerpetualBacktestTask {
            initial_at: request.replay.report_window.map(|[start, _]| start),
            task,
            terminal_at: request.terminal_at,
        })
    }
}

#[cfg(test)]
#[path = "../../tests/perpetual_backtest.rs"]
mod tests;

#[cfg(test)]
pub(crate) use tests::{
    perpetual_fixture_registry, run_funding_candidate_regressions,
    same_nanosecond_mark_and_bar_fill_keep_the_original_runtime_order,
};
