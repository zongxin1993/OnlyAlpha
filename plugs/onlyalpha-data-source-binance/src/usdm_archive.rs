//! Binance USD-M 日归档和月归档的离线回测输入。

use crate::{
    official_day::{self, DAY_MS, MAX_BYTES},
    reference_capture::original_sha256,
    spot_normalize::raw_decimal,
    usdm_facts::contract_bar,
    wire::{Error, Result},
};
use onlyalpha_domain::{
    base::OnlyDomainModel,
    enums::OnlyContractType,
    instrument::{OnlyInstrument, OnlyInstrumentKind},
    market::{OnlyBar, OnlyReferencePriceFact, OnlyReferencePriceFactInput},
    numeric::OnlyDecimal,
    time::OnlyTimestamp,
    trading::OnlyReferencePriceKind,
    value::OnlyPrice,
};
use serde_json::{Value, json};
use std::io::Read;

const MINUTE_MS: i64 = 60_000;
const HEADER: &str = "open_time,open,high,low,close,volume,close_time,quote_volume,count,taker_buy_volume,taker_buy_quote_volume,ignore";

/// 使用归档及模拟可见时间派生的参考价来源。
pub const ARCHIVE_REFERENCE_SOURCE: &str = "BINANCE_USDM_ARCHIVE_BACKTEST";

/// 官方归档的价格系列，由宿主的独立摘要绑定。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsdmArchiveKind {
    Contract,
    Mark,
    Index,
}

/// 来源授权方固定的日档原件。三个价种文件同名，必须同时核对下载地址。
pub struct OfficialUsdmDayPins<'a> {
    pub zip_uri: &'a str,
    pub archive_sha256: &'a str,
    pub checksum_sha256: &'a str,
    pub member_sha256: &'a str,
}

/// 宿主独立固定的官方月档地址、ZIP、校验文件和完整 CSV 成员摘要。
#[cfg(not(target_arch = "wasm32"))]
pub struct OfficialUsdmMonthPins<'a> {
    pub zip_uri: &'a str,
    pub archive_sha256: &'a str,
    pub checksum_sha256: &'a str,
    pub member_sha256: &'a str,
}

impl UsdmArchiveKind {
    fn uri(self, period: &str, name: &str) -> String {
        let series = match self {
            Self::Contract => "klines",
            Self::Mark => "markPriceKlines",
            Self::Index => "indexPriceKlines",
        };
        format!(
            "https://data.binance.vision/data/futures/um/{period}/{series}/BTCUSDT/1m/{name}.zip"
        )
    }

    pub(crate) fn validate_uri(self, start_ms: i64, uri: &str) -> Result<String> {
        let name = official_day::basename(start_ms)?;
        if uri != self.uri("daily", &name) {
            return Err(Error::Evidence);
        }
        Ok(name)
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl OfficialUsdmMonthPins<'_> {
    fn scope(&self, start_ms: i64, kind: UsdmArchiveKind) -> Result<(String, i64)> {
        let date = OnlyTimestamp::from_unix_millis(start_ms.into())
            .to_datetime_exact()
            .map_err(|_| Error::Range)?
            .date();
        if start_ms < 0 || start_ms % DAY_MS != 0 || date.day() != 1 {
            return Err(Error::Range);
        }
        let name = format!("BTCUSDT-1m-{:04}-{:02}", date.year(), date.month());
        if self.zip_uri != kind.uri("monthly", &name) {
            return Err(Error::Evidence);
        }
        Ok((name, start_ms + i64::from(date.days_in_month()) * DAY_MS))
    }
}

impl OfficialUsdmDayPins<'_> {
    fn verified_csv(
        &self,
        archive: &[u8],
        checksum: &[u8],
        day_start_ms: i64,
        kind: UsdmArchiveKind,
    ) -> Result<Vec<u8>> {
        let name = kind.validate_uri(day_start_ms, self.zip_uri)?;
        official_day::verified_csv(
            &name,
            archive,
            checksum,
            self.archive_sha256,
            self.checksum_sha256,
            true,
        )
    }

