//! 受控回放的资金费时钟。原始经济时点、计划槽、截点和可见时间各自独立。
use crate::{base::invalid, errors::OnlyDomainError, time::OnlyTimestamp};
use serde_json::{Value, json};
use std::{cmp::Ordering, collections::BTreeMap, ops::Range};

const MILLIS: u64 = 1_000_000;
const SECOND: u64 = 1_000_000_000;

/// A frozen funding calendar on the report's economic interval.
/// A segment with no schedule represents a verified suspension.
pub struct FundingReplay {
    sample: Range<u64>,
    segments: Vec<FundingSegment>,
}

struct FundingSegment {
    effective: Range<u64>,
    schedule: Option<FundingSchedule>,
}

/// A regular, versioned settlement schedule anchored in UTC.
pub struct FundingSchedule {
    interval: u64,
    offset: u64,
    version: String,
}

impl FundingSchedule {
    pub fn from_record(record: &Value) -> Result<Self, OnlyDomainError> {
        let wrong = || invalid("FUNDING_TIMING_SCHEDULE");
        if record.as_object().is_none_or(|fields| fields.len() != 4) {
            return Err(wrong());
        }
        let duration = |key| {
            record[key]
                .as_u64()
                .and_then(|seconds| seconds.checked_mul(SECOND))
                .ok_or_else(wrong)
        };
        let interval = duration("interval_seconds")?;
        let offset = duration("boundary_offset_seconds")?;
        if interval <= offset || record["valuation_price_kind"] != "MARK" {
            return Err(wrong());
        }
        let version = record["provider_semantic_version"]
            .as_str()
            .filter(|version| !version.trim().is_empty() && version.len() <= 256)
            .ok_or_else(wrong)?;
        Ok(Self {
            interval,
            offset,
            version: version.to_owned(),
        })
    }

    pub fn next_at_or_after(&self, at: u64) -> Option<u64> {
        let phase = at % self.interval;
        let wait = if phase <= self.offset {
            self.offset - phase
        } else {
            self.interval - (phase - self.offset)
        };
        at.checked_add(wait)
    }

    fn slot(&self, exact: u64, timing: Option<&FundingTiming>) -> Result<u64, OnlyDomainError> {
        let slot = timing.map_or(exact, FundingTiming::slot_ns);
        if self.next_at_or_after(slot) != Some(slot)
            || timing.is_some_and(|timing| {
                timing.exact_ns() != exact || timing.rule_version() != self.version.as_str()
            })
        {
            return Err(invalid("FUNDING_TIMING_SCHEDULE"));
        }
        Ok(slot)
    }
}

impl FundingReplay {
    /// Decode the independent sample and contiguous rules covering it.
    /// The market boundary may include rule coverage for retained adjacent slots.
    pub fn from_record(record: &Value) -> Result<Self, OnlyDomainError> {
        let wrong = || invalid("FUNDING_REPLAY_WINDOW");
        if record.as_object().is_none_or(|fields| fields.len() != 3) {
            return Err(wrong());
        }
        let sample = record["sample_start_ns"].as_u64().ok_or_else(wrong)?
            ..record["sample_end_ns"].as_u64().ok_or_else(wrong)?;
        if sample.is_empty() {
            return Err(wrong());
        }
        let mut through = None;
        let segments = record["rule_segments"]
            .as_array()
            .ok_or_else(wrong)?
            .iter()
            .map(|segment| {
                if segment.as_object().is_none_or(|fields| fields.len() != 3) {
                    return Err(wrong());
                }
                let effective = segment["start_ns"].as_u64().ok_or_else(wrong)?
                    ..segment["end_ns"].as_u64().ok_or_else(wrong)?;
                if through.is_some_and(|end| effective.start != end) || effective.is_empty() {
                    return Err(wrong());
                }
                let schedule = segment.get("schedule").ok_or_else(wrong)?;
                let schedule = (!schedule.is_null())
                    .then(|| FundingSchedule::from_record(schedule))
                    .transpose()?;
                through = Some(effective.end);
                Ok(FundingSegment {
                    effective,
                    schedule,
                })
            })
            .collect::<Result<Vec<_>, OnlyDomainError>>()?;
        if segments
            .first()
            .is_none_or(|first| first.effective.start > sample.start)
            || through.is_none_or(|end| end < sample.end)
        {
            return Err(wrong());
        }
        Ok(Self { sample, segments })
    }

