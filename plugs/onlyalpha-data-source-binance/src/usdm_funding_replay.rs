//! Tardis 资金费完整原行与冻结模拟来源的转换。

use crate::{
    reference_capture::original_sha256,
    spot_normalize::raw_decimal,
    spot_rest::decode_gzip,
    usdm_facts::{Context, replay_funding_boundary},
    wire::{Error, RESPONSE_JSON_LIMITS, Result, decode_json, response_json_error},
};
use onlyalpha_domain::{
    base::OnlyDomainModel, identifiers::OnlyInstrumentId, time::OnlyUtcDateTime,
};
use onlyalpha_json::{Value, json};

/// 仅供 USD-M 归档资金费模拟回放的来源身份。
pub const SOURCE: &str = "BINANCE_USDM_FUNDING_SIM_REPLAY";
const MINUTE_MS: i64 = 60_000;
const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;

/// 对已保留的 Tardis gzip 响应执行有界解压，供调用方核对原件摘要。
pub fn decode_tardis_response(compressed: &[u8]) -> Result<String> {
    if compressed.len() > MAX_RESPONSE_BYTES {
        return Err(Error::TooLarge);
    }
    String::from_utf8(decode_gzip(compressed, MAX_RESPONSE_BYTES)?).map_err(|_| Error::Shape)
}

/// 已解析的一次 Tardis 采集，保留完整原行和采集时间的纳秒精度。
pub struct TardisFundingObservation<'a> {
    raw: &'a str,
    captured_at: &'a str,
    captured_at_ns: i128,
    funding_time_ms: i64,
    envelope: Value,
}

impl<'a> TardisFundingObservation<'a> {
    /// 输入为含 UTC 时间前缀、去掉换行符的 Tardis 原行。
    pub fn parse(raw: &'a str) -> Result<Self> {
        if raw.bytes().any(|byte| matches!(byte, b'\n' | b'\r')) {
            return Err(Error::Shape);
        }
        let (captured_at, payload) = raw.split_once(' ').ok_or(Error::Shape)?;
        let captured_at_ns = capture_nanos(captured_at)?;
        let envelope = decode_json(payload.as_bytes())?;
        let row = &envelope["data"];
        let symbol = row["symbol"]
            .as_str()
            .filter(|symbol| {
                !symbol.is_empty()
                    && symbol.len() <= 64
                    && symbol
                        .bytes()
                        .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
            })
            .ok_or(Error::Shape)?;
        let stream = format!("{}@fundingRate", symbol.to_ascii_lowercase());
        if envelope["stream"].as_str() != Some(stream.as_str())
            || envelope["generated"].as_bool() != Some(true)
            || row["rateType"].as_str() != Some("Regular")
        {
            return Err(Error::Shape);
        }
        let funding_time_ms = row["fundingTime"]
            .as_i64()
            .filter(|time| *time >= 0)
            .ok_or(Error::Range)?;
        if captured_at_ns < i128::from(funding_time_ms) * 1_000_000 {
            return Err(Error::Order);
        }
        raw_decimal(&row["fundingRate"], false)?;
        let mark = raw_decimal(&row["markPrice"], false)?;
        if mark.is_negative() || mark.is_zero() {
            return Err(Error::Shape);
        }
        Ok(Self {
            raw,
            captured_at,
            captured_at_ns,
            funding_time_ms,
            envelope,
        })
    }

    pub fn captured_at(&self) -> &str {
        self.captured_at
    }

    pub fn captured_at_nanos(&self) -> i128 {
        self.captured_at_ns
    }

    pub fn funding_time_ms(&self) -> i64 {
        self.funding_time_ms
    }

    pub fn symbol(&self) -> &str {
        self.envelope["data"]["symbol"]
            .as_str()
            .expect("parsed Tardis symbol")
    }

    pub fn rate(&self) -> &str {
        self.envelope["data"]["fundingRate"]
            .as_str()
            .expect("parsed Tardis funding rate")
    }

    pub fn mark_price(&self) -> &str {
        self.envelope["data"]["markPrice"]
            .as_str()
            .expect("parsed Tardis mark price")
    }

    /// 从该原行重新派生 exact MARK 和资金费，不改变原采集时间。
    /// 模拟可见时间由调用方冻结，与原始采集时间独立。
    pub fn source_row(
        &self,
        instrument: &OnlyInstrumentId,
        data_version: &str,
        replay_visible: OnlyUtcDateTime,
    ) -> Result<Value> {
        if self.funding_time_ms % MINUTE_MS != 0 {
            return Err(Error::Range);
        }
        let context = Context {
            instrument_id: instrument,
            data_version,
            source_sequence: self.funding_time_ms / MINUTE_MS,
            received_at: replay_visible,
        };
        let normalized = onlyalpha_json::encode(
            &json!([
                "BINANCE_USDM_TARDIS_FUNDING_ROW_V1",
                self.captured_at,
                self.envelope
            ]),
            &RESPONSE_JSON_LIMITS,
        )
        .map_err(response_json_error)?;
        let (mark, rate) = replay_funding_boundary(
            &self.envelope["data"],
            &context,
            original_sha256(&normalized),
        )?;
        Ok(json!({
            "raw": self.raw,
            "raw_sha256": original_sha256(self.raw.as_bytes()),
            "facts": [mark.to_record(), rate.to_record()]
        }))
    }
}

fn capture_nanos(value: &str) -> Result<i128> {
    let body = value.strip_suffix('Z').ok_or(Error::Shape)?;
    let (seconds, fraction) = body.split_once('.').unwrap_or((body, ""));
    if fraction.len() > 9
        || !fraction.bytes().all(|byte| byte.is_ascii_digit())
        || (fraction.is_empty() && seconds != body)
    {
        return Err(Error::Shape);
    }
    let second: OnlyUtcDateTime = format!("{seconds}Z").parse().map_err(|_| Error::Shape)?;
    let nanos = if fraction.is_empty() {
        0
    } else {
        fraction.parse::<u32>().map_err(|_| Error::Shape)? * 10_u32.pow(9 - fraction.len() as u32)
    };
    Ok(second.timestamp().total_nanoseconds() + i128::from(nanos))
}

#[cfg(test)]
#[path = "tests/usdm_funding_replay_tests.rs"]
mod tests;
