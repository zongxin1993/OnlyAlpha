use super::{
    MarketBar, NamedFactorExpr, Result, StrategyPort, boundary,
    callback::{FrozenFactor, InstrumentCallback, long_target_intent},
    domain_decimal, error,
};
use onlyalpha_domain::{
    base::OnlyDomainModel,
    calendar::OnlyTradingCalendar,
    enums::{OnlyMarketType, OnlyOrderSide, OnlyOrderStatus},
    identifiers::OnlyInstrumentId,
    instrument::OnlyInstrumentSpecification,
    numeric::{OnlyDecimal, OnlyRoundingMode, only_divide, only_increment, only_multiply},
    strategy::{OrderIntent, ReadonlyAccountState, ReadonlyPosition},
    time::{OnlyTimestamp, OnlyTradingDay},
};
use onlyalpha_strategy::{
    callback::{
        CallbackStrategy, Candidate, DecisionTime, InstrumentDecision, OpenOrder, OpenOrderStatus,
        PortfolioContext, StrategySchedule, StrategyUniverse,
    },
    definition::StrategyInputBinding,
};
use onlyalpha_universe::{Universe, UniverseError, VerifiedMembership};
use serde_json::json;
use std::{collections::BTreeMap, sync::Arc};

fn digest(value: &serde_json::Value) -> String {
    onlyalpha_execution::digest(&onlyalpha_json::compact_bytes(value))
}

/// An immutable investment-domain binding supplied to the unified event loop.
#[derive(Clone, Debug)]
pub struct TradingUniverse {
    universe: Arc<Universe>,
    calendar: OnlyTradingCalendar,
    input: StrategyInputBinding,
}

impl TradingUniverse {
    pub fn new(
        universe: Arc<Universe>,
        calendar: OnlyTradingCalendar,
        bar_semantic_sha256: String,
    ) -> Result<Self> {
        if !crate::session::sha(&bar_semantic_sha256) {
            return Err(error("TRADING_UNIVERSE_INPUT"));
        }
        let input = StrategyInputBinding {
            universe_sha256: universe.fingerprint().into(),
            calendar_version: digest(&calendar.to_record()),
            bar_semantic_sha256,
            visibility_policy_sha256: digest(&json!(["TRADING_UNIVERSE_EXACT_EVENT_CUTOFF", 1])),
        };
        Ok(Self {
            universe,
            calendar,
            input,
        })
    }

    pub fn input(&self) -> &StrategyInputBinding {
        &self.input
    }

    pub(super) fn resolve(&self, at: &OnlyTimestamp) -> Result<Option<VerifiedMembership>> {
        match self.universe.members_at(at, at) {
            Ok(value) => Ok(Some(value)),
            Err(UniverseError::Unknown { .. }) => Ok(None),
            Err(fault) => Err(error(&format!("TRADING_UNIVERSE: {fault}"))),
        }
    }

