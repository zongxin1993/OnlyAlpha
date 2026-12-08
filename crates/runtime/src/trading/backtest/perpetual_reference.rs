use super::{Error, boundary, err};
use crate::{RunConfiguration, trading::execution::EconomicOwner};
use onlyalpha_broker_virtual::MemoryVirtualActor;
use onlyalpha_domain::{
    base::OnlyDomainModel,
    market::{OnlyFundingRateFact, OnlyReferencePriceFact},
    time::{OnlyTimestamp, OnlyUtcDateTime},
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

#[derive(Default)]
pub(super) struct ReferenceFrame {
    clock: bool,
    marks: Vec<(OnlyReferencePriceFact, Value)>,
    rates: Vec<Funding>,
}

struct Funding {
    boundary: u64,
    id: String,
    rate: Value,
    mark_key: String,
    reason: Option<String>,
}

/// The frozen reference schedule advances with the original finite venue.
/// MARK updates and funding settlement have different economic cutoffs.
pub(super) struct PerpetualReferences {
    frames: VecDeque<(u64, ReferenceFrame)>,
    visible_marks: BTreeMap<String, Option<(String, Value)>>,
    historic_marks: BTreeSet<String>,
    conflicting_marks: BTreeMap<String, String>,
    last_mark: Option<OnlyReferencePriceFact>,
    pending: BTreeMap<(u64, String), Funding>,
    interval_ns: u64,
    next_boundary: u64,
    last_visible: u64,
    economic_clock: u64,
}

fn nanos(time: OnlyUtcDateTime) -> Result<u64, Error> {
    boundary(u64::try_from(
        OnlyTimestamp::from_datetime(time).unix_nanos(),
    ))
}

fn pair_key(record: &Value, time: &Value) -> String {
    super::hash(&json!([
        time,
        record["instrument_id"],
        record["data_version"],
        record["source"],
        record["source_sequence"],
        record["provider_evidence_id"],
        record["source_record_hash"]
    ]))
}

impl PerpetualReferences {
    pub(super) fn new(
        configuration: &RunConfiguration,
        clocks: &[u64],
        initial_at: u64,
        terminal_at: u64,
    ) -> Result<Self, Error> {
        let terms = &configuration.record()["perpetual"];
        let schedule = &terms["funding_schedule"];
        let duration = |key: &str| {
            schedule[key]
                .as_u64()
                .and_then(|seconds| seconds.checked_mul(1_000_000_000))
                .ok_or_else(|| err("PERPETUAL_FUNDING_SCHEDULE"))
        };
        let interval_ns = duration("interval_seconds")?;
        let offset = duration("boundary_offset_seconds")?;
        if interval_ns == 0 || offset >= interval_ns {
            return Err(err("PERPETUAL_FUNDING_SCHEDULE"));
        }
        let phase = initial_at % interval_ns;
        let wait = if phase <= offset {
            offset - phase
        } else {
            interval_ns - (phase - offset)
        };
        let next_boundary = initial_at
            .checked_add(wait)
            .ok_or_else(|| err("PERPETUAL_FUNDING_SCHEDULE"))?;
        let rows = terms["source_rows"]
            .as_array()
            .ok_or_else(|| err("PERPETUAL_REFERENCE_SOURCE"))?;
        if clocks.len() > 65_536
            || clocks.windows(2).any(|pair| pair[0] >= pair[1])
            || clocks.last().is_some_and(|clock| *clock > terminal_at)
        {
            return Err(err("PERPETUAL_CLOCK_SEQUENCE"));
        }
        let mut frames: BTreeMap<u64, ReferenceFrame> = BTreeMap::new();
        for clock in clocks {
            frames.entry(*clock).or_default().clock = true;
        }
        for row in rows {
            for raw in row["facts"]
                .as_array()
                .ok_or_else(|| err("PERPETUAL_REFERENCE_SOURCE"))?
            {
                if raw.get("funding_time").is_some() {
                    let rate = boundary(OnlyFundingRateFact::from_record(raw))?;
                    let at = nanos(*rate.ts_init())?;
                    if at <= terminal_at {
                        frames.entry(at).or_default().rates.push(Funding {
                            boundary: nanos(*rate.funding_time())?,
                            id: rate.fact_id().to_string(),
                            rate: raw.clone(),
                            mark_key: pair_key(raw, &raw["funding_time"]),
                            reason: None,
                        });
                    }
                } else if raw["kind"] == "MARK" {
                    let mark = boundary(OnlyReferencePriceFact::from_record(raw))?;
                    let at = nanos(*mark.ts_init())?;
                    if at <= terminal_at {
                        frames
                            .entry(at)
                            .or_default()
                            .marks
                            .push((mark, raw.clone()));
                    }
                }
            }
        }
        for frame in frames.values_mut() {
            frame
                .marks
                .sort_by(|(left, _), (right, _)| left.stable_order().cmp(&right.stable_order()));
        }
        Ok(Self {
            frames: frames.into_iter().collect(),
            visible_marks: BTreeMap::new(),
            historic_marks: BTreeSet::new(),
            conflicting_marks: BTreeMap::new(),
            last_mark: None,
            pending: BTreeMap::new(),
            interval_ns,
            next_boundary,
            last_visible: 0,
            economic_clock: 0,
        })
    }

    pub(super) fn next_frame(&self) -> Option<(u64, bool)> {
        self.frames.front().map(|(at, frame)| (*at, frame.clock))
    }

    pub(super) fn observe_economic_clock(&mut self, at: u64) {
        self.economic_clock = at;
    }

    /// Stage the same-time MARKs before original executions; defer FUNDING
    /// until the venue outbox and the economic application prefix have caught up.
    pub(super) fn prepare(
        &mut self,
        at: u64,
        actor: &MemoryVirtualActor,
        owner: &mut impl EconomicOwner,
    ) -> Result<(), Error> {
        if self.next_frame().is_none_or(|(next, _)| next != at) {
            return Ok(());
        }
        let (_, frame) = self.frames.pop_front().expect("visible reference frame");
        self.last_visible = self.last_visible.max(at);
        for (mark, raw) in frame.marks {
            let id = mark.fact_id().to_string();
            if self
                .last_mark
                .as_ref()
                .is_some_and(|current| mark.ts_event() < current.ts_event())
            {
                self.historic_marks.insert(id.clone());
            } else {
                match owner.apply_finite_reference(&raw, actor.broker(), at, None) {
                    Ok(()) => self.last_mark = Some(mark),
                    Err(error)
                        if matches!(
                            error.0.as_str(),
                            "EXECUTION_MARK_SCOPE"
                                | "EXECUTION_MARK_STALE"
                                | "EXECUTION_SOURCE_ORIGINAL"
                        ) =>
                    {
                        self.conflicting_marks.insert(id, error.0);
                        continue;
                    }
                    Err(error) => return Err(error),
                }
            }
            self.visible_marks
                .entry(pair_key(&raw, &raw["ts_event"]))
                .and_modify(|mark| *mark = None)
                .or_insert(Some((id, raw)));
        }
        for funding in frame.rates {
            self.pending
                .insert((funding.boundary, funding.id.clone()), funding);
        }
        owner.set_funding_pending(self.has_unresolved());
        Ok(())
    }

    pub(super) fn settle(
        &mut self,
        actor: &MemoryVirtualActor,
        owner: &mut impl EconomicOwner,
    ) -> Result<(), Error> {
        let now = self.last_visible.max(boundary(u64::try_from(actor.now()))?);
        self.last_visible = now;
        while let Some((first, _)) = self.pending.first_key_value() {
            let competing_rates = self
                .pending
                .keys()
                .nth(1)
                .is_some_and(|second| second.0 == first.0);
            let mut entry = self.pending.first_entry().expect("pending funding");
            let funding = entry.get_mut();
            if funding.boundary > self.next_boundary && self.next_boundary <= now {
                break;
            }
            if competing_rates {
                funding.reason = Some("EXECUTION_FUNDING_CONFLICT".into());
                break;
            }
            let Some(candidate) = self.visible_marks.get(&funding.mark_key) else {
                funding.reason = Some("EXECUTION_FUNDING_MARK_MISSING".into());
                break;
            };
            let Some((mark_id, mark)) = candidate else {
                funding.reason = Some("EXECUTION_FUNDING_MARK_AMBIGUOUS".into());
                break;
            };
            // Reference visibility and the terminal drain do not certify an economic prefix.
            if self.economic_clock <= funding.boundary {
                funding.reason = Some("BROKER_ECONOMIC_PREFIX_UNPROVEN".into());
                break;
            }
            let result = actor
                .funding_history(funding.boundary, now)
                .map_err(|error| Error(error.to_string()))
                .and_then(|history| {
                    owner.apply_finite_reference(
                        &funding.rate,
                        actor.broker(),
                        now,
                        Some((mark, &history)),
                    )
                });
            match result {
                Ok(()) => {
                    if funding.boundary == self.next_boundary {
                        self.next_boundary = self
                            .next_boundary
                            .checked_add(self.interval_ns)
                            .ok_or_else(|| err("PERPETUAL_FUNDING_SCHEDULE"))?;
                    }
                    self.historic_marks.remove(mark_id);
                    entry.remove();
                }
                Err(error)
                    if matches!(
                        error.0.as_str(),
                        "BROKER_ECONOMIC_PREFIX_UNPROVEN"
                            | "BROKER_SOURCE_OBSERVATION_NOT_VISIBLE"
                            | "EXECUTION_FUNDING_UNAPPLIED_TRADE"
                            | "EXECUTION_FUNDING_TRADE_NOT_VISIBLE"
                            | "EXECUTION_FUNDING_MARK_MISSING"
                            | "EXECUTION_MARK_SCOPE"
                            | "EXECUTION_SOURCE_ORIGINAL"
                            | "EXECUTION_FUNDING_MARK_PAIR"
                            | "EXECUTION_FUNDING_MARK_NOT_HISTORICAL"
                            | "EXECUTION_FUNDING_TRADE_CONFLICT"
                            | "EXECUTION_FUNDING_BOUNDARY"
                            | "EXECUTION_FUNDING_CONFLICT"
                            | "BROKER_FACT_CONFLICT"
                    ) =>
                {
                    funding.reason = Some(error.0);
                    break;
                }
                Err(error) => return Err(error),
            }
        }
        owner.set_funding_pending(self.has_unresolved());
        Ok(())
    }

    fn has_unresolved(&self) -> bool {
        self.next_boundary <= self.last_visible
            || !self.pending.is_empty()
            || !self.historic_marks.is_empty()
            || !self.conflicting_marks.is_empty()
    }

    pub(super) fn verify_drained(&self) -> Result<(), Error> {
        if let Some((_, funding)) = self.pending.first_key_value() {
            return Err(Error(format!(
                "VENUE_FUNDING_UNRESOLVED: {} ({})",
                funding.id,
                funding.reason.as_deref().unwrap_or("unprocessed")
            )));
        }
        if !self.historic_marks.is_empty() {
            return Err(err("PERPETUAL_HISTORIC_MARK_UNRESOLVED"));
        }
        if let Some((id, reason)) = self.conflicting_marks.first_key_value() {
            return Err(Error(format!("VENUE_MARK_CONFLICT: {id} ({reason})")));
        }
        if self.next_boundary <= self.last_visible {
            return Err(Error(format!(
                "VENUE_FUNDING_BOUNDARY_MISSING: {}",
                self.next_boundary
            )));
        }
        Ok(())
    }
}
