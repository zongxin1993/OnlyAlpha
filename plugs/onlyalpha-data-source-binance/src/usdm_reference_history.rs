//! Binance USD-M 1 分钟参考价的分页参数和原件归一化。
use crate::{
    reference_capture::original_sha256,
    spot_normalize::raw_decimal,
    wire::{Error, Result, decode_json, symbol},
};
use onlyalpha_domain::{
    identifiers::OnlyInstrumentId,
    market::{OnlyReferencePriceFact, OnlyReferencePriceFactInput},
    numeric::OnlyDecimal,
    time::OnlyTimestamp,
    trading::OnlyReferencePriceKind,
    value::OnlyPrice,
};
use onlyalpha_json::Value;
use serde_json::value::RawValue;

const MINUTE_MS: i64 = 60_000;
const MAX_PAGE_SIZE: usize = 1_500;
const ID_DOMAIN: &[u8] = b"onlyalpha.binance.usdm-reference-history-fact.v1\0";

/// 确定 Binance REST 端点、查询参数名和规范参考价类别。
#[derive(Clone, Copy, Debug)]
pub enum Family {
    Mark,
    Index,
}

impl Family {
    /// 返回路由键、请求路径及证券查询参数名。
    pub fn endpoint(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Mark => ("usdm-mark", "/fapi/v1/markPriceKlines", "symbol"),
            Self::Index => ("usdm-index", "/fapi/v1/indexPriceKlines", "pair"),
        }
    }

    fn fact_kind(self) -> (&'static str, OnlyReferencePriceKind) {
        match self {
            Self::Mark => ("MARK", OnlyReferencePriceKind::Mark),
            Self::Index => ("INDEX", OnlyReferencePriceKind::Index),
        }
    }
}

/// 返回当前页的排他右界。外窗和游标均表达 1 分钟对齐的开盘时刻。
pub fn window_end(cursor_ms: i64, end_ms: i64, limit: usize) -> Result<i64> {
    if !(1..=MAX_PAGE_SIZE).contains(&limit)
        || cursor_ms < 0
        || end_ms <= cursor_ms
        || cursor_ms % MINUTE_MS != 0
        || end_ms % MINUTE_MS != 0
    {
        return Err(Error::Range);
    }
    let capacity_ms = limit as i64 * MINUTE_MS;
    Ok(cursor_ms + capacity_ms.min(end_ms - cursor_ms))
}

/// 从当前待证开盘时刻构建单页参数。标的应来自宿主已核验的 USD-M 绑定。
pub fn request_parameters(
    family: Family,
    raw_symbol: &str,
    cursor_ms: i64,
    end_ms: i64,
    limit: usize,
) -> Result<Vec<(String, String)>> {
    if !symbol(raw_symbol) {
        return Err(Error::Shape);
    }
    let right = window_end(cursor_ms, end_ms, limit)?;
    Ok(vec![
        (family.endpoint().2.into(), raw_symbol.into()),
        ("startTime".into(), cursor_ms.to_string()),
        ("endTime".into(), (right - 1).to_string()),
        ("limit".into(), limit.to_string()),
        ("interval".into(), "1m".into()),
    ])
}

/// 页结果中的每条事实严格对应一个闭合分钟，且连续覆盖到 next_ms。
pub struct ReferencePage<'a> {
    pub next_ms: i64,
    pub facts: Vec<OnlyReferencePriceFact>,
    /// 每条规范事实对应的响应原行，保留原来的十进制和空白。
    pub originals: Vec<&'a RawValue>,
}

impl ReferencePage<'_> {
    /// 判断当前连续页之后是否还有未证明的外窗范围。
    pub fn next_cursor(&self, end_ms: i64) -> Option<i64> {
        (self.next_ms < end_ms).then_some(self.next_ms)
    }
}

fn positive_price(raw: &Value) -> Result<OnlyDecimal> {
    let text = raw.as_str().ok_or(Error::Shape)?;
    if !text
        .bytes()
        .all(|byte| byte.is_ascii_digit() || b"+-.eE".contains(&byte))
    {
        return Err(Error::Shape);
    }
    let value = raw_decimal(raw, false)?;
    if value.is_negative() || value.is_zero() {
        return Err(Error::Shape);
    }
    Ok(value)
}

