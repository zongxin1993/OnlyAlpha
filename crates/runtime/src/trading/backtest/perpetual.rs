//! 已核验的原生策略与有限线性净仓的回测装配。
use super::{
    Error, FrozenReplay, MemoryBacktestVenue, MinuteReplay, ReplayPanel, VenueFingerprints,
    boundary, err, hash,
    inputs::{MinuteView, SharedMinuteCursor},
    perpetual_reference::PerpetualReferences,
};
use crate::{
    CompletedSession, EventOutcome, OnlyAlphaRuntime, RunBinding, RunConfiguration, Session,
    StrategyPort, TradingEvent, TradingRunError, TradingRunState, TradingTask,
    trading::{
        InstrumentProposal, VirtualEvents,
        callback::{FrozenFactor, InstrumentCallback},
        execution::VirtualExecution,
        perpetual_owner::PerpetualSessionOwner,
    },
};
use onlyalpha_broker::{CommandState, Scope};
use onlyalpha_broker_virtual::CompletedMemoryVenue;
use onlyalpha_domain::{
    base::OnlyDomainModel,
    calendar::OnlyTradingCalendar,
    execution::OnlyCancelOrderRequest,
    identifiers::OnlyInstrumentId,
    strategy::{NamedFactor, OrderIntent, ReadonlyAccountState},
};
use onlyalpha_strategy::callback::{
    CallbackStrategy, DecisionTime, InstrumentDecision, NativeInstrumentStrategy, OpenOrder,
    StrategyFactors,
};
use serde_json::{Value, json};

/// 原生 Rust 单标的线性永续任务的冻结装配输入。
pub struct PerpetualBacktestRequest<'a> {
    pub replay: &'a dyn MinuteReplay,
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
    /// 冷读时用原始 BAR、原 Broker 时序及账户检查点核对经济结果和权益点。
    /// 此检查不执行策略、因子或撮合。
    pub fn verify_retained(
        replay: &dyn MinuteReplay,
        terminal_at: i64,
        configuration: &RunConfiguration,
        binding: &RunBinding,
        result: &Value,
        account_checkpoint: &Value,
        source: (&[u8], &str),
    ) -> Result<Vec<Value>, Error> {
        let input = Self::input_fingerprint(replay, terminal_at, &[]);
        let record = binding.record();
        let (_, start, _, report_window) = replay.view().bounds();
        if record["configuration"] != configuration.fingerprint()
            || record["input_pin"] != input
            || report_window.is_none()
        {
            return Err(err("PERPETUAL_RUN_BINDING"));
        }
        let mut cursor = replay.cursor();
        let mut read_error = None;
        let verified = onlyalpha_execution::verify_finite_backtest_result_with_funding_source(
            result,
            account_checkpoint,
            configuration.shared_record(),
            super::text(&record["kernel_artifact"])?,
            &input,
            start..=terminal_at,
            onlyalpha_execution::FiniteFundingSource {
                bytes: source.0,
                expected_digest: source.1,
                frozen_bar: |seq: u64| {
                    let index = usize::try_from(seq.checked_sub(1)?).ok()?;
                    if index >= replay.len() {
                        return None;
                    }
                    match replay.view() {
                        MinuteView::Flat(r) => {
                            Some(std::borrow::Cow::Borrowed(r.inputs.records()[index].bar()))
                        }
                        MinuteView::Paged(_) => match cursor.get(index) {
                            Ok(row) => Some(std::borrow::Cow::Owned(row.bar().clone())),
                            Err(error) => {
                                read_error = Some(error);
                                None
                            }
                        },
                    }
                },
            },
        )
        .map_err(|error| read_error.unwrap_or(error))?;
        Ok(verified.into_equity_points())
    }

    /// Bind the bar/venue-input reference and the explicit non-matching clocks.
    /// The configuration in the Run binding separately pins market reference facts.
    pub fn input_fingerprint(
        replay: &dyn MinuteReplay,
        terminal_at: i64,
        clock_steps: &[u64],
    ) -> String {
        let binding = json!([
            "LINEAR_PERPETUAL_REPLAY_V1",
            replay.view().venue_pin(terminal_at),
            clock_steps
        ]);
        match replay.view().bounds().3 {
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
    /// 从首行执行有限任务，预读只处理已冻结的输入，不推进经济时钟。
    /// 任务在作用域内消费并释放，正常返回、提前终止和验页错误均须回收两路读者。
    pub fn with_page_prefetch<T>(
        mut self,
        run: impl for<'task> FnOnce(PerpetualBacktestTask<'task>) -> T,
    ) -> Result<T, Error> {
        let replay = self.task.source().source();
        if replay.next_row != 0 {
            return Err(err("MINUTE_PREFETCH_STARTED"));
        }
        if matches!(replay.panel, ReplayPanel::Full(_)) {
            return Ok(run(self));
        }
        std::thread::scope(move |scope| {
            let ReplayPanel::Minute { bars, .. } = &self.task.source().source().panel else {
                unreachable!("paged replay")
            };
            let bar_reader = bars.prefetch(scope)?;
            let references = self
                .task
                .execution_mut()
                .venue_mut()
                .prefetch_references(scope);
            // 初始化第二路失败也要先释放第一路的接收端，再等待生产者退出。
            let (result, quotes) = match references {
                Ok(quotes) => (Ok(run(self)), quotes),
                Err(error) => {
                    drop(self);
                    (Err(error), None)
                }
            };
            let bars_ok = bar_reader.join().is_ok();
            let quotes_ok = quotes.is_none_or(|reader| reader.join().is_ok());
            if !bars_ok || !quotes_ok {
                return Err(err("MINUTE_PREFETCH_WORKER"));
            }
            result
        })
    }

    /// 推进同一份冻结输入，并逐条交付已处理的事件。
    pub fn run(
        &mut self,
        consume: impl FnMut(&TradingEvent, EventOutcome) -> Result<(), Error>,
    ) -> Result<TradingRunState, TradingRunError> {
        self.task.run(consume)
    }

    /// 只按收盘事件计数。None 表示段边界，保留当前资金费、委托和经济会话。
    pub fn run_segment(
        &mut self,
        rows: std::num::NonZeroUsize,
        consume: impl FnMut(&TradingEvent, EventOutcome) -> Result<(), Error>,
    ) -> Result<Option<TradingRunState>, TradingRunError> {
        self.task.market_segment(rows, consume)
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
    rules: Option<onlyalpha_domain::market_rules::OnlyStaticLimitRules>,
    callback: InstrumentCallback<'a>,
    replay: &'a dyn MinuteReplay,
    bars: Option<SharedMinuteCursor<'a>>,
    observe: Option<&'a DecisionObserver<'a>>,
}

type DecisionObserver<'a> = dyn Fn(
        &StrategyFactors,
        &ReadonlyAccountState,
        &[OpenOrder],
        &InstrumentDecision,
        &str,
    ) -> Result<(), Error>
    + Sync
    + 'a;