    pub fn sample(&self) -> Range<u64> {
        self.sample.clone()
    }

    pub fn slot(&self, exact: u64, timing: &FundingTiming) -> Result<u64, OnlyDomainError> {
        if !self.sample.contains(&timing.slot_ns()) {
            return Err(invalid("FUNDING_TIMING_SCHEDULE"));
        }
        self.mapped_slot(exact, timing)
    }

    /// Validate a declaration against the rule that covers its named slot.
    pub(crate) fn mapped_slot(
        &self,
        exact: u64,
        timing: &FundingTiming,
    ) -> Result<u64, OnlyDomainError> {
        let slot = timing.slot_ns();
        self.segments
            .iter()
            .find(|segment| segment.effective.contains(&slot))
            .and_then(|segment| segment.schedule.as_ref())
            .ok_or_else(|| invalid("FUNDING_TIMING_SCHEDULE"))?
            .slot(exact, Some(timing))
    }

    pub fn next_slot(&self, at: u64) -> Option<u64> {
        self.segments.iter().find_map(|segment| {
            segment
                .schedule
                .as_ref()?
                .next_at_or_after(at.max(segment.effective.start).max(self.sample.start))
                .filter(|slot| segment.effective.contains(slot) && self.sample.contains(slot))
        })
    }

    pub fn slot_count(&self) -> u64 {
        self.segments
            .iter()
            .filter_map(|segment| {
                let schedule = segment.schedule.as_ref()?;
                let first =
                    schedule.next_at_or_after(segment.effective.start.max(self.sample.start))?;
                let end = segment.effective.end.min(self.sample.end);
                (first < end).then(|| 1 + (end - 1 - first) / schedule.interval)
            })
            .sum()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct FundingCutoff {
    at: u64,
    order: Option<BTreeMap<String, bool>>,
}

impl FundingCutoff {
    pub fn inclusive_simulation(at: u64) -> Self {
        Self { at, order: None }
    }

    /// The original economic clock must pass the complete ambiguous bucket.
    pub fn through_ns(&self) -> u64 {
        if self.order.is_some() {
            self.at + MILLIS - 1
        } else {
            self.at
        }
    }

    /// Resolve the same-millisecond order from an explicit original Broker fact digest.
    pub fn includes(&self, economic_ns: u64, fact_digest: &str) -> Result<bool, OnlyDomainError> {
        let Some(order) = &self.order else {
            return Ok(economic_ns <= self.at);
        };
        match (economic_ns / MILLIS).cmp(&(self.at / MILLIS)) {
            Ordering::Less => Ok(true),
            Ordering::Greater => Ok(false),
            Ordering::Equal => order
                .get(fact_digest)
                .copied()
                .ok_or_else(|| invalid("FUNDING_CUTOFF_ORDER_UNPROVEN")),
        }
    }

    pub fn requires_same_millisecond_order(&self, economic_ns: u64) -> bool {
        self.order.is_some() && economic_ns / MILLIS == self.at / MILLIS
    }

    /// The original occurrence supplies the exact members and their order within this bucket.
    pub fn validate_same_millisecond_order<'a>(
        &self,
        original_digests: impl IntoIterator<Item = &'a str>,
    ) -> Result<(), OnlyDomainError> {
        let Some(order) = &self.order else {
            return Ok(());
        };
        let invalid = || invalid("FUNDING_CUTOFF_ORDER_UNPROVEN");
        let mut count = 0usize;
        let mut passed_cutoff = false;
        for digest in original_digests {
            let before = *order.get(digest).ok_or_else(invalid)?;
            if before && passed_cutoff {
                return Err(invalid());
            }
            passed_cutoff |= !before;
            count += 1;
        }
        if count != order.len() {
            return Err(invalid());
        }
        Ok(())
    }
}

/// A controlled replay declaration, never evidence that a venue used this position cutoff.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FundingTiming {
    slot_ns: u64,
    exact_ns: u64,
    observed_ns: u64,
    rule_version: String,
    cutoff: FundingCutoff,
}

