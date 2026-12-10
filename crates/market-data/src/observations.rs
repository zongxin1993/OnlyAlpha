//! 从已核验来源读取冻结的闭合 K 线，以观察时间隔离首次交付和后续修订。
use crate::{finite_input::Axis, model::digest_bytes};
use onlyalpha_domain::{
    base::OnlyDomainModel,
    market::{OnlyBar, OnlyBarType},
    time::OnlyTimestamp,
};

const MAX_BYTES: usize = 32 * 1024 * 1024;

#[cfg(test)]
#[path = "tests/observations.rs"]
mod tests;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObservationError {
    Digest,
    Record,
    Role,
    Coverage,
    Revision,
    Visibility,
}

/// 规范化闭合 K 线按经济槽和修订号排列，读取时要求每槽都有最初观测。
/// 来源权威和供应商正文的核验由调用方在冻结前完成。
pub struct FrozenMarketObservations {
    fingerprint: String,
    slots: Vec<Vec<OnlyBar>>,
}

impl FrozenMarketObservations {
    /// `expected` 来自独立冻结清单，不能从候选正文生成后用来证明该正文。
    pub fn read(
        bytes: &[u8],
        expected: &str,
        axis: Axis,
        bar_type: &OnlyBarType,
    ) -> Result<Self, ObservationError> {
        if bytes.len() > MAX_BYTES || digest_bytes(bytes) != expected {
            return Err(ObservationError::Digest);
        }
        let input =
            onlyalpha_json::parse_record(bytes, MAX_BYTES).map_err(|_| ObservationError::Record)?;
        let records = input.as_array().ok_or(ObservationError::Record)?;
        if records.len() < axis.rows() {
            return Err(ObservationError::Coverage);
        }
        let mut slots: Vec<Vec<OnlyBar>> = Vec::new();
        for raw in records {
            let bar = OnlyBar::from_record(raw).map_err(|_| ObservationError::Record)?;
            if bar.bar_type() != bar_type || !bar.is_closed() || bar.ts_event() != bar.bar_end() {
                return Err(ObservationError::Role);
            }
            if bar.to_record() != *raw {
                return Err(ObservationError::Record);
            }
            let revision =
                usize::try_from(bar.revision()).map_err(|_| ObservationError::Revision)?;
            if revision == 0 {
                axis.check_window(slots.len(), &bar)
                    .map_err(|_| ObservationError::Coverage)?;
                slots.push(vec![bar]);
                continue;
            }
            let slot = slots.last_mut().ok_or(ObservationError::Revision)?;
            let previous = slot.last().expect("validated slot has an original");
            if revision != slot.len()
                || bar.bar_start() != previous.bar_start()
                || bar.bar_end() != previous.bar_end()
            {
                return Err(ObservationError::Revision);
            }
            if bar.ts_init() <= previous.ts_init() {
                return Err(ObservationError::Visibility);
            }
            slot.push(bar);
        }
        if slots.len() != axis.rows() {
            return Err(ObservationError::Coverage);
        }
        Ok(Self {
            fingerprint: expected.to_owned(),
            slots,
        })
    }

    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    /// 查询同槽在给定时点最后一次可证观测，未知时返回 None。
    pub fn latest_at(&self, index: usize, at: &OnlyTimestamp) -> Option<&OnlyBar> {
        let revisions = self.slots.get(index)?;
        let count =
            revisions.partition_point(|bar| OnlyTimestamp::from_datetime(*bar.ts_init()) <= *at);
        revisions.get(count.checked_sub(1)?)
    }

    /// 提供原始闭合 Bar 的可见前缀，供回放消费。修订保留在读侧。
    /// 中间有不可见槽而后续槽已可见时拒绝，避免隐式补齐缺证行情。
    pub fn original_bars_through(
        &self,
        at: &OnlyTimestamp,
    ) -> Result<Vec<OnlyBar>, ObservationError> {
        let mut prefix = Vec::new();
        let mut missing = false;
        for slot in &self.slots {
            let bar = &slot[0];
            if OnlyTimestamp::from_datetime(*bar.ts_init()) > *at {
                missing = true;
            } else if missing {
                return Err(ObservationError::Visibility);
            } else {
                prefix.push(bar.clone());
            }
        }
        Ok(prefix)
    }
}
