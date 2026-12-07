use super::{
    Cell, Error, EvaluationAxis, OnlyTimestamp, TimeSlice,
    diagnostics::PriorObservation,
    error,
    input::{fingerprint, finish_digest, valid_name},
};
use onlyalpha_operators::algebra::MAX_CELLS;
use sha2::{Digest, Sha256};

/// 由冻结日历或采样计划提供的预期观测时点。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExpectedGrid {
    snapshot: String,
    panel_digest: String,
    source_fingerprint: String,
    sampling: String,
    interval: TimeSlice,
    timestamps: Vec<OnlyTimestamp>,
    digest: String,
}

impl ExpectedGrid {
    pub fn new(
        snapshot: String,
        panel_digest: String,
        source_fingerprint: String,
        sampling: String,
        interval: TimeSlice,
        timestamps: Vec<OnlyTimestamp>,
    ) -> Result<Self, Error> {
        if timestamps.len() > MAX_CELLS {
            return Err(error("RESEARCH_RESOURCE_BUDGET"));
        }
        if ![&snapshot, &panel_digest, &source_fingerprint]
            .into_iter()
            .all(|value| fingerprint(value))
            || !valid_name(&sampling)
            || !valid_interval(&interval)
            || timestamps.is_empty()
            || timestamps.windows(2).any(|pair| pair[0] >= pair[1])
            || timestamps.iter().any(|time| !contains(&interval, time))
        {
            return Err(error("RESEARCH_STATISTICS_TIME_GRID"));
        }
        let mut hash = Sha256::new();
        hash.update(b"onlyalpha.research.expected-grid.v1\0");
        hash.update(&snapshot);
        hash.update(&panel_digest);
        hash.update(&source_fingerprint);
        hash.update((sampling.len() as u64).to_be_bytes());
        hash.update(&sampling);
        hash.update(interval.start_ns.to_be_bytes());
        hash.update(interval.end_ns.to_be_bytes());
        for timestamp in &timestamps {
            hash.update(time_ns(timestamp).to_be_bytes());
        }
        Ok(Self {
            snapshot,
            panel_digest,
            source_fingerprint,
            sampling,
            interval,
            timestamps,
            digest: finish_digest(hash),
        })
    }

    pub fn digest(&self) -> &str {
        &self.digest
    }

    pub fn source_fingerprint(&self) -> &str {
        &self.source_fingerprint
    }

    pub fn timestamps(&self) -> &[OnlyTimestamp] {
        &self.timestamps
    }

    pub fn interval(&self) -> &TimeSlice {
        &self.interval
    }

    pub fn sampling(&self) -> &str {
        &self.sampling
    }

    pub(super) fn bind(&self, axis: EvaluationAxis<'_>) -> Result<GridBinding<'_>, Error> {
        if self.snapshot != axis.snapshot || self.panel_digest != axis.content_digest {
            return Err(error("RESEARCH_STATISTICS_TIME_GRID_BINDING"));
        }
        let mut actual_rows = vec![None; self.timestamps.len()];
        let mut expected_rows = vec![None; axis.timestamps.len()];
        let mut expected = 0;
        for (row, timestamp) in axis.timestamps.iter().enumerate() {
            if row < axis.warmup && !contains(&self.interval, timestamp) {
                continue;
            }
            while self
                .timestamps
                .get(expected)
                .is_some_and(|time| time < timestamp)
            {
                expected += 1;
            }
            if self.timestamps.get(expected) != Some(timestamp) {
                return Err(error("RESEARCH_STATISTICS_TIME_GRID_OBSERVATION"));
            }
            expected_rows[row] = Some(expected);
            actual_rows[expected] = Some(row);
        }
        Ok(GridBinding {
            definition: self,
            actual_rows,
            expected_rows,
            warmup: axis.warmup,
        })
    }
}

pub(super) fn valid_interval(interval: &TimeSlice) -> bool {
    i128::from(interval.start_ns) < interval.end_ns && interval.end_ns <= i128::from(i64::MAX) + 1
}

fn contains(interval: &TimeSlice, timestamp: &OnlyTimestamp) -> bool {
    i64::try_from(timestamp.unix_nanos())
        .is_ok_and(|time| time >= interval.start_ns && i128::from(time) < interval.end_ns)
}

fn time_ns(timestamp: &OnlyTimestamp) -> i128 {
    i128::from(i64::try_from(timestamp.unix_nanos()).expect("已校验时间网格的纳秒范围"))
}

pub(super) struct GridBinding<'a> {
    definition: &'a ExpectedGrid,
    actual_rows: Vec<Option<usize>>,
    expected_rows: Vec<Option<usize>>,
    warmup: usize,
}

impl GridBinding<'_> {
    pub(super) fn predecessors(&self, lag: usize) -> Vec<PriorObservation> {
        let first = if self.warmup == 0 {
            0
        } else {
            self.expected_rows[self.warmup].expect("预热后的时点已经与时间网格对齐")
        };
        self.expected_rows
            .iter()
            .map(
                |position| match position.and_then(|position| position.checked_sub(lag)) {
                    Some(prior) if prior >= first => match self.actual_rows[prior] {
                        Some(row) => PriorObservation::Present(row),
                        None => PriorObservation::Missing,
                    },
                    _ => PriorObservation::NoPrehistory,
                },
            )
            .collect()
    }

    /// Lead 使用面板行。逐个核对实际入场和退出时点与计划步长，以识别漏掉的交易期。
    pub(super) fn horizon_rows(&self, entry: usize, exit: usize) -> Vec<bool> {
        self.expected_rows
            .iter()
            .enumerate()
            .map(|(row, position)| {
                let arrives_at = |expected: usize, offset: usize| {
                    let actual_row = expected
                        .checked_add(offset)
                        .and_then(|index| self.actual_rows.get(index))
                        .copied()
                        .flatten();
                    actual_row.is_some() && actual_row == row.checked_add(offset)
                };
                row >= self.warmup
                    && position.is_some_and(|position| {
                        arrives_at(position, entry) && arrives_at(position, exit)
                    })
            })
            .collect()
    }

    pub(super) fn align<'a>(
        &self,
        interval: Option<&TimeSlice>,
        values: impl Iterator<Item = (&'a OnlyTimestamp, &'a Cell)>,
    ) -> Result<Vec<Cell>, Error> {
        let times = self.definition.timestamps();
        let start = interval.map_or(0, |range| {
            times.partition_point(|time| time_ns(time) < i128::from(range.start_ns))
        });
        let end = interval.map_or(times.len(), |range| {
            times.partition_point(|time| time_ns(time) < range.end_ns)
        });
        if end < start {
            return Err(error("RESEARCH_STATISTICS_INTERVAL"));
        }
        let mut aligned = vec![None; end - start];
        let mut position = start;
        for (timestamp, value) in values {
            while position < end && &times[position] < timestamp {
                position += 1;
            }
            if position == end || &times[position] != timestamp {
                return Err(error("RESEARCH_STATISTICS_TIME_GRID_OBSERVATION"));
            }
            aligned[position - start] = value.clone();
            position += 1;
        }
        Ok(aligned)
    }
}
