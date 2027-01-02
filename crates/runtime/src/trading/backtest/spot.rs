//! 冻结原生单标的目标回调和逐币现货限价政策，沿用统一交易与经济链。
use super::{
    Error, FrozenReplay, MemoryBacktestVenue, SingleInstrumentReplay, VenueFingerprints, boundary,
    err, hash, text,
};
use crate::{
    CompletedSession, EventOutcome, OnlyAlphaRuntime, RunBinding, RunConfiguration, Session,
    StrategyPort, TradingEvent, TradingRunError, TradingRunState, TradingTask,
    trading::{
        InstrumentProposal, VirtualEvents,
        callback::{CashTarget, FrozenFactor, InstrumentCallback, long_target_gap},
        execution::VirtualExecution,
        spot_owner::SpotSessionOwner,
    },
};
use onlyalpha_broker_virtual::CompletedMemoryVenue;
use onlyalpha_domain::{
    base::OnlyDomainModel,
    calendar::OnlyTradingCalendar,
    enums::{OnlyOffset, OnlyOrderSide, OnlyOrderType, OnlyTimeInForce},
    execution::{OnlyOrderRequest, OnlyOrderRequestInput},
    identifiers::{OnlyAccountId, OnlyInstrumentId},
    market_rules::OnlyStaticLimitRules,
    numeric::{OnlyDecimal, only_remainder},
    strategy::{NamedFactor, OrderIntent, ReadonlyAccountState},
    time::OnlyTimestamp,
    value::{OnlyPrice, OnlyQuantity},
};
use onlyalpha_strategy::callback::{
    CallbackStrategy, DecisionTime, InstrumentDecision, NativeInstrumentStrategy, OpenOrder,
    StrategyFactor, StrategyFactors, StrategyParameter,
};
use onlyalpha_strategy::limits::{CloseOffsets, LimitBasis};
use serde_json::{Value, json};
use std::{cell::Cell, collections::BTreeMap, rc::Rc};

/// 买卖方向分别定价。生效时间、数量步长及名义金额仍在实际下单时验证。
pub struct SpotLimitPolicy {
    rules: OnlyStaticLimitRules,
    precision: u8,
    pricing: Pricing,
}
enum Pricing {
    Fixed(OnlyPrice, OnlyPrice),
    Relative(CloseOffsets),
}

impl SpotLimitPolicy {
    pub fn new(
        rules: OnlyStaticLimitRules,
        buy: OnlyPrice,
        sell: OnlyPrice,
    ) -> Result<Self, Error> {
        if buy.precision() != sell.precision() || rules.multiplier() != &boundary("1".parse())? {
            return Err(err("SPOT_LIMIT_POLICY"));
        }
        for price in [buy.value(), sell.value()] {
            if price.is_zero()
                || price.is_negative()
                || !boundary(only_remainder(price, rules.price_tick()))?.is_zero()
                || rules.minimum_price().as_ref().is_some_and(|lo| price < lo)
                || rules.maximum_price().as_ref().is_some_and(|hi| price > hi)
            {
                return Err(err("SPOT_LIMIT_PRICE"));
            }
        }
        Ok(Self {
            rules,
            precision: buy.precision(),
            pricing: Pricing::Fixed(buy, sell),
        })
    }

    pub fn relative(
        rules: OnlyStaticLimitRules,
        precision: u8,
        offsets: CloseOffsets,
    ) -> Result<Self, Error> {
        if rules.multiplier() != &boundary("1".parse())? {
            return Err(err("SPOT_LIMIT_POLICY"));
        }
        boundary(OnlyPrice::new(rules.price_tick().clone(), precision))?;
        Ok(Self {
            rules,
            precision,
            pricing: Pricing::Relative(offsets),
        })
    }

