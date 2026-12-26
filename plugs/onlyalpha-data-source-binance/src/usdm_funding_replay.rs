//! Binance USD-M 官方资金费历史与受控回放输入。

use crate::{
    reference_capture::original_sha256,
    spot_normalize::raw_decimal,
    usdm_facts::{Context, controlled_funding_boundary},
    wire::{Error, Result, decode_json, symbol},
};
use onlyalpha_domain::{
    base::OnlyDomainModel,
    funding::{FundingTiming, funding_time_ns},
    identifiers::OnlyInstrumentId,
    time::{OnlyTimestamp, OnlyUtcDateTime},
};
use onlyalpha_json::{Value, json};
use serde_json::value::RawValue;

/// 由 Binance 官方归档和结算正文装配的受控回放来源身份。
pub const SOURCE: &str = "BINANCE_USDM_OFFICIAL_FUNDING_CONTROLLED_REPLAY";
const MINUTE_MS: i64 = 60_000;
const NANOS_PER_MILLI: u64 = 1_000_000;
const NANOS_PER_MINUTE: u64 = MINUTE_MS as u64 * NANOS_PER_MILLI;

struct Settlement<'a> {
    millis: i64,
    raw: &'a str,
    value: Value,
}

/// 经过独立固定摘要验证的 `/fapi/v1/fundingRate` 原始响应。
/// 调用方负责核对请求来源、查询范围和覆盖。保留每个 JSON 对象的原始字节。
pub struct OfficialFundingHistory<'a> {
    symbol: String,
    page_sha256: String,
    settlements: Vec<Settlement<'a>>,
}

impl<'a> OfficialFundingHistory<'a> {
    pub(crate) fn times(&self) -> impl Iterator<Item = i64> + '_ {
        self.settlements.iter().map(|row| row.millis)
    }

    pub(crate) fn matches_page(&self, page: &Self, range: std::ops::Range<usize>) -> bool {
        self.settlements.get(range).is_some_and(|expected| {
            expected
                .iter()
                .map(|row| row.raw)
                .eq(page.settlements.iter().map(|row| row.raw))
        })
    }

    /// 只接受同一标的、严格按原始毫秒递增的常规结算。
    pub fn open(bytes: &'a [u8], expected_sha256: &str, expected_symbol: &str) -> Result<Self> {
        if !symbol(expected_symbol) {
            return Err(Error::Shape);
        }
        let Value::Array(rows) = decode_json(bytes)? else {
            return Err(Error::Shape);
        };
        if original_sha256(bytes) != expected_sha256 {
            return Err(Error::Evidence);
        }
        let originals: Vec<&RawValue> = serde_json::from_slice(bytes).map_err(|_| Error::Json)?;
        let mut settlements: Vec<Settlement<'a>> = Vec::with_capacity(rows.len());
        for (value, original) in rows.into_iter().zip(originals) {
            if value["symbol"].as_str() != Some(expected_symbol)
                || value["rateType"].as_str() != Some("Regular")
            {
                return Err(Error::Shape);
            }
            let millis = value["fundingTime"]
                .as_i64()
                .filter(|value| *value >= 0)
                .ok_or(Error::Range)?;
            if settlements
                .last()
                .is_some_and(|previous| previous.millis >= millis)
            {
                return Err(Error::Order);
            }
            raw_decimal(&value["fundingRate"], false)?;
            let mark = raw_decimal(&value["markPrice"], false)?;
            if mark.is_negative() || mark.is_zero() {
                return Err(Error::Shape);
            }
            settlements.push(Settlement {
                millis,
                raw: original.get(),
                value,
            });
        }
        Ok(Self {
            symbol: expected_symbol.to_owned(),
            page_sha256: expected_sha256.to_owned(),
            settlements,
        })
    }

    /// 以调用方指定的受控时钟重放位于整分钟的结算原件，精确毫秒必须匹配原记录。
    pub fn source_row(
        &self,
        instrument: &OnlyInstrumentId,
        data_version: &str,
        funding_time_ms: i64,
        visible_at: OnlyUtcDateTime,
    ) -> Result<Value> {
        if funding_time_ms < 0 || funding_time_ms % MINUTE_MS != 0 {
            return Err(Error::Range);
        }
        let observed_ns = funding_time_ns(visible_at).map_err(|_| Error::Range)?;
        self.derive_row(
            funding_time_ms,
            instrument,
            data_version,
            funding_time_ms / MINUTE_MS,
            observed_ns,
        )
    }

    /// 以显式受控时点回放精确毫秒。名义槽取自声明，按运行配置的日程独立验证。
    pub fn controlled_source_row(
        &self,
        instrument: &OnlyInstrumentId,
        data_version: &str,
        timing: &FundingTiming,
    ) -> Result<Value> {
        if !timing.slot_ns().is_multiple_of(NANOS_PER_MINUTE) {
            return Err(Error::Range);
        }
        let millis =
            i64::try_from(timing.exact_ns() / NANOS_PER_MILLI).map_err(|_| Error::Range)?;
        let sequence =
            i64::try_from(timing.slot_ns() / NANOS_PER_MINUTE).map_err(|_| Error::Range)?;
        let mut row = self.derive_row(
            millis,
            instrument,
            data_version,
            sequence,
            timing.observed_ns(),
        )?;
        row["funding_timing"] = timing.to_record();
        Ok(row)
    }

    fn derive_row(
        &self,
        millis: i64,
        instrument: &OnlyInstrumentId,
        data_version: &str,
        source_sequence: i64,
        observed_ns: u64,
    ) -> Result<Value> {
        if instrument.to_string().strip_suffix("-PERP.BINANCE") != Some(self.symbol.as_str()) {
            return Err(Error::Shape);
        }
        let index = self
            .settlements
            .binary_search_by_key(&millis, |settlement| settlement.millis)
            .map_err(|_| Error::Evidence)?;
        let settlement = &self.settlements[index];
        if i128::from(observed_ns) < i128::from(millis) * i128::from(NANOS_PER_MILLI) {
            return Err(Error::Order);
        }
        let received_at = OnlyTimestamp::from_unix_micros(observed_ns.div_ceil(1000).into())
            .to_datetime_exact()
            .map_err(|_| Error::Range)?;
        let context = Context {
            instrument_id: instrument,
            data_version,
            source_sequence,
            received_at,
        };
        let raw_sha256 = original_sha256(settlement.raw.as_bytes());
        let reference = format!(
            "BINANCE_USDM_OFFICIAL_FUNDING_ROW_V1\x1f{}\x1f{index}\x1f{raw_sha256}",
            self.page_sha256
        );
        let (mark, funding) = controlled_funding_boundary(
            &settlement.value,
            &context,
            original_sha256(reference.as_bytes()),
            observed_ns,
        )?;
        Ok(json!({
            "raw": settlement.raw,
            "raw_sha256": raw_sha256,
            "facts": [mark.to_record(), funding.to_record()]
        }))
    }
}

#[cfg(test)]
#[path = "tests/usdm_funding_replay_tests.rs"]
mod tests;