impl StrategyPort for PerpetualStrategy<'_> {
    fn instrument_callback(&self) -> Option<&InstrumentCallback<'_>> {
        Some(&self.callback)
    }
    fn decide(
        &self,
        _: &OnlyInstrumentId,
        _: &[NamedFactor],
        _: &ReadonlyAccountState,
    ) -> Result<Vec<OrderIntent>, Error> {
        Err(err("PERPETUAL_ORDER_VIEW_REQUIRED"))
    }

    fn propose(
        &self,
        instrument: &OnlyInstrumentId,
        factors: &[NamedFactor],
        account: &ReadonlyAccountState,
        open_orders: &dyn Fn() -> Result<Vec<OpenOrder>, Error>,
    ) -> Result<InstrumentProposal, Error> {
        let at = account.timestamp();
        let observed = self
            .replay
            .index_of(at)
            .ok_or_else(|| err("PERPETUAL_STRATEGY_TIME"))?
            + 1;
        let factors = self.callback.factor_values(factors, observed)?;
        let time = DecisionTime {
            as_of: at,
            visible_until: at,
            calendar_version: &self.callback.definition().input().calendar_version,
        };
        let orders = open_orders()?;
        let close = if self.rules.is_some() {
            let index = observed - 1;
            Some(match &self.bars {
                Some(bars) => bars.with_row(index, |row| Ok(row.bar().close().value().clone()))?,
                None => self.replay.flat()?.inputs().records()[index]
                    .bar()
                    .close()
                    .value()
                    .clone(),
            })
        } else {
            None
        };
        let basis = close
            .as_ref()
            .zip(self.rules.as_ref())
            .map(|(close, rules)| onlyalpha_strategy::limits::LimitBasis {
                close,
                tick: rules.price_tick(),
                rules: Some(rules),
            });
        let decision = self
            .callback
            .on_bar_with_limits(time, instrument, &factors, account, &orders, basis)?;
        if decision.quantity().is_some() {
            return Err(err("PERPETUAL_EXPLICIT_INTENT_REQUIRED"));
        }
        self.callback.track_exit(
            decision.order_intent(),
            account
                .positions()
                .iter()
                .find(|p| p.instrument() == instrument),
        );
        if let Some(observe) = self.observe {
            let index = observed - 1;
            let identity = match &self.bars {
                Some(bars) => bars.current_identity(index)?,
                None => self.replay.flat()?.inputs().records()[index].identity(),
            };
            observe(&factors, account, &orders, &decision, &identity)?;
        }
        if let Some(reason) = decision.cancel_reason() {
            return Ok(InstrumentProposal::Cancel(reason));
        }
        Ok(InstrumentProposal::Intents(
            decision.order_intent().cloned().into_iter().collect(),
        ))
    }
}