    // 动态目标按回调买价换算。公开库入口也必须确保该价格就是下单价格。
    fn check_sizing(&self, params: &BTreeMap<String, StrategyParameter>) -> Result<(), Error> {
        // ATR 初始止损距离、缩量和余仓名义额均依赖实际限价，固定量也须同源。
        let management = boundary(onlyalpha_strategy::management::Management::parse(params))?;
        if management.partial.is_none()
            && management.stop_atr_milli.is_none()
            && !management.controls_size()
            && !management.has_daily_reduction()
            && !params
                .get("target_quantity")
                .is_some_and(StrategyParameter::dynamic_size)
        {
            return Ok(());
        }
        let offsets = CloseOffsets::from_params(params).map_err(|_| err("SPOT_LIMIT_POLICY"))?;
        match (&self.pricing, offsets) {
            (Pricing::Relative(policy), Some(pair)) if *policy == pair => Ok(()),
            (Pricing::Fixed(buy, sell), None)
                if matches!((params.get("buy_limit"),params.get("sell_limit")),
            (Some(StrategyParameter::Decimal(b)),Some(StrategyParameter::Decimal(s))) if b==buy.value() && s==sell.value()) =>
            {
                Ok(())
            }
            _ => Err(err("SPOT_LIMIT_POLICY")),
        }
    }

    pub fn record(&self) -> Value {
        match &self.pricing {
            Pricing::Fixed(buy, sell) => {
                json!({"schema_version":1,"buy":buy.to_record(),"sell":sell.to_record(),"rules":self.rules.to_record()})
            }
            Pricing::Relative(offsets) => {
                json!({"schema_version":2,"offsets_bps":offsets.basis_points(),"precision":self.precision,"rules":self.rules.to_record()})
            }
        }
    }

    fn price(&self, side: OnlyOrderSide, close: &OnlyDecimal) -> Result<OnlyPrice, Error> {
        match &self.pricing {
            Pricing::Fixed(buy, sell) => Ok(match side {
                OnlyOrderSide::Buy => buy,
                OnlyOrderSide::Sell => sell,
            }
            .clone()),
            Pricing::Relative(offsets) => boundary(OnlyPrice::new(
                boundary(offsets.price(
                    side,
                    LimitBasis {
                        close,
                        tick: self.rules.price_tick(),
                        rules: Some(&self.rules),
                    },
                ))?,
                self.precision,
            )),
        }
    }

    /// 规则过期或不可用属于冻结证据错误。有效规则下的差额不满足约束只阻断本拍。
    fn permits(
        &self,
        price: &OnlyPrice,
        quantity: &OnlyQuantity,
        at: &OnlyTimestamp,
    ) -> Result<bool, Error> {
        let time = boundary(at.to_datetime_exact())?;
        if !self.rules.tradable()
            || time < *self.rules.effective_from()
            || self.rules.effective_to().is_some_and(|end| time >= end)
        {
            return Err(err("SPOT_LIMIT_RULES"));
        }
        boundary(self.rules.validates_at(price, quantity, time))
    }