    /// 每次 begin 只验证原件和行数，页内逐行验证所有字段，避免单次调用越过燃料预算。
    fn page_text(
        &self,
        archive: &[u8],
        checksum: &[u8],
        day: i64,
        kind: UsdmArchiveKind,
    ) -> Result<String> {
        let bytes = self.verified_csv(archive, checksum, day, kind)?;
        if original_sha256(&bytes) != self.member_sha256 {
            return Err(Error::Evidence);
        }
        let csv = String::from_utf8(bytes).map_err(|_| Error::Shape)?;
        let mut lines = csv.lines();
        if lines.next() != Some(HEADER) {
            return Err(Error::Shape);
        }
        if lines.take(1441).count() != 1440 {
            return Err(Error::Range);
        }
        day.checked_add(DAY_MS).ok_or(Error::Range)?;
        Ok(csv)
    }
}

/// 冻结组件只接受整日请求。先绑定原件，按页核实每行的时间与十进制字段，
/// 由宿主在两个独立实例完成全部页面后才交付数据。
pub struct ContractPages {
    day: i64,
    rows: Vec<String>,
}

impl ContractPages {
    pub(crate) fn open(
        archive: &[u8],
        checksum: &[u8],
        pins: &OfficialUsdmDayPins<'_>,
        day: i64,
    ) -> Result<Self> {
        let csv = pins.page_text(archive, checksum, day, UsdmArchiveKind::Contract)?;
        let rows = csv.lines().skip(1).map(str::to_owned).collect();
        Ok(Self { day, rows })
    }

    pub(crate) fn bars(
        &self,
        instrument: &OnlyInstrument,
        offset: usize,
        count: usize,
    ) -> Result<Vec<OnlyBar>> {
        let end = offset.checked_add(count).ok_or(Error::Range)?;
        let page = self
            .rows
            .get(offset..end)
            .filter(|p| !p.is_empty())
            .ok_or(Error::Range)?;
        page.iter()
            .enumerate()
            .map(|(index, raw)| {
                let row = Minute::parse(raw)?;
                row.verify(self.day + (offset + index) as i64 * MINUTE_MS)?;
                row.into_bar(instrument)
            })
            .collect()
    }
}

enum Grid {
    Day(i64),
    // 月档可能缺行。保留原始顺序，按开盘时间定位窗口，不把行号当作分钟序号。
    #[cfg(not(target_arch = "wasm32"))]
    Month(Vec<i64>),
}

/// 已核验的 BTCUSDT USD-M 1m CSV 归档。
pub struct UsdmMinuteArchive {
    csv: String,
    sha256: String,
    grid: Grid,
    kind: UsdmArchiveKind,
}

impl UsdmMinuteArchive {
    pub(crate) fn open_reference_pages(
        archive: &[u8],
        checksum: &[u8],
        pins: &OfficialUsdmDayPins<'_>,
        day_start_ms: i64,
        kind: UsdmArchiveKind,
    ) -> Result<Self> {
        if kind == UsdmArchiveKind::Contract {
            return Err(Error::Evidence);
        }
        Ok(Self {
            csv: pins.page_text(archive, checksum, day_start_ms, kind)?,
            sha256: pins.member_sha256.to_owned(),
            grid: Grid::Day(day_start_ms),
            kind,
        })
    }

    /// 在授权的角色和原件摘要下核验官方 ZIP、校验文件和唯一 CSV 成员。
    pub fn open_official_day(
        archive: &[u8],
        checksum: &[u8],
        pins: &OfficialUsdmDayPins<'_>,
        day_start_ms: i64,
        kind: UsdmArchiveKind,
    ) -> Result<Self> {
        let csv = pins.verified_csv(archive, checksum, day_start_ms, kind)?;
        Self::open(csv.as_slice(), pins.member_sha256, day_start_ms, kind)
    }

