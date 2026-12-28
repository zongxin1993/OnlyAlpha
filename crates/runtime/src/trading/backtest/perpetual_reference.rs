use super::{Error, boundary, err};
use crate::{RunConfiguration, trading::execution::EconomicOwner};
use onlyalpha_broker_virtual::MemoryVirtualActor;
use onlyalpha_domain::{
    base::OnlyDomainModel,
    funding::{FundingCutoff, FundingReplay, FundingSchedule},
    market::{OnlyFundingRateFact, OnlyReferencePriceFact},
    market_source::{FundingMeaning, OnlyMarketSourceCut},
    time::{OnlyTimestamp, OnlyUtcDateTime},
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};

#[derive(Default)]
pub(super) struct ReferenceFrame {
    clock: bool,
    references: Vec<(OnlyReferencePriceFact, Value, bool)>,
    rates: Vec<(Funding, Option<FundingMeaning>)>,
}

struct Funding {
    slot: u64,
    cutoff: FundingCutoff,
    id: String,
    rate: Value,
    mark: FundingMark,
    reason: Option<String>,
}

enum FundingMark {
    Observed(String),
    Exact(Value),
}

/// The frozen reference schedule advances with the original finite venue.
/// MARK updates and funding settlement have different economic cutoffs.
pub(super) struct PerpetualReferences {
    frames: VecDeque<(u64, ReferenceFrame)>,
    visible_marks: BTreeMap<String, Option<(String, Value)>>,
    unpaired_mark_keys: BTreeSet<String>,
    historic_marks: BTreeSet<String>,
    conflicting_marks: BTreeMap<String, String>,
    last_mark: Option<OnlyReferencePriceFact>,
    pending: BTreeMap<(u64, String), Funding>,
    seen_funding: HashSet<FundingMeaning>,
    schedule: FundingSchedule,
    funding_replay: Option<FundingReplay>,
    next_boundary: Option<u64>,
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
        sample_start: u64,
        sample_end: u64,
        terminal_at: u64,
    ) -> Result<Self, Error> {
        let terms = &configuration.record()["perpetual"];
        let schedule = boundary(FundingSchedule::from_record(&terms["funding_schedule"]))?;
        let read = if terms["funding_replay"].is_object() {
            OnlyMarketSourceCut::read_replay_record
        } else {
            OnlyMarketSourceCut::read_record
        };
        let cut = boundary(read(
            &terms["source_rows"],
            terms["source_cut_sha256"]
                .as_str()
                .ok_or_else(|| err("PERPETUAL_REFERENCE_SOURCE"))?,
        ))?;
        let funding_replay = terms
            .get("funding_replay")
            .map(FundingReplay::from_record)
            .transpose()
            .map_err(|error| Error(error.to_string()))?;
        let next_boundary = match &funding_replay {
            Some(replay) => {
                if replay.sample() != (sample_start..sample_end) || sample_end > terminal_at {
                    return Err(err("PERPETUAL_FUNDING_SAMPLE_BINDING"));
                }
                replay.next_slot(sample_start)
            }
            None => schedule.next_at_or_after(initial_at),
        };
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
        if let Some(replay) = &funding_replay {
            for observation in boundary(cut.funding_observations(replay, terminal_at))? {
                let id = observation.rate["fact_id"]
                    .as_str()
                    .expect("validated funding fact id")
                    .to_owned();
                frames
                    .entry(observation.timing.observed_ns())
                    .or_default()
                    .rates
                    .push((
                        Funding {
                            slot: observation.timing.slot_ns(),
                            cutoff: observation.timing.cutoff().clone(),
                            id,
                            rate: observation.rate.clone(),
                            mark: FundingMark::Exact(observation.mark.clone()),
                            reason: None,
                        },
                        Some(observation.meaning),
                    ));
            }
        } else {
            for row in terms["source_rows"]
                .as_array()
                .expect("verified source cut")
            {
                for raw in row["facts"].as_array().expect("verified source row") {
                    if raw.get("funding_time").is_none() {
                        continue;
                    }
                    let rate = boundary(OnlyFundingRateFact::from_record(raw))?;
                    let exact = nanos(*rate.funding_time())?;
                    let at = nanos(*rate.ts_init())?;
                    if at <= terminal_at {
                        frames.entry(at).or_default().rates.push((
                            Funding {
                                slot: exact,
                                cutoff: FundingCutoff::inclusive_simulation(exact),
                                id: rate.fact_id().to_string(),
                                rate: raw.clone(),
                                mark: FundingMark::Observed(pair_key(raw, &raw["funding_time"])),
                                reason: None,
                            },
                            None,
                        ));
                    }
                }
            }
        }
        let scope = |key: &str| {
            terms[key]
                .as_str()
                .ok_or_else(|| err("PERPETUAL_REFERENCE_SOURCE"))
        };
        let references = cut
            .reference_observations(
                scope("instrument")?,
                scope("source")?,
                scope("data_version")?,
            )
            .map_err(|_| err("PERPETUAL_REFERENCE_SOURCE"))?;
        for reference in references {
            let at = nanos(*reference.fact.ts_init())?;
            if at <= terminal_at {
                frames.entry(at).or_default().references.push((
                    reference.fact,
                    reference.record.clone(),
                    reference.legacy_funding_mark,
                ));
            }
        }
        for frame in frames.values_mut() {
            frame.references.sort_by(|(left, _, _), (right, _, _)| {
                left.stable_order().cmp(&right.stable_order())
            });
        }
        Ok(Self {
            frames: frames.into_iter().collect(),
            visible_marks: BTreeMap::new(),
            unpaired_mark_keys: BTreeSet::new(),
            historic_marks: BTreeSet::new(),
            conflicting_marks: BTreeMap::new(),
            last_mark: None,
            pending: BTreeMap::new(),
            seen_funding: HashSet::new(),
            schedule,
            funding_replay,
            next_boundary,
            last_visible: 0,
            economic_clock: 0,
        })
    }

    pub(super) fn next_frame(&self) -> Option<(u64, bool)> {
        self.frames.front().map(|(at, frame)| (*at, frame.clock))
    }

    pub(super) fn observe_economic_clock(&mut self, at: u64) {
        self.economic_clock = self.economic_clock.max(at);
    }

    /// Deliver the same-time references before original executions; defer FUNDING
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
        for (mark, raw, paired) in frame.references {
            if raw["kind"] == "INDEX" {
                owner.apply_finite_reference(&raw, actor.broker(), at, None)?;
                continue;
            }
            let id = mark.fact_id().to_string();
            let older_slot = self
                .last_mark
                .as_ref()
                .is_some_and(|current| mark.ts_event() < current.ts_event());
            if paired && older_slot {
                self.historic_marks.insert(id.clone());
            } else {
                match owner.apply_finite_reference(&raw, actor.broker(), at, None) {
                    Ok(()) if !older_slot => self.last_mark = Some(mark),
                    Ok(()) => {}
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
            let key = pair_key(&raw, &raw["ts_event"]);
            if paired {
                self.visible_marks
                    .entry(key)
                    .and_modify(|mark| *mark = None)
                    .or_insert(Some((id, raw)));
            } else {
                self.unpaired_mark_keys.insert(key);
            }
        }
        for (funding, meaning) in frame.rates {
            if meaning.is_some_and(|meaning| !self.seen_funding.insert(meaning)) {
                continue;
            }
            self.pending
                .insert((funding.slot, funding.id.clone()), funding);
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
            let next_due = self.next_due(now);
            let mut entry = self.pending.first_entry().expect("pending funding");
            let funding = entry.get_mut();
            if next_due && self.next_boundary.is_some_and(|next| funding.slot > next) {
                break;
            }
            if competing_rates {
                funding.reason = Some("EXECUTION_FUNDING_CONFLICT".into());
                break;
            }
            let (mark_id, mark) = match &funding.mark {
                FundingMark::Exact(mark) => (None, mark),
                FundingMark::Observed(key) => {
                    let Some(candidate) = self.visible_marks.get(key) else {
                        let reason = if self.unpaired_mark_keys.contains(key) {
                            "EXECUTION_SOURCE_ORIGINAL"
                        } else {
                            "EXECUTION_FUNDING_MARK_MISSING"
                        };
                        funding.reason = Some(reason.into());
                        break;
                    };
                    let Some((id, mark)) = candidate else {
                        funding.reason = Some("EXECUTION_FUNDING_MARK_AMBIGUOUS".into());
                        break;
                    };
                    (Some(id), mark)
                }
            };
            // Reference visibility and the terminal drain do not certify an economic prefix.
            if self.economic_clock <= funding.cutoff.through_ns() {
                funding.reason = Some("BROKER_ECONOMIC_PREFIX_UNPROVEN".into());
                break;
            }
            let result = actor
                .funding_history_at(&funding.cutoff, now)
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
                    if Some(funding.slot) == self.next_boundary {
                        self.next_boundary = funding.slot.checked_add(1).and_then(|after| {
                            match &self.funding_replay {
                                Some(replay) => replay.next_slot(after),
                                None => self.schedule.next_at_or_after(after),
                            }
                        });
                    }
                    if let Some(mark_id) = mark_id {
                        self.historic_marks.remove(mark_id);
                    }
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
                            | "FUNDING_CUTOFF_ORDER_UNPROVEN"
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
        self.next_due(self.last_visible)
            || !self.pending.is_empty()
            || !self.historic_marks.is_empty()
            || !self.conflicting_marks.is_empty()
    }

    fn next_due(&self, now: u64) -> bool {
        self.next_boundary.is_some_and(|boundary| boundary <= now)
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
        if let Some(boundary) = self
            .next_boundary
            .filter(|_| self.next_due(self.last_visible))
        {
            return Err(Error(format!(
                "VENUE_FUNDING_BOUNDARY_MISSING: {}",
                boundary
            )));
        }
        Ok(())
    }
}