    // 现场准入和冷读共用同一检查，不能只凭检查点自身的摘要接受改价。
    pub(crate) fn check_admission(
        policy: &Value,
        request: &Value,
        at: &OnlyTimestamp,
        close: &OnlyDecimal,
    ) -> Result<(), Error> {
        let invalid = || err("SPOT_LIMIT_ADMISSION");
        let order = boundary(OnlyOrderRequest::from_record(request))?;
        let rules = boundary(OnlyStaticLimitRules::from_record(&policy["rules"]))?;
        let bound = match policy["schema_version"].as_u64() {
            Some(1) => Self::new(
                rules,
                boundary(OnlyPrice::from_record(&policy["buy"]))?,
                boundary(OnlyPrice::from_record(&policy["sell"]))?,
            )?,
            Some(2) => {
                let offsets = &policy["offsets_bps"];
                let precision = policy["precision"]
                    .as_u64()
                    .and_then(|n| u8::try_from(n).ok())
                    .ok_or_else(invalid)?;
                Self::relative(
                    rules,
                    precision,
                    boundary(CloseOffsets::new(
                        offsets[0].as_i64().ok_or_else(invalid)?,
                        offsets[1].as_i64().ok_or_else(invalid)?,
                    ))?,
                )?
            }
            _ => return Err(invalid()),
        };
        if &bound.record() != policy {
            return Err(invalid());
        }
        let rules = &bound.rules;
        let expected = bound.price(*order.side(), close)?;
        let price = order.price().as_ref().ok_or_else(invalid)?;
        let quantity = order.quantity().as_ref().ok_or_else(invalid)?;
        if order.instrument_id() != rules.instrument_id()
            || *order.order_type() != OnlyOrderType::Limit
            || *order.time_in_force() != OnlyTimeInForce::Gtc
            || price.to_record() != expected.to_record()
            || !boundary(rules.validates_at(price, quantity, boundary(at.to_datetime_exact())?))?
        {
            return Err(invalid());
        }
        Ok(())
    }
}

/// 原生策略和静态规则均由已核验的宿主提供。准入回调只接收已定价的规范委托。
pub struct SpotLimitBacktestRequest<'a> {
    pub replay: &'a SingleInstrumentReplay,
    pub calendar: &'a OnlyTradingCalendar,
    pub configuration: &'a RunConfiguration,
    pub binding: &'a RunBinding,
    pub strategy: &'a NativeInstrumentStrategy,
    pub factors: &'a [FrozenFactor],
    pub policy: &'a SpotLimitPolicy,
    pub venue_config: &'a Value,
    pub venue_source: &'a str,
    pub terminal_at: i64,
}

/// 一次实际回调的只读输入、作者决定和 Runtime 转换结果。意图还需经过准入与风控。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpotLimitDecision {
    pub at: OnlyTimestamp,
    pub input_identity: String,
    pub decision_identity: String,
    pub factors: StrategyFactors,
    pub account: ReadonlyAccountState,
    pub open_orders: Vec<OpenOrder>,
    pub decision: InstrumentDecision,
    pub decision_block: Option<&'static str>,
    pub intent: Option<OrderIntent>,
}

struct SpotStrategy<'a> {
    callback: InstrumentCallback<'a>,
    replay: &'a SingleInstrumentReplay,
    policy: &'a SpotLimitPolicy,
    precision: u8,
    run: &'a str,
    pending: Rc<Cell<Option<SpotLimitDecision>>>,
}