    /// 仅供原生离线回放。核验 UTC 月首、价种和完整月档原件，按原序校验每一行。
    /// 缺失分钟两侧可分别读取，任何包含缺失分钟的窗口都会被拒绝。
    #[cfg(not(target_arch = "wasm32"))]
    pub fn open_official_month(
        archive: &[u8],
        checksum: &[u8],
        pins: &OfficialUsdmMonthPins<'_>,
        month_start_ms: i64,
        kind: UsdmArchiveKind,
    ) -> Result<Self> {
        let (name, end) = pins.scope(month_start_ms, kind)?;
        let csv = official_day::verified_csv(
            &name,
            archive,
            checksum,
            pins.archive_sha256,
            pins.checksum_sha256,
            true,
        )?;
        Self::month_csv(csv, pins.member_sha256, month_start_ms..end, kind)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn month_csv(
        bytes: Vec<u8>,
        expected_sha256: &str,
        month: std::ops::Range<i64>,
        kind: UsdmArchiveKind,
    ) -> Result<Self> {
        let sha256 = original_sha256(&bytes);
        if sha256 != expected_sha256 {
            return Err(Error::Evidence);
        }
        let csv = String::from_utf8(bytes).map_err(|_| Error::Shape)?;
        let mut lines = csv.lines();
        if lines.next() != Some(HEADER) {
            return Err(Error::Shape);
        }
        let mut opens = Vec::new();
        for raw in lines {
            let row = Minute::parse(raw)?;
            if !month.contains(&row.open_ms) || row.open_ms % MINUTE_MS != 0 {
                return Err(Error::Range);
            }
            if opens.last().is_some_and(|prior| *prior >= row.open_ms) {
                return Err(Error::Order);
            }
            row.verify(row.open_ms)?;
            opens.push(row.open_ms);
        }
        if opens.is_empty() {
            return Err(Error::Range);
        }
        Ok(Self {
            csv,
            sha256,
            grid: Grid::Month(opens),
            kind,
        })
    }

    /// 读取已解压原 CSV。宿主须独立固定价种、UTC 日期与原字节 SHA-256。
    /// 三种归档使用相同表头，文件内容无法证明宿主提供的价种标签。
    pub fn open(
        reader: impl Read,
        expected_sha256: &str,
        day_start_ms: i64,
        kind: UsdmArchiveKind,
    ) -> Result<Self> {
        if day_start_ms < 0 || day_start_ms % DAY_MS != 0 {
            return Err(Error::Range);
        }
        let day_end_ms = day_start_ms.checked_add(DAY_MS).ok_or(Error::Range)?;
        OnlyTimestamp::from_unix_millis(day_end_ms.into())
            .to_datetime_exact()
            .map_err(|_| Error::Range)?;
        let mut bytes = Vec::new();
        reader
            .take(MAX_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| Error::Evidence)?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err(Error::TooLarge);
        }
        let sha256 = original_sha256(&bytes);
        if sha256 != expected_sha256 {
            return Err(Error::Evidence);
        }
        let csv = String::from_utf8(bytes).map_err(|_| Error::Shape)?;
        let mut lines = csv.lines();
        if lines.next() != Some(HEADER) {
            return Err(Error::Shape);
        }
        let mut expected_open = day_start_ms;
        for raw in lines {
            if expected_open == day_end_ms {
                return Err(Error::Range);
            }
            Minute::parse(raw)?.verify(expected_open)?;
            expected_open += MINUTE_MS;
        }
        if expected_open != day_end_ms {
            return Err(Error::Range);
        }
        Ok(Self {
            csv,
            sha256,
            grid: Grid::Day(day_start_ms),
            kind,
        })
    }

    /// 由 Contract 原件产生开盘时间在指定半开区间的闭合 Bar。
    pub fn bars(
        &self,
        instrument: &OnlyInstrument,
        from_ms: i64,
        to_ms: i64,
    ) -> Result<Vec<OnlyBar>> {
        if self.kind != UsdmArchiveKind::Contract {
            return Err(Error::Evidence);
        }
        self.window(instrument, from_ms, to_ms)?
            .map(|raw| {
                let row = Minute::parse(raw)?;
                row.into_bar(instrument)
            })
            .collect()
    }

    /// 从 MARK 或 INDEX 原件重算切片记录，保留 CSV 原行及其摘要。
    /// `ts_init` 是闭合加模拟延迟。调用方另行持有归档下载证据。
    pub fn reference_rows(
        &self,
        instrument: &OnlyInstrument,
        from_ms: i64,
        to_ms: i64,
        data_version: &str,
        visibility_delay_ns: u64,
    ) -> Result<Vec<Value>> {
        self.reference_rows_for(
            instrument,
            from_ms,
            to_ms,
            data_version,
            visibility_delay_ns,
            ARCHIVE_REFERENCE_SOURCE,
        )
    }

    /// 用官方原件受控回放来源生成 MARK 或 INDEX，保留原档案和原行证据。
    pub fn funding_sim_reference_rows(
        &self,
        instrument: &OnlyInstrument,
        from_ms: i64,
        to_ms: i64,
        data_version: &str,
        visibility_delay_ns: u64,
    ) -> Result<Vec<Value>> {
        self.reference_rows_for(
            instrument,
            from_ms,
            to_ms,
            data_version,
            visibility_delay_ns,
            crate::usdm_funding_replay::SOURCE,
        )
    }