impl OnlyAlphaRuntime {
    /// Assemble a linear perpetual run from a verified native instrument
    /// strategy and pass it through `backtest_with_ports`.
    pub fn backtest_perpetual<'a>(
        &self,
        request: PerpetualBacktestRequest<'a>,
    ) -> Result<PerpetualBacktestTask<'a>, Error> {
        self.perpetual_task(request, None)
    }

    /// 在原回调交付后、委托准入前同步核对真实可见输入和原决定，含维持决定。
    /// 最后一项是已交付原柱的 MarketInput 身份。观察者不能改写意图，核对失败中止回放。
    pub fn backtest_perpetual_observed<'a>(
        &self,
        request: PerpetualBacktestRequest<'a>,
        observe: &'a (
                impl Fn(
            &StrategyFactors,
            &ReadonlyAccountState,
            &[OpenOrder],
            &InstrumentDecision,
            &str,
        ) -> Result<(), Error>
                + Sync
            ),
    ) -> Result<PerpetualBacktestTask<'a>, Error> {
        self.perpetual_task(request, Some(observe))
    }

    fn perpetual_task<'a>(
        &self,
        request: PerpetualBacktestRequest<'a>,
        observe: Option<&'a DecisionObserver<'a>>,
    ) -> Result<PerpetualBacktestTask<'a>, Error> {
        let config = request.configuration.record();
        let run = request.binding.record();
        let terms = &config["perpetual"];
        let cluster = terms["cluster"]
            .as_str()
            .ok_or_else(|| err("PERPETUAL_CONFIG"))?;
        let definition = request.strategy.definition();
        let instrument = request.replay.instrument_id();
        let view = request.replay.view();
        let (initial, start, end, report_window) = view.bounds();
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
        let callback = InstrumentCallback::new(request.strategy, request.factors)?
            .with_order_management(onlyalpha_strategy::management::ExitMode::ContractOrder)?;
        let factors = callback.bound_factors();
        let venue_pin = view.venue_pin(request.terminal_at);
        let kernel = run["kernel_artifact"]
            .as_str()
            .ok_or_else(|| err("PERPETUAL_KERNEL"))?;
        let expected = VenueFingerprints {
            source: terms["execution_source_binding"]
                .as_str()
                .ok_or_else(|| err("PERPETUAL_VENUE"))?,
            inputs: &venue_pin,
        };
        let (mut replay, mut venue, observer_bars) = match view {
            MinuteView::Flat(r) => {
                let panel = r.panel();
                let venue = MemoryBacktestVenue::new(
                    request.configuration,
                    panel,
                    kernel,
                    request.venue_config,
                    r.inputs(),
                    request.terminal_at,
                    expected,
                )?;
                (
                    FrozenReplay::new(panel, panel.snapshot(), panel.content_digest())?,
                    venue,
                    None,
                )
            }
            MinuteView::Paged(r) => {
                let bars = SharedMinuteCursor::new(r, observe.is_some());
                let venue = MemoryBacktestVenue::paged(
                    request.configuration,
                    kernel,
                    request.venue_config,
                    bars.clone(),
                    request.terminal_at,
                    expected,
                )?;
                let observer_bars = Some(bars.clone());
                (
                    FrozenReplay {
                        panel: ReplayPanel::Minute {
                            bars,
                            terminal_at: request.terminal_at,
                            last: None,
                        },
                        next_row: 0,
                        verified_perpetual_strategy: None,
                    },
                    venue,
                    observer_bars,
                )
            }
        };
        let session = Session::new(request.configuration, request.binding)?;
        venue.bind_perpetual_references(PerpetualReferences::new(
            &session,
            request.clock_steps,
            boundary(u64::try_from(initial))?,
            boundary(u64::try_from(start))?,
            boundary(u64::try_from(end))?,
            boundary(u64::try_from(request.terminal_at))?,
        )?);
        let owner = PerpetualSessionOwner::new(session, scope)?;
        let execution = VirtualExecution::new(owner, venue)?;
        replay.verified_perpetual_strategy = Some(VerifiedPerpetualStrategy(()));
        let task = self.backtest_with_ports(
            replay,
            request.configuration,
            factors,
            PerpetualStrategy {
                rules: if definition.params().contains_key("buy_offset_bps")
                    || definition.params().values().any(|p| p.dynamic_size())
                    || boundary(onlyalpha_strategy::management::Management::parse(
                        definition.params(),
                    ))?
                    .needs_price()
                {
                    Some(super::boundary(
                        onlyalpha_domain::market_rules::OnlyStaticLimitRules::from_record(
                            &terms["limit_rules"],
                        ),
                    )?)
                } else {
                    None
                },
                callback,
                replay: request.replay,
                bars: observer_bars,
                observe,
            },
            execution,
        )?;
        Ok(PerpetualBacktestTask {
            initial_at: report_window.map(|[start, _]| start),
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
