use super::{Adjustment, AdjustmentRevision, Identity, SourceEvidence, Universe, UniverseError};
use onlyalpha_domain::{
    base::OnlyDomainModel,
    calendar::OnlyTradingCalendar,
    enums::{OnlySecurityStatus, OnlySessionType},
    identifiers::{OnlyInstrumentId, OnlyVenueId},
    numeric::OnlyDecimal,
    time::{ONLY_TIMEZONE_DATASET, OnlyTimestamp, OnlyTradingDay},
    value::OnlyCurrency,
};
use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet, HashMap},
    fmt,
};

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum PriceBasis {
    Raw,
    Adjusted,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum VolumeUnit {
    Shares,
    Contracts,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Capitalization {
    Total,
    FreeFloat,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum Field {
    ClosingPrice {
        currency: OnlyCurrency,
        basis: PriceBasis,
    },
    Volume {
        unit: VolumeUnit,
        sessions: u32,
    },
    MarketCapitalization {
        currency: OnlyCurrency,
        basis: Capitalization,
    },
    Industry {
        taxonomy: String,
        version: String,
    },
    SecurityStatus,
}
static SECURITY_STATUS_FIELD: Field = Field::SecurityStatus;

impl Field {
    fn validate(&self) -> Result<(), UniverseError> {
        match self {
            Self::Volume { sessions: 0, .. } => {
                Err(UniverseError::Invalid("volume window is empty"))
            }
            Self::Industry { taxonomy, version }
                if taxonomy.trim().is_empty() || version.trim().is_empty() =>
            {
                Err(UniverseError::Invalid(
                    "industry taxonomy and version are required",
                ))
            }
            _ => Ok(()),
        }
    }

    fn encode(&self, hash: &mut Identity) {
        match self {
            Self::ClosingPrice { currency, basis } => {
                hash.text("close");
                encode_currency(hash, currency);
                hash.text(match basis {
                    PriceBasis::Raw => "raw",
                    PriceBasis::Adjusted => "adjusted",
                });
            }
            Self::Volume { unit, sessions } => {
                hash.text("volume");
                hash.text(match unit {
                    VolumeUnit::Shares => "shares",
                    VolumeUnit::Contracts => "contracts",
                });
                hash.count(u64::from(*sessions));
            }
            Self::MarketCapitalization { currency, basis } => {
                hash.text("capitalization");
                encode_currency(hash, currency);
                hash.text(match basis {
                    Capitalization::Total => "total",
                    Capitalization::FreeFloat => "free_float",
                });
            }
            Self::Industry { taxonomy, version } => {
                hash.text("industry");
                hash.text(taxonomy);
                hash.text(version);
            }
            Self::SecurityStatus => hash.text("status"),
        }
    }

    fn numeric(&self) -> bool {
        matches!(
            self,
            Self::ClosingPrice { .. } | Self::Volume { .. } | Self::MarketCapitalization { .. }
        )
    }
}

fn encode_currency(hash: &mut Identity, currency: &OnlyCurrency) {
    hash.text(currency.code());
    hash.count(u64::from(currency.precision()));
    hash.text(currency.currency_type().as_str());
}

fn decimal_text(value: &OnlyDecimal) -> Result<String, UniverseError> {
    value
        .to_bounded_plain_string(140, 28)
        .ok_or(UniverseError::Invalid(
            "selection decimal exceeds supported precision",
        ))
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Criterion {
    AtLeast {
        field: Field,
        minimum: OnlyDecimal,
    },
    IndustryIn {
        field: Field,
        allowed: BTreeSet<String>,
    },
    ActiveSecurity,
}

impl Criterion {
    fn field(&self) -> &Field {
        match self {
            Self::AtLeast { field, .. } | Self::IndustryIn { field, .. } => field,
            Self::ActiveSecurity => &SECURITY_STATUS_FIELD,
        }
    }

    fn identity(&self) -> Result<String, UniverseError> {
        self.field().validate()?;
        let mut hash = Identity::new("onlyalpha/universe/criterion/1");
        self.field().encode(&mut hash);
        match self {
            Self::AtLeast { field, minimum } if field.numeric() && !minimum.is_negative() => {
                hash.text("at_least");
                hash.text(&decimal_text(minimum)?);
            }
            Self::IndustryIn {
                field: Field::Industry { .. },
                allowed,
            } if !allowed.is_empty() && allowed.iter().all(|value| !value.trim().is_empty()) => {
                hash.text("industry_in");
                hash.count(allowed.len() as u64);
                for value in allowed {
                    hash.text(value);
                }
            }
            Self::ActiveSecurity => hash.text("active"),
            _ => {
                return Err(UniverseError::Invalid(
                    "invalid universe selection criterion",
                ));
            }
        }
        Ok(hash.finish())
    }

    fn matches(&self, value: &FactValue) -> Result<bool, UniverseError> {
        match (self, value) {
            (Self::AtLeast { minimum, .. }, FactValue::Decimal(value)) if !value.is_negative() => {
                decimal_text(value)?;
                Ok(value >= minimum)
            }
            (Self::IndustryIn { allowed, .. }, FactValue::Industry(value))
                if !value.trim().is_empty() =>
            {
                Ok(allowed.contains(value))
            }
            (Self::ActiveSecurity, FactValue::Status(value)) => {
                Ok(*value == OnlySecurityStatus::Active)
            }
            _ => Err(UniverseError::Invalid(
                "observation value does not match the filter field",
            )),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FactValue {
    Decimal(OnlyDecimal),
    Industry(String),
    Status(OnlySecurityStatus),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Observation {
    pub instrument: OnlyInstrumentId,
    pub field: Field,
    pub value: FactValue,
    pub effective_at: OnlyTimestamp,
    pub available_at: OnlyTimestamp,
    pub evidence: SourceEvidence,
}

impl Observation {
    fn encode(&self, hash: &mut Identity) -> Result<(), UniverseError> {
        hash.text(&self.instrument.to_string());
        self.field.encode(hash);
        match &self.value {
            FactValue::Decimal(value) => hash.text(&decimal_text(value)?),
            FactValue::Industry(value) => hash.text(value),
            FactValue::Status(value) => hash.text(value.as_str()),
        }
        hash.timestamp(&self.effective_at);
        hash.timestamp(&self.available_at);
        self.evidence.encode(hash);
        Ok(())
    }
}

/// 调池周期的市场本地日期范围及参与确定收盘的正式会话类型。
#[derive(Clone, Copy, Debug)]
pub struct ReconstitutionPeriod<'a> {
    pub calendar: &'a OnlyTradingCalendar,
    pub from: OnlyTradingDay,
    pub through: OnlyTradingDay,
    pub session_types: &'a [OnlySessionType],
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct PeriodClose {
    pub close: OnlyTimestamp,
    pub venue: OnlyVenueId,
    pub period: OnlyTradingDay,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScheduledReconstitution {
    session: PeriodClose,
    calendar_fingerprint: String,
}

impl ScheduledReconstitution {
    pub fn session(&self) -> &PeriodClose {
        &self.session
    }
}

#[derive(Clone, Debug)]
pub struct ReconstitutionSchedule(Vec<ScheduledReconstitution>);

impl ReconstitutionSchedule {
    /// 从冻结的市场日历为每个周期选择最后一个有指定交易会话的日期。
    /// 全周期休市不会生成事件。同场所同周期的相同输入合并，冲突拒绝。
    pub fn new<'a>(
        periods: impl IntoIterator<Item = ReconstitutionPeriod<'a>>,
    ) -> Result<Self, UniverseError> {
        let mut events = BTreeMap::new();
        for period in periods {
            if period.from > period.through
                || !period.calendar.is_effective_on(period.from)
                || !period.calendar.is_effective_on(period.through)
                || period.session_types.is_empty()
            {
                return Err(UniverseError::Invalid(
                    "invalid reconstitution calendar or period",
                ));
            }
            let key = (period.calendar.venue_id().clone(), period.through);
            let binding = (period.fingerprint(), period.last_close()?);
            if let Some(previous) = events.insert(key, binding.clone())
                && previous != binding
            {
                return Err(UniverseError::Invalid(
                    "conflicting reconstitution calendar period",
                ));
            }
        }
        let mut events: Vec<_> = events
            .into_iter()
            .filter_map(|((venue, period), (calendar_fingerprint, close))| {
                Some(ScheduledReconstitution {
                    session: PeriodClose {
                        close: close?,
                        venue,
                        period,
                    },
                    calendar_fingerprint,
                })
            })
            .collect();
        events.sort_by(|left, right| left.session.cmp(&right.session));
        Ok(Self(events))
    }

    pub fn at(&self, instant: &OnlyTimestamp) -> &[ScheduledReconstitution] {
        let from = self
            .0
            .partition_point(|event| &event.session.close < instant);
        let until = self
            .0
            .partition_point(|event| &event.session.close <= instant);
        &self.0[from..until]
    }
}

impl ReconstitutionPeriod<'_> {
    fn last_close(self) -> Result<Option<OnlyTimestamp>, UniverseError> {
        let mut day = self.through;
        loop {
            if self.calendar.is_trading_day(day) {
                let intervals = self
                    .calendar
                    .session_intervals_for_trading_day(day)
                    .map_err(|_| {
                        UniverseError::Invalid("cannot resolve reconstitution session boundaries")
                    })?;
                let close = self
                    .calendar
                    .sessions_for_trading_day(day)
                    .iter()
                    .zip(intervals)
                    .filter(|(session, _)| {
                        *session.allows_market_data()
                            && self.session_types.contains(session.session_type())
                    })
                    .map(|(_, (_, close))| close)
                    .max();
                if let Some(close) = close {
                    return Ok(Some(OnlyTimestamp::from_datetime(close)));
                }
            }
            if day == self.from {
                return Ok(None);
            }
            day = day
                .value()
                .yesterday()
                .ok()
                .and_then(|date| OnlyTradingDay::new(date).ok())
                .ok_or(UniverseError::Invalid(
                    "cannot resolve previous date in reconstitution period",
                ))?;
        }
    }

    fn fingerprint(self) -> String {
        let mut hash = Identity::new("onlyalpha/universe/calendar-period/1");
        hash.text(ONLY_TIMEZONE_DATASET);
        hash.text(&self.calendar.to_record().to_string());
        hash.text(&self.from.value().to_string());
        hash.text(&self.through.value().to_string());
        let sessions: BTreeSet<_> = self
            .session_types
            .iter()
            .map(|session| session.as_str())
            .collect();
        hash.count(sessions.len() as u64);
        for session in sessions {
            hash.text(session);
        }
        hash.finish()
    }
}

pub struct ReconstitutionInput<'a> {
    pub pool_id: &'a str,
    pub source: &'a str,
    pub trigger: &'a ScheduledReconstitution,
    pub known_at: &'a OnlyTimestamp,
    pub effective_at: &'a OnlyTimestamp,
    pub base: &'a Universe,
    pub previous: &'a Universe,
    pub observations: &'a [Observation],
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MissingFact {
    pub instrument: OnlyInstrumentId,
    pub field: Field,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ReconstitutionError {
    Universe(UniverseError),
    MissingFacts(Vec<MissingFact>),
    ConflictingFact(MissingFact),
}

impl From<UniverseError> for ReconstitutionError {
    fn from(error: UniverseError) -> Self {
        Self::Universe(error)
    }
}

impl fmt::Display for ReconstitutionError {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Universe(error) => fmt::Display::fmt(error, output),
            Self::MissingFacts(facts) => write!(
                output,
                "UNKNOWN reconstitution has {} missing required facts",
                facts.len()
            ),
            Self::ConflictingFact(fact) => write!(
                output,
                "conflicting reconstitution fact for {} {:?}",
                fact.instrument, fact.field
            ),
        }
    }
}

impl std::error::Error for ReconstitutionError {}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FilterDecision {
    pub instrument: OnlyInstrumentId,
    pub rejected_by: Vec<Criterion>,
    pub facts: Vec<Observation>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Reconstitution {
    pub adjustment: AdjustmentRevision,
    pub decisions: Vec<FilterDecision>,
}

#[derive(Clone, Debug)]
pub struct UniverseFilter {
    fingerprint: String,
    criteria: BTreeMap<String, Criterion>,
}

impl UniverseFilter {
    pub fn new(criteria: impl IntoIterator<Item = Criterion>) -> Result<Self, UniverseError> {
        let mut ordered = BTreeMap::new();
        for criterion in criteria {
            ordered.insert(criterion.identity()?, criterion);
        }
        if ordered.is_empty() {
            return Err(UniverseError::Invalid("selection filter is empty"));
        }
        let mut hash = Identity::new("onlyalpha/universe/filter/1");
        hash.count(ordered.len() as u64);
        for id in ordered.keys() {
            hash.text(id);
        }
        Ok(Self {
            criteria: ordered,
            fingerprint: hash.finish(),
        })
    }

    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    pub fn reconstitute(
        &self,
        input: ReconstitutionInput<'_>,
    ) -> Result<Reconstitution, ReconstitutionError> {
        let session = input.trigger.session();
        let close = &session.close;
        let cutoff = input.known_at;
        if cutoff < close
            || input.effective_at < cutoff
            || input.pool_id.trim().is_empty()
            || input.source.trim().is_empty()
        {
            return Err(UniverseError::Invalid("invalid reconstitution identity or time").into());
        }
        let base = input.base.members_at(close, cutoff)?;
        // 同一步复投也使用批次生效前的池，不能消费本批次已发布后的结果。
        let previous_at = OnlyTimestamp::from_unix_nanos(input.effective_at.unix_nanos() - 1_u8);
        let previous = input.previous.members_at(&previous_at, cutoff)?;
        let candidates: BTreeMap<_, _> = base
            .members()
            .iter()
            .filter(|id| id.venue() == &session.venue)
            .map(|id| (id.to_string(), id))
            .collect();
        let facts = self.visible_facts(input.observations, &candidates, close, cutoff)?;
        let mut missing = Vec::new();
        let mut selected = BTreeSet::new();
        let mut decisions = Vec::with_capacity(candidates.len());
        for (key, instrument) in &candidates {
            let mut decision = FilterDecision {
                instrument: (*instrument).clone(),
                rejected_by: Vec::new(),
                facts: Vec::new(),
            };
            for criterion in self.criteria.values() {
                let field = criterion.field();
                let Some((fact, ambiguous)) = facts.get(&(*instrument, field)) else {
                    let reason = MissingFact {
                        instrument: (*instrument).clone(),
                        field: field.clone(),
                    };
                    if !missing.contains(&reason) {
                        missing.push(reason);
                    }
                    continue;
                };
                if *ambiguous {
                    return Err(ReconstitutionError::ConflictingFact(MissingFact {
                        instrument: (*instrument).clone(),
                        field: field.clone(),
                    }));
                }
                if !criterion.matches(&fact.value)? {
                    decision.rejected_by.push(criterion.clone());
                }
                if !decision.facts.contains(*fact) {
                    decision.facts.push((**fact).clone());
                }
            }
            if decision.rejected_by.is_empty() {
                selected.insert(key.as_str());
            }
            decisions.push(decision);
        }
        if !missing.is_empty() {
            return Err(ReconstitutionError::MissingFacts(missing));
        }
        let previous_members: BTreeSet<_> =
            previous.members().iter().map(ToString::to_string).collect();
        let added = candidates
            .iter()
            .filter(|(id, _)| {
                selected.contains(id.as_str()) && !previous_members.contains(id.as_str())
            })
            .map(|(_, id)| (*id).clone())
            .collect();
        let removed = previous
            .members()
            .iter()
            .filter(|id| {
                id.venue() == &session.venue && !selected.contains(id.to_string().as_str())
            })
            .cloned()
            .collect();
        let mut identity = Identity::new("onlyalpha/universe/reconstitution/1");
        identity.text(input.pool_id);
        identity.text(session.venue.value());
        identity.text(&session.period.value().to_string());
        let batch_id = identity.finish();
        let mut proof = Identity::new("onlyalpha/universe/reconstitution-result/1");
        proof.text(&batch_id);
        proof.text(&self.fingerprint);
        proof.text(&input.trigger.calendar_fingerprint);
        proof.timestamp(close);
        proof.timestamp(cutoff);
        proof.timestamp(input.effective_at);
        proof.text(base.proof_fingerprint());
        proof.text(previous.proof_fingerprint());
        proof.count(decisions.len() as u64);
        for decision in &decisions {
            proof.text(&decision.instrument.to_string());
            proof.count(decision.facts.len() as u64);
            for fact in &decision.facts {
                fact.encode(&mut proof)?;
            }
            proof.count(decision.rejected_by.len() as u64);
            for criterion in &decision.rejected_by {
                proof.text(&criterion.identity()?);
            }
        }
        Ok(Reconstitution {
            adjustment: AdjustmentRevision {
                batch_id,
                revision_id: "1".into(),
                predecessor: None,
                effective_at: input.effective_at.clone(),
                available_at: cutoff.clone(),
                sequence: None,
                adjustment: Adjustment::Change { added, removed },
                evidence: SourceEvidence {
                    source: input.source.into(),
                    version: self.fingerprint.clone(),
                    reference: proof.finish(),
                },
            },
            decisions,
        })
    }

    fn visible_facts<'a>(
        &self,
        observations: &'a [Observation],
        candidates: &BTreeMap<String, &OnlyInstrumentId>,
        close: &OnlyTimestamp,
        cutoff: &OnlyTimestamp,
    ) -> Result<VisibleFacts<'a>, UniverseError> {
        let mut facts = VisibleFacts::new();
        for fact in observations {
            if &fact.effective_at > close
                || &fact.available_at > cutoff
                || !self
                    .criteria
                    .values()
                    .any(|criterion| criterion.field() == &fact.field)
                || !candidates.contains_key(&fact.instrument.to_string())
            {
                continue;
            }
            if matches!(
                &fact.field,
                Field::ClosingPrice { .. } | Field::Volume { .. }
            ) && &fact.effective_at != close
            {
                continue;
            }
            fact.evidence.validate()?;
            let current = facts
                .entry((&fact.instrument, &fact.field))
                .or_insert((fact, false));
            match (&fact.effective_at, &fact.available_at)
                .cmp(&(&current.0.effective_at, &current.0.available_at))
            {
                Ordering::Greater => *current = (fact, false),
                Ordering::Equal => current.1 |= current.0 != fact,
                Ordering::Less => {}
            }
        }
        Ok(facts)
    }
}

type VisibleFacts<'a> = HashMap<(&'a OnlyInstrumentId, &'a Field), (&'a Observation, bool)>;