fn fact_id(
    instrument: &OnlyInstrumentId,
    kind: &str,
    open_ms: i64,
    version: &str,
    close: &OnlyDecimal,
) -> Result<String> {
    let close = close
        .to_bounded_plain_string(256, 128)
        .ok_or(Error::Range)?;
    let input = format!("{instrument}\x1f{kind}\x1f{open_ms}\x1f{version}\x1f{close}");
    let digest = original_sha256(&[ID_DOMAIN, input.as_bytes()].concat());
    Ok(format!("BINANCE-USDM-HISTORY-{kind}-{digest}"))
}

/// 解码单个严格参考价页。宿主须另外核验实际请求、目录绑定和发起时间。
pub fn normalize_page<'a>(
    raw: &'a [u8],
    family: Family,
    instrument: &OnlyInstrumentId,
    data_version: &str,
    window_ms: std::ops::Range<i64>,
    limit: usize,
    received_at_ns: i64,
) -> Result<ReferencePage<'a>> {
    let (cursor_ms, page_end_ms) = (window_ms.start, window_ms.end);
    if window_end(cursor_ms, page_end_ms, limit)? != page_end_ms {
        return Err(Error::Range);
    }
    if !instrument
        .to_string()
        .strip_suffix("-PERP.BINANCE")
        .is_some_and(symbol)
        || data_version.trim().is_empty()
    {
        return Err(Error::Shape);
    }
    let parsed = decode_json(raw)?;
    let rows = parsed.as_array().ok_or(Error::Shape)?;
    if rows.is_empty() {
        return Err(Error::Range);
    }
    if rows.len() > limit {
        return Err(Error::Shape);
    }
    let originals: Vec<&RawValue> = serde_json::from_slice(raw).map_err(|_| Error::Json)?;
    let received_at = OnlyTimestamp::from_unix_nanos(received_at_ns.into())
        .to_datetime()
        .map_err(|_| Error::Range)?;
    let mut next_ms = cursor_ms;
    let mut facts = Vec::with_capacity(rows.len());
    let (kind_name, kind) = family.fact_kind();
    for (row, original) in rows.iter().zip(&originals) {
        let fields = row
            .as_array()
            .filter(|fields| fields.len() == 12)
            .ok_or(Error::Shape)?;
        let open_ms = fields[0].as_i64().ok_or(Error::Shape)?;
        if open_ms != next_ms {
            return Err(Error::Order);
        }
        next_ms = open_ms.checked_add(MINUTE_MS).ok_or(Error::Range)?;
        if next_ms > page_end_ms
            || fields[6].as_i64() != Some(next_ms - 1)
            || i128::from(next_ms) * 1_000_000 > i128::from(received_at_ns)
        {
            return Err(Error::Range);
        }
        let open = positive_price(&fields[1])?;
        let high = positive_price(&fields[2])?;
        let low = positive_price(&fields[3])?;
        let close = positive_price(&fields[4])?;
        if low > open || low > close || high < open || high < close {
            return Err(Error::Shape);
        }
        let id = fact_id(instrument, kind_name, open_ms, data_version, &close)?;
        let hash = original_sha256(original.get().as_bytes());
        let precision = u8::try_from(close.fractional_precision()).map_err(|_| Error::Shape)?;
        facts.push(
            OnlyReferencePriceFact::new(OnlyReferencePriceFactInput {
                fact_id: id,
                instrument_id: instrument.clone(),
                kind,
                value: OnlyPrice::new(close, precision).map_err(|_| Error::Shape)?,
                ts_event: OnlyTimestamp::from_unix_millis(next_ms.into())
                    .to_datetime_exact()
                    .map_err(|_| Error::Range)?,
                ts_init: received_at,
                source: "BINANCE_USDM".into(),
                source_sequence: (open_ms / MINUTE_MS).into(),
                data_version: data_version.into(),
                revision: 0.into(),
                provider_evidence_id: Some(format!("BINANCE-USDM-HISTORY-ROW-{hash}")),
                source_record_hash: Some(hash),
            })
            .map_err(|_| Error::Shape)?,
        );
    }
    Ok(ReferencePage {
        next_ms,
        facts,
        originals,
    })
}

#[cfg(test)]
#[path = "tests/usdm_reference_history_tests.rs"]
mod tests;