    /// 读取选定 MARK 原行的开盘价，用于交叉核对结算原行。
    pub fn mark_open(&self, instrument: &OnlyInstrument, open_ms: i64) -> Result<OnlyDecimal> {
        if self.kind != UsdmArchiveKind::Mark {
            return Err(Error::Evidence);
        }
        let end_ms = open_ms.checked_add(MINUTE_MS).ok_or(Error::Range)?;
        let raw = self
            .window(instrument, open_ms, end_ms)?
            .next()
            .ok_or(Error::Range)?;
        decimal(Minute::parse(raw)?.fields[1])
    }

    fn reference_rows_for(
        &self,
        instrument: &OnlyInstrument,
        from_ms: i64,
        to_ms: i64,
        data_version: &str,
        visibility_delay_ns: u64,
        source: &str,
    ) -> Result<Vec<Value>> {
        let (kind_name, kind) = match self.kind {
            UsdmArchiveKind::Mark => ("MARK", OnlyReferencePriceKind::Mark),
            UsdmArchiveKind::Index => ("INDEX", OnlyReferencePriceKind::Index),
            UsdmArchiveKind::Contract => return Err(Error::Evidence),
        };
        if data_version.trim().is_empty() || data_version.len() > 256 {
            return Err(Error::Shape);
        }
        if !visibility_delay_ns.is_multiple_of(1000) {
            return Err(Error::Range);
        }
        let id = instrument.specification().instrument_id();
        let fact_domain = if source == ARCHIVE_REFERENCE_SOURCE {
            "BINANCE_USDM_ARCHIVE_BACKTEST_REFERENCE_V1"
        } else {
            "BINANCE_USDM_OFFICIAL_FUNDING_CONTROLLED_REPLAY_REFERENCE_V1"
        };
        self.window(instrument, from_ms, to_ms)?
            .enumerate()
            .map(|(index, raw)| {
                let row = Minute::parse(raw)?;
                row.verify(from_ms + index as i64 * MINUTE_MS)?;
                let close = decimal(row.fields[4])?;
                let precision =
                    u8::try_from(close.fractional_precision()).map_err(|_| Error::Shape)?;
                let economic_close = close
                    .to_bounded_plain_string(256, 128)
                    .ok_or(Error::Range)?;
                let end_ms = row.close_ms + 1;
                let visible_ns = i128::from(end_ms) * 1_000_000 + i128::from(visibility_delay_ns);
                let row_sha256 = original_sha256(raw.as_bytes());
                let fact_digest = original_sha256(&onlyalpha_json::compact_bytes(&json!([
                    fact_domain,
                    id.to_string(),
                    kind_name,
                    row.open_ms,
                    data_version,
                    visibility_delay_ns,
                    economic_close,
                ])));
                let evidence_digest = original_sha256(&onlyalpha_json::compact_bytes(&json!([
                    "BINANCE_USDM_ARCHIVE_CSV_ROW_V1",
                    id.to_string(),
                    kind_name,
                    self.sha256,
                    row.open_ms,
                    row_sha256,
                ])));
                let fact = OnlyReferencePriceFact::new(OnlyReferencePriceFactInput {
                    fact_id: format!("BINANCE-USDM-ARCHIVE-REPLAY-{kind_name}-{fact_digest}"),
                    instrument_id: id.clone(),
                    kind,
                    value: OnlyPrice::new(close, precision).map_err(|_| Error::Shape)?,
                    ts_event: OnlyTimestamp::from_unix_millis(end_ms.into())
                        .to_datetime_exact()
                        .map_err(|_| Error::Range)?,
                    ts_init: OnlyTimestamp::from_unix_nanos(visible_ns.into())
                        .to_datetime_exact()
                        .map_err(|_| Error::Range)?,
                    source: source.into(),
                    source_sequence: (row.open_ms / MINUTE_MS).into(),
                    data_version: data_version.into(),
                    revision: 0.into(),
                    provider_evidence_id: Some(format!(
                        "BINANCE-USDM-ARCHIVE-ROW-{evidence_digest}"
                    )),
                    source_record_hash: Some(row_sha256.clone()),
                })
                .map_err(|_| Error::Shape)?;
                Ok(json!({"raw": raw, "raw_sha256": row_sha256, "facts": [fact.to_record()]}))
            })
            .collect()
    }