impl StrategyPort for SpotStrategy<'_> {
    fn instrument_callback(&self) -> Option<&InstrumentCallback<'_>> {
        Some(&self.callback)
    }
    fn decide(
        &self,
        _: &OnlyInstrumentId,
        _: &[NamedFactor],
        _: &ReadonlyAccountState,
    ) -> Result<Vec<OrderIntent>, Error> {
        Err(err("SPOT_ORDER_VIEW_REQUIRED"))
    }

    fn propose(
        &self,
        instrument: &OnlyInstrumentId,
        factors: &[NamedFactor],
        account: &ReadonlyAccountState,
        open_orders: &dyn Fn() -> Result<Vec<OpenOrder>, Error>,
    ) -> Result<InstrumentProposal, Error> {
        let at = account.timestamp();
        let row = self
            .replay
            .panel()
            .timestamps()
            .binary_search(at)
            .map_err(|_| err("SPOT_STRATEGY_TIME"))?;
        let factors = self.callback.factor_values(factors, row + 1)?;
        let orders = open_orders()?;
        let time = DecisionTime {
            as_of: at,
            visible_until: at,
            calendar_version: &self.callback.definition().input().calendar_version,
        };
        let decision = self.callback.on_bar_with_limits(
            time,
            instrument,
            &factors,
            account,
            &orders,
            Some(onlyalpha_strategy::limits::LimitBasis {
                close: self.replay.inputs().records()[row].bar().close().value(),
                tick: self.policy.rules.price_tick(),
                rules: Some(&self.policy.rules),
            }),
        )?;
        let cancel = decision.cancel_reason();
        let position = match account.positions() {
            [] => None,
            [position] => Some(position),
            _ => return Err(err("SPOT_POSITION")),
        };
        let input_identity = self.replay.inputs().records()[row].identity();
        let decision_identity = hash(&json!([
            "SPOT_LIMIT_TARGET_V1",
            self.run,
            input_identity,
            decision.quantity().map(ToString::to_string),
            decision.reason(),
        ]));
        let gap = long_target_gap(&decision, instrument, position, self.precision, &orders)?;
        let (decision_block, intent) = match gap {
            CashTarget::Unchanged => (None, None),
            CashTarget::Blocked(reason) => (Some(reason), None),
            // 缺值不能作为增险信号。减仓仍按相同的静态规则检查。
            CashTarget::Change(OnlyOrderSide::Buy, _)
                if factors.iter().len() == 0
                    || factors
                        .iter()
                        .any(|(_, value)| matches!(value, StrategyFactor::Missing(_))) =>
            {
                (Some("CALLBACK_FACTOR_UNAVAILABLE"), None)
            }
            CashTarget::Change(side, quantity) => {
                let close = self.replay.inputs().records()[row].bar().close().value();
                let price = self.policy.price(side, close)?;
                if !self.policy.permits(&price, &quantity, at)? {
                    (Some("SPOT_LIMIT_RULES"), None)
                } else {
                    (
                        None,
                        Some(boundary(OrderIntent::new(
                            instrument.clone(),
                            side,
                            OnlyOrderType::Limit,
                            quantity.value().clone(),
                            Some(price.value().clone()),
                            OnlyTimeInForce::Gtc,
                            &decision_identity,
                        ))?),
                    )
                }
            }
        };
        self.callback.track_exit(intent.as_ref(), position);
        let observation = SpotLimitDecision {
            at: at.clone(),
            input_identity,
            decision_identity,
            factors,
            account: account.clone(),
            open_orders: orders,
            decision,
            decision_block,
            intent: intent.clone(),
        };
        if self.pending.replace(Some(observation)).is_some() {
            return Err(err("SPOT_DECISION_PENDING"));
        }
        if let Some(reason) = cancel {
            return Ok(InstrumentProposal::Cancel(reason));
        }
        Ok(match decision_block {
            Some(reason) => InstrumentProposal::Blocked(reason),
            None => InstrumentProposal::Intents(intent.into_iter().collect()),
        })
    }
}

type Admission<'a> =
    Box<dyn FnMut(&OrderIntent, &OnlyTimestamp, &OnlyDecimal) -> Result<Value, Error> + 'a>;

/// 有限逐币现货任务。前缀和完成原件沿用原场所及 Session 交接。
pub struct SpotLimitBacktestTask<'a> {
    pending: Rc<Cell<Option<SpotLimitDecision>>>,
    decisions: Vec<SpotLimitDecision>,
    task: TradingTask<
        VirtualEvents<FrozenReplay<'a>>,
        SpotStrategy<'a>,
        VirtualExecution<SpotSessionOwner<Admission<'a>>, MemoryBacktestVenue<'a>>,
    >,
}

