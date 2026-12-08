//! Binance USD-M 已冻结连续合约 K 线的离线读取。

use crate::{
    reference_capture::original_sha256,
    usdm_facts::contract_bar,
    wire::{Error, RESPONSE_JSON_LIMITS, Result, decode_json, symbol},
};
use onlyalpha_domain::{
    enums::OnlyContractType,
    instrument::{OnlyInstrument, OnlyInstrumentKind},
    market::OnlyBar,
};
use serde_json::json;

const MINUTE_MS: i64 = 60_000;
const MAX_BARS: i64 = 65_536;

/// 一段连续 USD-M Contract K 线的原件和捕获上下文。
///
/// `start_ms` 和 `end_ms` 按 K 线开盘时间表达左闭右开区间。
/// `raw` 是同一批有序数组的完整原始字节。
#[derive(Clone, Copy)]
pub struct FrozenContractCapture<'a> {
    pub provider: &'a str,
    pub product: &'a str,
    pub endpoint: &'a str,
    pub price_family: &'a str,
    pub symbol: &'a str,
    pub interval_minutes: u16,
    pub data_version: &'a str,
    pub start_ms: i64,
    pub end_ms: i64,
    pub captured_at_ms: i64,
    pub raw_sha256: &'a str,
    pub raw: &'a [u8],
}

impl FrozenContractCapture<'_> {
    fn fingerprint(&self) -> String {
        original_sha256(&onlyalpha_json::compact_bytes(&json!([
            "BINANCE_USDM_CONTRACT_CAPTURE_V1",
            self.provider,
            self.product,
            self.endpoint,
            self.price_family,
            self.symbol,
            self.interval_minutes,
            self.data_version,
            self.start_ms,
            self.end_ms,
            self.captured_at_ms,
            self.raw_sha256,
        ])))
    }
}

/// 将已独立固定身份的捕获转换为规范的闭合 Contract BAR。
///
/// `expected_fingerprint` 由宿主从冻结输入清单获取。它是带
/// `BINANCE_USDM_CONTRACT_CAPTURE_V1` 域标识的紧凑 JSON 数组摘要，
/// 字段顺序与捕获结构一致，最后包含原文 SHA-256。
pub fn replay_bars(
    capture: &FrozenContractCapture<'_>,
    expected_fingerprint: &str,
    instrument: &OnlyInstrument,
) -> Result<Vec<OnlyBar>> {
    let spec = instrument.specification();
    if capture.provider != "BINANCE"
        || capture.product != "USD_M"
        || capture.endpoint != "/fapi/v1/klines"
        || capture.price_family != "CONTRACT"
        || capture.interval_minutes != 1
        || !symbol(capture.symbol)
        || capture.data_version.trim().is_empty()
        || capture.data_version.len() > 256
        || !matches!(
            instrument.kind(),
            OnlyInstrumentKind::CryptoPerpetual(OnlyContractType::Linear)
        )
        || spec.venue().value() != "BINANCE"
        || spec.raw_symbol().value() != capture.symbol
        || spec.instrument_id().symbol().value().strip_suffix("-PERP") != Some(capture.symbol)
    {
        return Err(Error::Evidence);
    }
    if capture.start_ms < 0
        || capture.start_ms % MINUTE_MS != 0
        || capture.end_ms % MINUTE_MS != 0
        || capture.end_ms <= capture.start_ms
        || capture.captured_at_ms < capture.end_ms
    {
        return Err(Error::Range);
    }
    let count = (capture.end_ms - capture.start_ms) / MINUTE_MS;
    if count > MAX_BARS || capture.raw.len() > RESPONSE_JSON_LIMITS.max_input_bytes {
        return Err(Error::TooLarge);
    }
    if original_sha256(capture.raw) != capture.raw_sha256
        || capture.fingerprint() != expected_fingerprint
    {
        return Err(Error::Evidence);
    }

    let parsed = decode_json(capture.raw)?;
    let rows = parsed.as_array().ok_or(Error::Shape)?;
    if rows.len() != usize::try_from(count).map_err(|_| Error::TooLarge)? {
        return Err(Error::Range);
    }
    rows.iter()
        .zip((capture.start_ms..capture.end_ms).step_by(MINUTE_MS as usize))
        .map(|(row, expected_open)| {
            if row.get(0).and_then(serde_json::Value::as_i64) != Some(expected_open) {
                return Err(Error::Order);
            }
            contract_bar(row, instrument)
        })
        .collect()
}

#[cfg(test)]
#[path = "tests/usdm_contract_history_tests.rs"]
mod tests;