impl FundingTiming {
    /// Decode a declaration from the immutable source row verified by MarketSourceCut.
    pub fn from_record(value: &Value) -> Result<Self, OnlyDomainError> {
        let wrong = || invalid("FUNDING_TIMING_BINDING");
        let keys = [
            "version",
            "kind",
            "slot_ns",
            "exact_ns",
            "cutoff_ns",
            "observed_ns",
            "rule_version",
            "before",
            "after",
        ];
        if value
            .as_object()
            .is_none_or(|r| r.len() != keys.len() || keys.iter().any(|k| !r.contains_key(*k)))
            || value["version"].as_u64() != Some(1)
            || value["kind"] != "CONTROLLED_REPLAY"
        {
            return Err(wrong());
        }
        let time = |field: &str| value[field].as_u64().ok_or_else(wrong);
        let slot_ns = time("slot_ns")?;
        let exact_ns = time("exact_ns")?;
        let cutoff_ns = time("cutoff_ns")?;
        let observed_ns = time("observed_ns")?;
        if !slot_ns.is_multiple_of(SECOND)
            || !exact_ns.is_multiple_of(MILLIS)
            || !cutoff_ns.is_multiple_of(MILLIS)
            || cutoff_ns.checked_add(MILLIS).is_none()
            || observed_ns < exact_ns
            || observed_ns < cutoff_ns
        {
            return Err(wrong());
        }
        let rule_version = value["rule_version"]
            .as_str()
            .filter(|v| !v.trim().is_empty())
            .ok_or_else(wrong)?;
        let mut order = BTreeMap::new();
        for (field, before) in [("before", true), ("after", false)] {
            for item in value[field].as_array().ok_or_else(wrong)? {
                let digest = item.as_str().ok_or_else(wrong)?;
                if digest.len() != 64
                    || !digest
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                    || order.insert(digest.to_owned(), before).is_some()
                {
                    return Err(wrong());
                }
            }
        }
        Ok(Self {
            slot_ns,
            exact_ns,
            observed_ns,
            rule_version: rule_version.into(),
            cutoff: FundingCutoff {
                at: cutoff_ns,
                order: Some(order),
            },
        })
    }

    pub fn slot_ns(&self) -> u64 {
        self.slot_ns
    }
    pub fn exact_ns(&self) -> u64 {
        self.exact_ns
    }
    pub fn observed_ns(&self) -> u64 {
        self.observed_ns
    }
    pub fn cutoff(&self) -> &FundingCutoff {
        &self.cutoff
    }
    pub fn rule_version(&self) -> &str {
        &self.rule_version
    }

    pub fn to_record(&self) -> Value {
        let (before, after): (Vec<_>, Vec<_>) = self
            .cutoff
            .order
            .iter()
            .flatten()
            .partition(|(_, before)| **before);
        json!({"version": 1, "kind": "CONTROLLED_REPLAY", "slot_ns": self.slot_ns, "exact_ns": self.exact_ns,
            "cutoff_ns": self.cutoff.at, "observed_ns": self.observed_ns, "rule_version": self.rule_version,
            "before": before.into_iter().map(|(digest, _)| digest).collect::<Vec<_>>(),
            "after": after.into_iter().map(|(digest, _)| digest).collect::<Vec<_>>()})
    }
}

/// The supplied slot must match the frozen schedule, without rounding the economic time.
pub fn nominal_funding_slot(
    schedule: &Value,
    exact_ns: u64,
    timing: Option<&FundingTiming>,
) -> Result<u64, OnlyDomainError> {
    FundingSchedule::from_record(schedule)?.slot(exact_ns, timing)
}

pub fn funding_time_ns(value: crate::time::OnlyUtcDateTime) -> Result<u64, OnlyDomainError> {
    u64::try_from(OnlyTimestamp::from_datetime(value).unix_nanos())
        .map_err(|_| invalid("FUNDING_TIME_RANGE"))
}