impl SpotLimitBacktestTask<'_> {
    pub fn run(
        &mut self,
        mut consume: impl FnMut(&TradingEvent, EventOutcome) -> Result<(), Error>,
    ) -> Result<TradingRunState, TradingRunError> {
        self.advance(None, &mut consume)?
            .ok_or_else(|| TradingRunError::Source(err("SPOT_UNEXPECTED_PAUSE")))
    }

    /// 最多推进指定数量的收盘事件。None 表示段边界，须继续推进至真正排空。
    pub fn run_segment(
        &mut self,
        rows: std::num::NonZeroUsize,
        consume: impl FnMut(&TradingEvent, EventOutcome) -> Result<(), Error>,
    ) -> Result<Option<TradingRunState>, TradingRunError> {
        self.advance(Some(rows), consume)
    }

    fn advance(
        &mut self,
        rows: Option<std::num::NonZeroUsize>,
        mut consume: impl FnMut(&TradingEvent, EventOutcome) -> Result<(), Error>,
    ) -> Result<Option<TradingRunState>, TradingRunError> {
        let observe = |event: &TradingEvent, outcome: EventOutcome| {
            if let EventOutcome::Market(bar) = &outcome
                && let Some(row) = self.pending.take()
            {
                if &row.at != bar.timestamp()
                    || row.decision_block != bar.decision_block()
                    || !bar
                        .intents()
                        .iter()
                        .map(|d| d.intent())
                        .eq(row.intent.iter())
                {
                    return Err(err("SPOT_DECISION_MISMATCH"));
                }
                self.decisions.push(row);
            }
            consume(event, outcome)
        };
        match rows {
            Some(limit) => self.task.market_segment(limit, observe),
            None => self.task.run(observe).map(Some),
        }
    }

    /// 仅保留实际回调。账户不可用或样本前只推进因子的行情不会生成虚构决定。
    pub fn decisions(&self) -> &[SpotLimitDecision] {
        &self.decisions
    }

    /// 取出上次提取以来的实际回调。不会重置因子、策略、场所或经济会话。
    pub fn take_decisions(&mut self) -> Vec<SpotLimitDecision> {
        std::mem::take(&mut self.decisions)
    }

    pub fn spot_replay_checkpoint(&self) -> Result<(Value, String), Error> {
        let execution = self.task.execution();
        execution
            .venue()
            .spot_replay_checkpoint(execution.owner().session())
    }

    /// 将同一份经完整核对的来源字节移交发布方。编码结束后先释放场所历史，再复演账户。
    pub fn finish_with_source(self) -> Result<(CompletedSession, (Vec<u8>, String)), Error> {
        let (_, _, _, execution) = self.task.into_parts();
        let (owner, venue) = execution.into_parts();
        let venue = venue.finish()?;
        let trace = boundary(venue.spot_source_trace())?;
        let head = venue.protocol()["head"]
            .as_str()
            .ok_or_else(|| err("MEMORY_SPOT_VENUE_COMPLETION_REQUIRED"))?
            .to_owned();
        drop(venue);
        let session = owner.finish_with_trace(&head, &trace.0, &trace.1)?;
        Ok((session, trace))
    }

    pub fn finish(self) -> Result<(CompletedSession, CompletedMemoryVenue), Error> {
        let (_, _, _, execution) = self.task.into_parts();
        let (owner, venue) = execution.into_parts();
        let venue = venue.finish()?;
        Ok((owner.finish_with_venue(&venue)?, venue))
    }
}