    pub(crate) fn validate_instrument(instrument: &OnlyInstrument) -> Result<()> {
        let spec = instrument.specification();
        if !matches!(
            instrument.kind(),
            OnlyInstrumentKind::CryptoPerpetual(OnlyContractType::Linear)
        ) || spec.instrument_id().to_string() != "BTCUSDT-PERP.BINANCE"
            || spec.raw_symbol().value() != "BTCUSDT"
            || spec
                .base_currency()
                .as_ref()
                .is_none_or(|v| v.code() != "BTC")
            || spec.quote_currency().code() != "USDT"
            || spec.settlement_currency().code() != "USDT"
            || spec.margin_currency().as_ref() != Some(spec.quote_currency())
            || spec.contract_multiplier().value() != &decimal("1")?
        {
            return Err(Error::Evidence);
        }
        Ok(())
    }

    fn window<'a>(
        &'a self,
        instrument: &OnlyInstrument,
        from_ms: i64,
        to_ms: i64,
    ) -> Result<impl Iterator<Item = &'a str> + use<'a>> {
        Self::validate_instrument(instrument)?;
        if from_ms < 0 || from_ms >= to_ms || from_ms % MINUTE_MS != 0 || to_ms % MINUTE_MS != 0 {
            return Err(Error::Range);
        }
        let count = usize::try_from((to_ms - from_ms) / MINUTE_MS).map_err(|_| Error::Range)?;
        let first = match &self.grid {
            Grid::Day(start) => {
                if from_ms < *start || to_ms > *start + DAY_MS {
                    return Err(Error::Range);
                }
                ((from_ms - *start) / MINUTE_MS) as usize
            }
            #[cfg(not(target_arch = "wasm32"))]
            Grid::Month(opens) => {
                let first = opens.binary_search(&from_ms).map_err(|_| Error::Range)?;
                // 首尾分钟和行数同时吻合，结合全档严格递增、整分钟对齐，即可证明中间无缺口。
                if opens[first..].get(count - 1) != Some(&(to_ms - MINUTE_MS)) {
                    return Err(Error::Range);
                }
                first
            }
        };
        Ok(self.csv.lines().skip(1 + first).take(count))
    }
}

struct Minute<'a> {
    fields: [&'a str; 12],
    open_ms: i64,
    close_ms: i64,
    count: i64,
}

impl<'a> Minute<'a> {
    fn parse(raw: &'a str) -> Result<Self> {
        let mut columns = raw.split(',');
        let mut fields = [""; 12];
        for field in &mut fields {
            *field = columns.next().ok_or(Error::Shape)?;
        }
        if columns.next().is_some() {
            return Err(Error::Shape);
        }
        let integer = |index: usize| -> Result<i64> {
            let value = fields[index];
            if !value.bytes().all(|byte| byte.is_ascii_digit()) {
                return Err(Error::Shape);
            }
            value.parse().map_err(|_| Error::Shape)
        };
        Ok(Self {
            fields,
            open_ms: integer(0)?,
            close_ms: integer(6)?,
            count: integer(8)?,
        })
    }

    fn into_bar(self, instrument: &OnlyInstrument) -> Result<OnlyBar> {
        let fields = self.fields;
        contract_bar(
            &json!([
                self.open_ms,
                fields[1],
                fields[2],
                fields[3],
                fields[4],
                fields[5],
                self.close_ms,
                fields[7],
                self.count,
                fields[9],
                fields[10],
                fields[11]
            ]),
            instrument,
        )
    }

    fn verify(&self, expected_open: i64) -> Result<()> {
        if self.open_ms != expected_open {
            return Err(Error::Order);
        }
        if self.close_ms != expected_open + MINUTE_MS - 1 {
            return Err(Error::Range);
        }
        let [open, high, low, close] = [1, 2, 3, 4].map(|index| decimal(self.fields[index]));
        let (open, high, low, close) = (open?, high?, low?, close?);
        if low.is_zero() || low > open || low > close || high < open || high < close {
            return Err(Error::Shape);
        }
        for index in [5, 7, 9, 10, 11] {
            decimal(self.fields[index])?;
        }
        Ok(())
    }
}

fn decimal(value: &str) -> Result<OnlyDecimal> {
    if !value
        .bytes()
        .all(|byte| byte.is_ascii_digit() || b"+-.eE".contains(&byte))
    {
        return Err(Error::Shape);
    }
    let value = raw_decimal(&Value::String(value.into()), false)?;
    if value.is_negative() {
        return Err(Error::Shape);
    }
    Ok(value)
}

#[cfg(test)]
#[path = "tests/usdm_archive_tests.rs"]
mod tests;