    fn is_rebalance(&self, at: &OnlyTimestamp) -> Result<bool> {
        // Sessions are half-open. Check the last instant inside the session.
        let preceding = OnlyTimestamp::from_unix_nanos(at.unix_nanos() - 1);
        let Ok(day) = self.calendar.trading_day_at_timestamp(&preceding) else {
            return Ok(false);
        };
        if !self.calendar.is_effective_on(day) {
            return Err(error("TRADING_UNIVERSE_CALENDAR"));
        }
        let intervals = self
            .calendar
            .session_intervals_for_trading_day(day)
            .map_err(boundary)?;
        if !intervals
            .iter()
            .map(|(_, close)| close)
            .max()
            .is_some_and(|end| OnlyTimestamp::from_datetime(*end) == *at)
        {
            return Ok(false);
        }
        let remaining = 6 - day.value().weekday().to_monday_zero_offset();
        let mut date = day.value();
        for _ in 0..remaining {
            date = date.tomorrow().map_err(boundary)?;
            let next = OnlyTradingDay::new(date).map_err(boundary)?;
            if !self.calendar.is_effective_on(next) {
                return Err(error("TRADING_UNIVERSE_CALENDAR"));
            }
            if self.calendar.is_trading_day(next) {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

/// A same-cut view supplied by the economic and eligibility fact owners.
/// Eligible instruments are the positively established set at this cut.
#[derive(Clone, Debug)]
pub struct PortfolioBook {
    account: ReadonlyAccountState,
    open_orders: Vec<OpenOrder>,
    eligible: Vec<OnlyInstrumentId>,
}

impl PortfolioBook {
    pub fn new(
        account: ReadonlyAccountState,
        mut open_orders: Vec<OpenOrder>,
        mut eligible: Vec<OnlyInstrumentId>,
    ) -> Result<Self> {
        open_orders.sort_by(|a, b| a.request_id.cmp(&b.request_id));
        if open_orders
            .windows(2)
            .any(|pair| pair[0].request_id == pair[1].request_id)
            || open_orders.iter().any(|order| {
                order.filled_quantity.is_negative()
                    || order
                        .remaining_quantity
                        .as_ref()
                        .is_some_and(|q| q.is_negative() || q.is_zero())
                    || matches!(
                        order.status,
                        OpenOrderStatus::Known(
                            OnlyOrderStatus::Filled
                                | OnlyOrderStatus::Cancelled
                                | OnlyOrderStatus::Rejected
                                | OnlyOrderStatus::Expired
                                | OnlyOrderStatus::Failed
                        )
                    )
            })
        {
            return Err(error("TRADING_PORTFOLIO_OPEN_ORDER"));
        }
        eligible.sort_by_key(ToString::to_string);
        eligible.dedup();
        Ok(Self {
            account,
            open_orders,
            eligible,
        })
    }

    pub fn account(&self) -> &ReadonlyAccountState {
        &self.account
    }

    pub fn open_orders(&self) -> &[OpenOrder] {
        &self.open_orders
    }

    fn is_eligible(&self, instrument: &OnlyInstrumentId) -> bool {
        self.eligible
            .binary_search_by_key(&instrument.to_string(), ToString::to_string)
            .is_ok()
    }
}

/// A known position or unfinished order keeps its instrument managed outside the candidate set.
pub fn retained_instruments(
    members: &[OnlyInstrumentId],
    positions: &[ReadonlyPosition],
    open_orders: &[OpenOrder],
) -> Vec<OnlyInstrumentId> {
    let mut retained: Vec<_> = positions
        .iter()
        .filter(|p| !p.quantity().is_zero())
        .map(ReadonlyPosition::instrument)
        .chain(open_orders.iter().map(|order| &order.instrument))
        .filter(|id| !members.contains(id))
        .cloned()
        .collect();
    retained.sort_by_key(ToString::to_string);
    retained.dedup();
    retained
}

/// Frozen candidate projection and target sizing for one same-currency long-only cluster.
pub struct PortfolioCallback<'a> {
    callback: InstrumentCallback<'a>,
    universe: TradingUniverse,
    specs: BTreeMap<String, OnlyInstrumentSpecification>,
    fingerprint: String,
    admission_timing: PortfolioAdmissionTiming,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PortfolioAdmissionTiming {
    AtDecision,
    /// The next ordered market observation supplied by the frozen simulation event source.
    NextObservation,
}

impl<'a> PortfolioCallback<'a> {
    pub fn new(
        strategy: &'a dyn CallbackStrategy,
        factors: &'a [FrozenFactor],
        universe: TradingUniverse,
        specs: impl IntoIterator<Item = OnlyInstrumentSpecification>,
        admission_timing: PortfolioAdmissionTiming,
    ) -> Result<Self> {
        use crate::session::sha;
        let callback = InstrumentCallback::new_with_schedule(
            strategy,
            factors,
            StrategySchedule::PortfolioWeeklyClose,
        )?;
        if strategy.definition().input() != universe.input()
            || !sha(strategy.execution_fingerprint())
        {
            return Err(error("TRADING_PORTFOLIO_BINDING"));
        }
        let mut canonical = BTreeMap::new();
        for spec in specs {
            let instrument = spec.instrument_id();
            if *spec.market_type() != OnlyMarketType::Cash
                || spec.quote_currency() != spec.settlement_currency()
                || spec.contract_multiplier().value()
                    != &"1".parse::<OnlyDecimal>().map_err(boundary)?
                || canonical.insert(instrument.to_string(), spec).is_some()
            {
                return Err(error("TRADING_PORTFOLIO_INSTRUMENT"));
            }
        }
        if canonical.is_empty() {
            return Err(error("TRADING_PORTFOLIO_INSTRUMENT"));
        }
        let fingerprint = digest(&json!([
            "TRADING_PORTFOLIO",
            1,
            strategy.definition().fingerprint(),
            strategy.execution_fingerprint(),
            match admission_timing {
                PortfolioAdmissionTiming::AtDecision => "AT_DECISION",
                PortfolioAdmissionTiming::NextObservation => "NEXT_OBSERVATION",
            },
            canonical
                .values()
                .map(OnlyDomainModel::to_record)
                .collect::<Vec<_>>(),
        ]));
        Ok(Self {
            callback,
            universe,
            specs: canonical,
            fingerprint,
            admission_timing,
        })
    }

    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    pub fn factors(&self) -> Vec<NamedFactorExpr> {
        self.callback.bound_factors()
    }

    pub(super) fn universe(&self) -> &TradingUniverse {
        &self.universe
    }

    pub(super) fn validate_configuration(
        &self,
        configuration: &crate::RunConfiguration,
    ) -> Result<()> {
        let value = configuration.record();
        if self.admission_timing == PortfolioAdmissionTiming::NextObservation
            && value["runtime_kind"] != "BACKTEST"
        {
            return Err(error("TRADING_PORTFOLIO_DEFER_REQUIRES_FINITE_REPLAY"));
        }
        let currency = &value["currency"];
        let instruments = value["instruments"]
            .as_array()
            .ok_or_else(|| error("TRADING_PORTFOLIO_CONFIG"))?;
        if value["profiles"].as_object().is_none_or(|profiles| {
            profiles.len() != 1
                || profiles
                    .values()
                    .any(|profile| profile["revision"] != self.callback.definition().fingerprint())
        }) || self.specs.len() != instruments.len()
            || instruments.iter().any(|entry| {
                entry["id"]
                    .as_str()
                    .and_then(|id| self.specs.get(id))
                    .is_none_or(|spec| {
                        spec.quote_currency().to_record() != *currency
                            || entry["quantity_precision"] != json!(spec.quantity_precision())
                            || entry["price_precision"] != json!(spec.price_precision())
                            || entry["multiplier"] != "1"
                    })
            })
        {
            return Err(error("TRADING_PORTFOLIO_CONFIG"));
        }
        Ok(())
    }

    pub(super) fn admission_timing(&self) -> PortfolioAdmissionTiming {
        self.admission_timing
    }

    pub(super) fn validate_axis(&self, instruments: &[OnlyInstrumentId]) -> Result<()> {
        if !instruments
            .iter()
            .map(ToString::to_string)
            .eq(self.specs.keys().cloned())
        {
            return Err(error("TRADING_PORTFOLIO_AXIS"));
        }
        Ok(())
    }

    pub(super) fn decisions(
        &self,
        bar: &MarketBar,
        members: &VerifiedMembership,
        book: &PortfolioBook,
        named: &[Vec<onlyalpha_domain::strategy::NamedFactor>],
        observations: usize,
    ) -> Result<Vec<OrderIntent>> {
        if !self.universe.is_rebalance(bar.timestamp())? {
            return Ok(Vec::new());
        }
        let definition = self.callback.definition();
        let time = DecisionTime {
            as_of: bar.timestamp(),
            visible_until: bar.timestamp(),
            calendar_version: &self.universe.input.calendar_version,
        };
        definition
            .validate_context(
                StrategySchedule::PortfolioWeeklyClose,
                &time,
                definition.params(),
            )
            .map_err(boundary)?;
        let rows = bar
            .instruments()
            .iter()
            .zip(named)
            .filter(|(instrument, _)| {
                members.members().contains(instrument) && book.is_eligible(instrument)
            })
            .map(|(instrument, values)| {
                Ok(Candidate {
                    instrument: instrument.clone(),
                    factors: self.callback.factor_values(values, observations)?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let selected =
            StrategyUniverse::new(definition.factors().keys().cloned(), rows).map_err(boundary)?;
        let decision = self
            .callback
            .strategy()
            .on_rebalance(&PortfolioContext {
                time,
                universe: &selected,
                positions: book.account.positions(),
                open_orders: &book.open_orders,
                allocatable_equity: book.account.total_equity(),
                account: (&book.account).into(),
                params: definition.params(),
            })
            .map_err(boundary)?;
        let Some(weights) = decision.weights() else {
            return Ok(Vec::new());
        };
        let mut targets = BTreeMap::new();
        for target in weights {
            if !selected
                .rows()
                .iter()
                .any(|row| row.instrument == target.instrument)
            {
                return Err(error("TRADING_PORTFOLIO_TARGET"));
            }
            let index = bar
                .instruments()
                .iter()
                .position(|id| id == &target.instrument)
                .ok_or_else(|| error("TRADING_PORTFOLIO_AXIS"))?;
            let close = bar.cohort()[index]
                .get("close")
                .and_then(Option::as_ref)
                .ok_or_else(|| error("TRADING_PORTFOLIO_VALUATION"))?;
            let price = domain_decimal(close)?;
            if price.is_zero() || price.is_negative() || book.account.total_equity().is_negative() {
                return Err(error("TRADING_PORTFOLIO_VALUATION"));
            }
            let value =
                only_multiply(book.account.total_equity(), &target.weight).map_err(boundary)?;
            let quantity = only_divide(&value, &price).map_err(boundary)?;
            let spec = &self.specs[&target.instrument.to_string()];
            let quantity =
                only_increment(&quantity, spec.step_size().value(), OnlyRoundingMode::Down)
                    .map_err(boundary)?;
            targets.insert(target.instrument.to_string(), quantity);
        }
        let market = digest(&json!([
            bar.timestamp().to_record(),
            bar.instruments()
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            bar.cohort()
                .iter()
                .map(|fields| fields
                    .iter()
                    .map(|(name, value)| (
                        name,
                        value
                            .as_ref()
                            .map(|value| value.normalized().to_plain_string())
                    ))
                    .collect::<BTreeMap<_, _>>())
                .collect::<Vec<_>>(),
        ]));
        let mut intents = Vec::new();
        for id in bar.instruments() {
            if book.open_orders.iter().any(|order| &order.instrument == id) {
                continue;
            }
            let position = book
                .account
                .positions()
                .iter()
                .find(|position| position.instrument() == id);
            let quantity = match (targets.remove(&id.to_string()), position) {
                (Some(target), _) => target,
                (None, Some(_)) => "0".parse().map_err(boundary)?,
                (None, None) => continue,
            };
            let target = InstrumentDecision::target_quantity(quantity, decision.reason())
                .map_err(boundary)?;
            let decision_id = digest(&json!([
                "PORTFOLIO_ORDER",
                1,
                self.fingerprint,
                bar.timestamp().to_record(),
                members.proof_fingerprint(),
                market,
                bar.source_position()
                    .map(super::MarketSourcePosition::input),
                id.to_record(),
                target.quantity().map(ToString::to_string),
            ]));
            if let Some(intent) = long_target_intent(
                &target,
                id,
                position,
                *self.specs[&id.to_string()].quantity_precision(),
                &decision_id,
            )? {
                intents.push(intent);
            }
        }
        Ok(intents)
    }
}

impl StrategyPort for PortfolioCallback<'_> {
    fn decide(
        &self,
        _: &OnlyInstrumentId,
        _: &[onlyalpha_domain::strategy::NamedFactor],
        _: &ReadonlyAccountState,
    ) -> Result<Vec<OrderIntent>> {
        Err(error("TRADING_PORTFOLIO_CONTEXT_REQUIRED"))
    }

    fn portfolio_callback(&self) -> Option<&PortfolioCallback<'_>> {
        Some(self)
    }
}

/// Membership at decision and actual admission are separate facts.
/// A verified close can proceed when membership is absent or unknown.
#[derive(Clone, Debug)]
pub struct PortfolioIntent {
    intent: OrderIntent,
    universe: TradingUniverse,
    decision_at: OnlyTimestamp,
    decision_membership: String,
    binding: String,
    admission_timing: PortfolioAdmissionTiming,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PortfolioAdmission {
    pub decision_at: OnlyTimestamp,
    pub decision_membership: String,
    pub admission_at: OnlyTimestamp,
    pub admission_membership: Option<String>,
    pub binding: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PortfolioInputEvidence {
    pub binding: String,
    pub at: OnlyTimestamp,
    pub membership: Option<String>,
}

impl PortfolioIntent {
    pub(super) fn new(
        intent: OrderIntent,
        universe: TradingUniverse,
        at: &OnlyTimestamp,
        membership: &VerifiedMembership,
        binding: &str,
        admission_timing: PortfolioAdmissionTiming,
    ) -> Self {
        Self {
            intent,
            universe,
            decision_at: at.clone(),
            decision_membership: membership.proof_fingerprint().into(),
            binding: binding.into(),
            admission_timing,
        }
    }

    pub fn intent(&self) -> &OrderIntent {
        &self.intent
    }

    pub fn binding(&self) -> &str {
        &self.binding
    }
    pub fn decision_at(&self) -> &OnlyTimestamp {
        &self.decision_at
    }
    pub fn decision_membership(&self) -> &str {
        &self.decision_membership
    }

    pub(super) fn admission_timing(&self) -> PortfolioAdmissionTiming {
        self.admission_timing
    }

    /// None means a well-formed proposal is rejected without allocating any economic command.
    pub fn check_admission(
        &self,
        at: &OnlyTimestamp,
        book: &PortfolioBook,
    ) -> Result<Option<PortfolioAdmission>> {
        let (evidence, admitted) = self.assess_admission(at, book)?;
        Ok(admitted.then_some(evidence))
    }

    pub(super) fn assess_admission(
        &self,
        at: &OnlyTimestamp,
        book: &PortfolioBook,
    ) -> Result<(PortfolioAdmission, bool)> {
        if at < &self.decision_at || book.account.timestamp() != at {
            return Err(error("TRADING_PORTFOLIO_ADMISSION_TIME"));
        }
        let actual = self.universe.resolve(at)?;
        let instrument = self.intent.instrument();
        let idle = book.open_orders.iter().all(|o| &o.instrument != instrument);
        let allowed = idle
            && match self.intent.side() {
                OnlyOrderSide::Buy => {
                    actual
                        .as_ref()
                        .is_some_and(|cut| cut.members().contains(instrument))
                        && book.is_eligible(instrument)
                }
                OnlyOrderSide::Sell => book.account.positions().iter().any(|p| {
                    p.instrument() == instrument
                        && self
                            .intent
                            .quantity()
                            .is_some_and(|quantity| p.quantity() >= quantity)
                }),
            };
        Ok((
            PortfolioAdmission {
                decision_at: self.decision_at.clone(),
                decision_membership: self.decision_membership.clone(),
                admission_at: at.clone(),
                admission_membership: actual.as_ref().map(|cut| cut.proof_fingerprint().into()),
                binding: self.binding.clone(),
            },
            allowed,
        ))
    }
}

#[cfg(test)]
#[path = "../tests/universe_trading.rs"]
mod tests;