impl OnlyAlphaRuntime {
    /// 在首根行情前核对冻结策略、因子、方向限价、静态规则和原场所。
    pub fn backtest_spot_limits<'a>(
        &self,
        request: SpotLimitBacktestRequest<'a>,
        mut admit: impl FnMut(
            &OnlyStaticLimitRules,
            &OnlyOrderRequest,
            &OnlyTimestamp,
        ) -> Result<Value, Error>
        + 'a,
    ) -> Result<SpotLimitBacktestTask<'a>, Error> {
        let SpotLimitBacktestRequest {
            replay,
            calendar,
            configuration,
            binding,
            strategy,
            factors,
            policy,
            venue_config,
            venue_source,
            terminal_at,
        } = request;
        let panel = replay.panel();
        let [instrument] = panel.instrument_ids() else {
            return Err(err("SPOT_INSTRUMENT"));
        };
        policy.check_sizing(strategy.definition().params())?;
        let input_pin = MemoryBacktestVenue::input_fingerprint(panel, replay.inputs(), terminal_at);
        let kernel = text(&binding.record()["kernel_artifact"])?;
        let expected = RunBinding::for_spot_limits(
            configuration,
            kernel,
            &input_pin,
            strategy,
            policy,
            venue_source,
        )?;
        let config = configuration.record();
        let spec = &config["instruments"][0];
        if binding.record() != expected.record()
            || spec["id"] != instrument.to_string()
            || spec["price_precision"] != policy.precision
            || policy.rules.instrument_id() != instrument
            || calendar.venue_id() != instrument.venue()
            || *strategy.definition().input() != replay.strategy_input(calendar)?
            || venue_config["matching"]["type"] != "NEXT_BAR_CASH_SPOT"
        {
            return Err(err("SPOT_LIMIT_BINDING"));
        }
        let precision = spec["quantity_precision"]
            .as_u64()
            .and_then(|p| u8::try_from(p).ok())
            .ok_or_else(|| err("SPOT_QUANTITY_PRECISION"))?;
        let callback = InstrumentCallback::new(strategy, factors)?
            .with_order_management(onlyalpha_strategy::management::ExitMode::SpotTarget)?;
        let venue = MemoryBacktestVenue::new(
            configuration,
            panel,
            kernel,
            venue_config,
            replay.inputs(),
            terminal_at,
            VenueFingerprints {
                source: venue_source,
                inputs: &input_pin,
            },
        )?;
        let account: OnlyAccountId = boundary(text(&config["account"])?.parse())?;
        let admission: Admission<'a> = Box::new(move |intent, at, _| {
            let quantity = boundary(OnlyQuantity::new(
                intent
                    .quantity()
                    .ok_or_else(|| err("SPOT_QUANTITY"))?
                    .clone(),
                precision,
            ))?;
            let row = panel
                .timestamps()
                .binary_search(at)
                .map_err(|_| err("SPOT_STRATEGY_TIME"))?;
            let price = policy.price(
                intent.side(),
                replay.inputs().records()[row].bar().close().value(),
            )?;
            if intent.limit_price() != Some(price.value()) {
                return Err(err("SPOT_LIMIT_ADMISSION"));
            }
            let order = boundary(OnlyOrderRequest::new(OnlyOrderRequestInput {
                request_id: boundary(intent.reason_code().parse())?,
                instrument_id: intent.instrument().clone(),
                side: intent.side(),
                order_type: intent.order_type(),
                quantity: Some(quantity),
                quote_budget: None,
                base_quantity_precision: None,
                time_in_force: intent.time_in_force(),
                account_id: Some(account.clone()),
                offset: OnlyOffset::None,
                price: Some(price),
                stop_price: None,
                expire_time: None,
                tags: Vec::new(),
                metadata: BTreeMap::new(),
                execution_intent: None,
            }))?;
            let payload = admit(&policy.rules, &order, at)?;
            if payload["request"] != order.to_record() {
                return Err(err("SPOT_LIMIT_ADMISSION"));
            }
            Ok(payload)
        });
        let owner = SpotSessionOwner::assemble(
            Session::new(configuration, binding)?,
            venue.scope().clone(),
            venue_source,
            BTreeMap::new(),
            admission,
        )?;
        let pending = Rc::new(Cell::new(None));
        let task = self.backtest_with_ports(
            FrozenReplay::new(panel, panel.snapshot(), panel.content_digest())?,
            configuration,
            callback.bound_factors(),
            SpotStrategy {
                callback,
                replay,
                policy,
                precision,
                run: binding.fingerprint(),
                pending: Rc::clone(&pending),
            },
            VirtualExecution::new(owner, venue)?,
        )?;
        Ok(SpotLimitBacktestTask {
            task,
            pending,
            decisions: Vec::new(),
        })
    }
}

#[cfg(test)]
#[path = "../../tests/spot_limit_callback.rs"]
mod tests;
