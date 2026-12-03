//! 冻结日历、证券和日线原件的确定性归一化；网络及证据归档由宿主负责。
#[cfg(not(target_arch = "wasm32"))]
use crate::http;
pub(crate) use crate::protocol::securities_query;
pub use crate::protocol::{Asset, date};
use crate::protocol::{Error, Query, Result, Table};
use crate::protocol::{securities_rows, text};
#[cfg(target_arch = "wasm32")]
type Instant = ();
use bigdecimal::{BigDecimal, num_bigint::BigInt};
use jiff::{Span, civil::Date};
use onlyalpha_domain::{
    base::OnlyDomainModel,
    calendar::{OnlyTradingCalendar, OnlyTradingCalendarInput},
    identifiers::OnlyInstrumentId,
    market::OnlyBar,
    time::{OnlyTradingDay, OnlyUtcDateTime},
    value::{OnlyCurrency, OnlyMoney, OnlyPrice, OnlyQuantity},
};
#[cfg(not(target_arch = "wasm32"))]
use onlyalpha_integration_contract::source::Budget;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
#[cfg(not(target_arch = "wasm32"))]
use std::time::Instant;
use std::{collections::BTreeMap, str::FromStr};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Adjustment {
    None,
    Qfq,
    Hfq,
}
impl Adjustment {
    fn canonical(self) -> &'static str {
        match self {
            Self::None => "RAW",
            Self::Qfq => "FORWARD",
            Self::Hfq => "BACKWARD",
        }
    }
}
/// 已确定单位的行情输入。历史行情无须构造交易 tick、交易状态或可下单数量。
pub struct HistoricalDay<'a> {
    pub instrument: &'a OnlyInstrumentId,
    pub currency: &'a OnlyCurrency,
    pub price_precision: u8,
    pub quantity_precision: u8,
    pub calendar: &'a OnlyTradingCalendar,
    pub start: OnlyUtcDateTime,
    pub end: OnlyUtcDateTime,
    pub adjustment: Adjustment,
    pub asset: Asset,
    /// 显式前复权基准必须是冻结日历内的交易日。
    pub anchor: Option<Date>,
}
impl HistoricalDay<'_> {
    #[cfg(target_arch = "wasm32")]
    pub fn replay_originals(
        &self,
        evidence: Vec<Evidence>,
        closed_through: OnlyUtcDateTime,
    ) -> Result<DailyResult> {
        if (self.adjustment == Adjustment::Qfq) != self.anchor.is_some() {
            return Err(Error::Configuration);
        }
        normalize(self, &Plan::new(self)?, evidence, closed_through, ())
    }
    pub fn queries(&self) -> Result<Vec<Query>> {
        Ok(Plan::new(self)?.queries)
    }
    /// 精确重放关联到同一请求的原始响应；不构造 Transport 或解密凭据。
    #[cfg(not(target_arch = "wasm32"))]
    pub fn replay(
        &self,
        evidence: Vec<Evidence>,
        now: OnlyUtcDateTime,
        budget: Budget,
    ) -> Result<DailyResult> {
        let deadline = http::deadline(budget)?;
        let plan = Plan::new(self)?;
        if (self.adjustment == Adjustment::Qfq) != self.anchor.is_some() {
            return Err(Error::Configuration);
        }
        normalize(self, &plan, evidence, now, deadline)
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Evidence {
    pub query: Query,
    pub response: Vec<u8>,
}
#[derive(Clone)]
pub struct DailyResult {
    pub bars: Vec<OnlyBar>,
    pub evidence: Vec<Evidence>,
    pub identical_duplicates: usize,
    /// 规范化因子表，独立保留实际 anchor 数值与原始响应。
    pub factor_basis: Option<Value>,
    pub normalized_daily_fingerprint: String,
}
/// Selection is separate from immutable provider evidence. A fund_basic
/// response identifies listed funds, including non-ETF products; no completeness
/// or ETF classification is inferred from its market=E flag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SecurityScope {
    ListedEquities,
    ListedFundCandidates,
}
#[derive(Clone)]
pub struct SecuritiesResult {
    pub evidence: Evidence,
    pub rows: Vec<BTreeMap<String, Value>>,
    pub exchange: String,
    pub scope: SecurityScope,
}
#[derive(Clone)]
pub struct CalendarResult {
    pub calendar: OnlyTradingCalendar,
    pub evidence: Evidence,
}
pub fn frozen_securities(
    exchange: &str,
    asset: Asset,
    evidence: Evidence,
    deadline: Instant,
) -> Result<SecuritiesResult> {
    if evidence.query != securities_query(exchange, asset)? {
        return Err(Error::Evidence);
    }
    let rows = securities_rows(exchange, asset, &evidence.response, || {
        ensure_time(deadline)
    })?;
    checked(
        deadline,
        SecuritiesResult {
            evidence,
            rows,
            exchange: exchange.into(),
            scope: match asset {
                Asset::Equity => SecurityScope::ListedEquities,
                Asset::Etf => SecurityScope::ListedFundCandidates,
            },
        },
    )
}

pub fn calendar_query(venue: &str, start: Date, end: Date) -> Result<Query> {
    let exchange = match venue {
        "XSHG" => "SSE",
        "XSHE" => "SZSE",
        "XBSE" => "SSE",
        _ => return Err(Error::Calendar),
    };
    Query::new(
        "trade_cal",
        BTreeMap::from([
            ("exchange".into(), exchange.into()),
            ("start_date".into(), format_date(start)),
            ("end_date".into(), format_date(end)),
        ]),
        "exchange,cal_date,is_open,pretrade_date",
    )
}
pub fn frozen_calendar(
    mut input: OnlyTradingCalendarInput,
    start: Date,
    end: Date,
    evidence: Evidence,
    deadline: Instant,
) -> Result<CalendarResult> {
    let query = calendar_query(input.venue_id.value(), start, end)?;
    if query != evidence.query
        || start > end
        || start
            .checked_add(Span::new().days(5000))
            .map_err(|_| Error::Calendar)?
            < end
    {
        return Err(Error::Evidence);
    }
    let response = &evidence.response;
    let table = Table::decode(response)?;
    table.require(&["exchange", "cal_date", "is_open"])?;
    let mut days = BTreeMap::new();
    for row in &table.rows {
        ensure_time(deadline)?;
        if text(row, "exchange")? != query.parameters.get("exchange").ok_or(Error::Calendar)? {
            return Err(Error::Calendar);
        }
        let day = date(text(row, "cal_date")?)?;
        if day < start || day > end {
            return Err(Error::Calendar);
        }
        let open = match row.get("is_open") {
            Some(Value::String(v)) if v == "1" => true,
            Some(Value::String(v)) if v == "0" => false,
            Some(Value::Number(n)) if n.as_i64() == Some(1) => true,
            Some(Value::Number(n)) if n.as_i64() == Some(0) => false,
            _ => return Err(Error::Calendar),
        };
        if let Some((previous, _)) = days.insert(day, (row, open))
            && previous != row
        {
            return Err(Error::Conflict);
        }
    }
    let mut holidays = Vec::new();
    let mut day = start;
    while day <= end {
        ensure_time(deadline)?;
        let &(_, open) = days.get(&day).ok_or(Error::Calendar)?;
        if !open {
            holidays.push(day)
        }
        day = day
            .checked_add(Span::new().days(1))
            .map_err(|_| Error::Calendar)?;
    }

    input.holidays = holidays;
    input.weekend_days.clear();
    input.special_schedules.retain(|schedule| {
        schedule.trading_day().value() >= start && schedule.trading_day().value() <= end
    });
    for schedule in &input.special_schedules {
        ensure_time(deadline)?;
        let &(_, open) = days
            .get(&schedule.trading_day().value())
            .ok_or(Error::Calendar)?;
        if open == *schedule.is_closed() {
            return Err(Error::Calendar);
        }
    }
    input.effective_from = Some(start);
    input.effective_to = Some(day);
    let calendar = OnlyTradingCalendar::new(input).map_err(|_| Error::Calendar)?;
    checked(deadline, CalendarResult { calendar, evidence })
}

#[cfg(not(target_arch = "wasm32"))]
use crate::http::success as checked;
/// Wasmtime meters guest instructions, including every parsing and normalization loop.
#[cfg(target_arch = "wasm32")]
fn checked<T>(_: (), value: T) -> Result<T> {
    Ok(value)
}
fn ensure_time(deadline: Instant) -> Result<()> {
    checked(deadline, ())
}
struct Plan {
    start: Date,
    end: Date,
    factor_start: Date,
    factor_end: Date,
    queries: Vec<Query>,
}
impl Plan {
    fn new(request: &HistoricalDay<'_>) -> Result<Self> {
        if request.start >= request.end
            || request.calendar.timezone().name() != "Asia/Shanghai"
            || request.instrument.venue() != request.calendar.venue_id()
            || request.currency.code() != "CNY"
            || request.anchor.is_some() && request.adjustment != Adjustment::Qfq
        {
            return Err(Error::Configuration);
        }
        if request.asset == Asset::Etf && request.adjustment != Adjustment::None {
            return Err(Error::Configuration);
        }
        let start = request
            .calendar
            .timezone()
            .to_civil(request.start)
            .map_err(|_| Error::Calendar)?
            .date();
        let end_ns = request
            .end
            .timestamp()
            .total_nanoseconds()
            .checked_sub(1000)
            .ok_or(Error::Calendar)?;
        let end = onlyalpha_domain::time::OnlyTimestamp::from_unix_nanos(end_ns.into())
            .to_datetime_exact()
            .map_err(|_| Error::Calendar)?;
        let end = request
            .calendar
            .timezone()
            .to_civil(end)
            .map_err(|_| Error::Calendar)?
            .date();
        if start > end
            || start
                .checked_add(Span::new().days(5000))
                .map_err(|_| Error::Calendar)?
                < end
        {
            return Err(Error::Configuration);
        }
        day_plan(
            request.instrument,
            request.asset,
            request.adjustment,
            start,
            end,
            request.anchor,
        )
    }
}

fn day_plan(
    instrument: &OnlyInstrumentId,
    asset: Asset,
    adjustment: Adjustment,
    start: Date,
    end: Date,
    explicit_anchor: Option<Date>,
) -> Result<Plan> {
    let code = crate::protocol::symbol(&instrument.to_string())?;
    let parameters = BTreeMap::from([
        ("ts_code".into(), code),
        ("start_date".into(), format_date(start)),
        ("end_date".into(), format_date(end)),
    ]);
    let api = match asset {
        Asset::Equity => "daily",
        Asset::Etf => "fund_daily",
    };
    let mut queries = vec![Query::new(
        api,
        parameters.clone(),
        "ts_code,trade_date,open,high,low,close,vol,amount",
    )?];
    let anchor = explicit_anchor.unwrap_or(end);
    let factor_start = start.min(anchor);
    let factor_end = end.max(anchor);
    if factor_start
        .checked_add(Span::new().days(5000))
        .map_err(|_| Error::Calendar)?
        < factor_end
    {
        return Err(Error::Configuration);
    }
    if adjustment != Adjustment::None {
        let mut parameters = parameters;
        parameters.insert("start_date".into(), format_date(factor_start));
        parameters.insert("end_date".into(), format_date(factor_end));
        queries.push(Query::new(
            "adj_factor",
            parameters,
            "ts_code,trade_date,adj_factor",
        )?)
    }
    Ok(Plan {
        start,
        end,
        queries,
        factor_start,
        factor_end,
    })
}

pub fn price_queries(
    instrument: &OnlyInstrumentId,
    asset: Asset,
    adjustment: Adjustment,
    start: Date,
    end: Date,
    anchor: Option<Date>,
) -> Result<Vec<Query>> {
    if asset == Asset::Etf && adjustment != Adjustment::None {
        return Err(Error::Configuration);
    }
    Ok(day_plan(instrument, asset, adjustment, start, end, anchor)?.queries)
}
fn format_date(day: Date) -> String {
    format!("{:04}{:02}{:02}", day.year(), day.month(), day.day())
}
fn decimal(value: &Value) -> Result<BigDecimal> {
    let raw = match value {
        Value::String(v) => v.clone(),
        Value::Number(v) => v.to_string(),
        _ => return Err(Error::Shape),
    };
    if raw.len() > 128 {
        return Err(Error::TooLarge);
    }
    let number = BigDecimal::from_str(&raw).map_err(|_| Error::Shape)?;
    let (n, scale) = number.as_bigint_and_exponent();
    if scale.unsigned_abs() > 128 || n.to_string().len() > 128 {
        return Err(Error::TooLarge);
    }
    Ok(number)
}
/// Exact rational rounding to cents with ties to even. Never use f64 or a
/// precision-limited intermediate divide before final provider price rounding.
pub fn adjusted_price(price: &str, factor: &str, anchor: &str) -> Result<String> {
    let numerator =
        decimal(&Value::String(price.into()))? * decimal(&Value::String(factor.into()))?;
    let denominator = decimal(&Value::String(anchor.into()))?;
    if numerator <= 0 || denominator <= 0 {
        return Err(Error::Shape);
    }
    let (mut n, ns) = numerator.as_bigint_and_exponent();
    let (mut d, ds) = denominator.as_bigint_and_exponent();
    let shift = ds - ns + 2;
    if shift >= 0 {
        n *= BigInt::from(10).pow(shift as u32)
    } else {
        d *= BigInt::from(10).pow((-shift) as u32)
    }
    let mut quotient = &n / &d;
    let remainder = &n % &d;
    let twice = &remainder * BigInt::from(2);
    if twice > d || (twice == d && &quotient % 2 != BigInt::from(0)) {
        quotient += 1
    }
    Ok(BigDecimal::new(quotient, 2).to_string())
}
fn prices(row: &BTreeMap<String, Value>) -> Result<Vec<BigDecimal>> {
    let raw_prices = ["open", "high", "low", "close"]
        .map(|f| decimal(row.get(f).unwrap_or(&Value::Null)))
        .into_iter()
        .collect::<Result<Vec<_>>>()?;
    if raw_prices.iter().any(|p| p <= &BigDecimal::from(0))
        || raw_prices[1] < raw_prices[0]
        || raw_prices[1] < raw_prices[3]
        || raw_prices[2] > raw_prices[0]
        || raw_prices[2] > raw_prices[3]
        || raw_prices[1] < raw_prices[2]
    {
        return Err(Error::Shape);
    }
    Ok(raw_prices)
}

pub fn probe_bars(t: &Table, code: &str, start: Date, end: Date, deadline: Instant) -> Result<()> {
    t.require(&[
        "ts_code",
        "trade_date",
        "open",
        "high",
        "low",
        "close",
        "vol",
        "amount",
    ])?;
    let (rows, _) = by_day(t, code, start, end, deadline)?;
    if rows.is_empty() {
        return Err(Error::Empty);
    }
    for row in rows.values() {
        prices(row)?;
        let volume = decimal(row.get("vol").ok_or(Error::Shape)?)?;
        let amount = row
            .get("amount")
            .filter(|v| !v.is_null())
            .map(decimal)
            .transpose()?;
        if volume < 0 || amount.is_some_and(|n| n < 0) {
            return Err(Error::Shape);
        }
    }
    Ok(())
}

fn normalize(
    request: &HistoricalDay<'_>,
    plan: &Plan,
    evidence: Vec<Evidence>,
    now: OnlyUtcDateTime,
    deadline: Instant,
) -> Result<DailyResult> {
    ensure_time(deadline)?;
    if evidence.len() != plan.queries.len()
        || evidence
            .iter()
            .zip(&plan.queries)
            .any(|(e, q)| &e.query != q)
    {
        return Err(Error::Evidence);
    }
    let code = crate::protocol::symbol(&request.instrument.to_string())?;
    let table = Table::decode(&evidence[0].response)?;
    table.require(&[
        "ts_code",
        "trade_date",
        "open",
        "high",
        "low",
        "close",
        "vol",
    ])?;
    let (rows, duplicates) = by_day(&table, &code, plan.start, plan.end, deadline)?;
    let factors = if request.adjustment != Adjustment::None {
        let table = Table::decode(&evidence[1].response)?;
        table.require(&["ts_code", "trade_date", "adj_factor"])?;
        let (rows, _) = by_day(&table, &code, plan.factor_start, plan.factor_end, deadline)?;
        let mut out = BTreeMap::new();
        for (day, row) in rows {
            ensure_time(deadline)?;
            let trading_day = OnlyTradingDay::new(day).map_err(|_| Error::Calendar)?;
            if !request.calendar.is_effective_on(trading_day)
                || !request.calendar.is_trading_day(trading_day)
            {
                return Err(Error::Calendar);
            }
            let n = decimal(row.get("adj_factor").ok_or(Error::Shape)?)?;
            if n <= 0 {
                return Err(Error::Shape);
            }
            out.insert(day, n);
        }
        out
    } else {
        BTreeMap::new()
    };
    let anchor = if request.adjustment == Adjustment::Qfq {
        let anchor_day = request.anchor.ok_or(Error::Configuration)?;
        let day = OnlyTradingDay::new(anchor_day).map_err(|_| Error::Calendar)?;
        if !request.calendar.is_effective_on(day) || !request.calendar.is_trading_day(day) {
            return Err(Error::Calendar);
        }
        factors.get(&anchor_day).cloned().ok_or(Error::Evidence)?
    } else {
        BigDecimal::from(1)
    };
    let mut used_factors = BTreeMap::new();
    if let Some(day) = request.anchor {
        used_factors.insert(day, anchor.clone());
    }
    let mut daily_digest = Sha256::new();
    let mut bars = Vec::new();
    for (day, row) in rows {
        ensure_time(deadline)?;
        let day_value = OnlyTradingDay::new(day).map_err(|_| Error::Calendar)?;
        if !request.calendar.is_effective_on(day_value) {
            return Err(Error::Calendar);
        }
        let intervals = request
            .calendar
            .session_intervals_for_trading_day(day_value)
            .map_err(|_| Error::Calendar)?;
        let start = intervals.iter().map(|v| v.0).min().ok_or(Error::Calendar)?;
        let end = intervals.iter().map(|v| v.1).max().ok_or(Error::Calendar)?;
        let raw_prices = prices(&row)?;
        let vol = decimal(row.get("vol").ok_or(Error::Shape)?)?;
        if vol < 0 {
            return Err(Error::Shape);
        }
        let volume = OnlyQuantity::new(
            (&vol * BigDecimal::from(100))
                .normalized()
                .to_string()
                .parse()
                .map_err(|_| Error::Shape)?,
            request.quantity_precision,
        )
        .map_err(|_| Error::Shape)?;
        let turnover = match row.get("amount") {
            None | Some(Value::Null) => None,
            Some(v) => {
                let amount = decimal(v)?;
                if amount < 0 {
                    return Err(Error::Shape);
                }
                Some(
                    OnlyMoney::new(
                        (amount * BigDecimal::from(1000))
                            .normalized()
                            .to_string()
                            .parse()
                            .map_err(|_| Error::Shape)?,
                        request.currency.clone(),
                    )
                    .map_err(|_| Error::Shape)?
                    .to_record(),
                )
            }
        };
        // 民用日期查询可返回 UTC 窗口两端外的整个交易日；原响应保留，域值仍逐行验证。
        if end <= request.start || start >= request.end {
            continue;
        }
        if start < request.start || end > request.end || end > now {
            return Err(Error::Calendar);
        }
        let factor = if request.adjustment == Adjustment::None {
            BigDecimal::from(1)
        } else {
            factors.get(&day).cloned().ok_or(Error::Shape)?
        };
        let price = |index: usize| -> Result<Value> {
            let spelling = if request.adjustment == Adjustment::None {
                raw_prices[index].normalized().to_string()
            } else {
                adjusted_price(
                    &raw_prices[index].to_string(),
                    &factor.to_string(),
                    &anchor.to_string(),
                )?
            };
            OnlyPrice::new(
                spelling.parse().map_err(|_| Error::Shape)?,
                request.price_precision,
            )
            .map(|v| v.to_record())
            .map_err(|_| Error::Shape)
        };
        if request.adjustment != Adjustment::None {
            used_factors.insert(day, factor.clone());
        }
        // 价格、量、成交额逐交易日排序，规范数值后散列；表内行顺序不影响身份。
        let normalized = json!([
            day.to_string(),
            raw_prices
                .iter()
                .map(|n| n.normalized().to_string())
                .collect::<Vec<_>>(),
            vol.normalized().to_string(),
            row.get("amount")
                .filter(|n| !n.is_null())
                .map(decimal)
                .transpose()?
                .map(|n| n.normalized().to_string())
        ]);
        daily_digest.update(normalized.to_string().as_bytes());
        let raw = json!({"schema_version":1,"bar_type":{"schema_version":2,"instrument_id":request.instrument.to_record(),"semantic":{"schema_version":3,"formation":{"schema_version":1,"kind":"CALENDAR_PERIOD","unit":"DAY","count":1,"alignment":"SESSION_START"},"price_type":"LAST","adjustment_policy":request.adjustment.canonical()}},"open":price(0)?,"high":price(1)?,"low":price(2)?,"close":price(3)?,"volume":volume.to_record(),"quote_volume":null,"turnover":turnover,"trade_count":null,"open_interest":null,"bar_start":start.to_string(),"bar_end":end.to_string(),"ts_event":end.to_string(),"ts_init":end.to_string(),"is_closed":true,"revision":0,"adjustment_type":request.adjustment.canonical(),"trading_day":day.to_string(),"session_type":"REGULAR"});
        bars.push(OnlyBar::from_record(&raw).map_err(|_| Error::Shape)?);
    }
    if bars.is_empty() {
        let mut day = plan.start;
        while day <= plan.end {
            ensure_time(deadline)?;
            let trading_day = OnlyTradingDay::new(day).map_err(|_| Error::Calendar)?;
            if !request.calendar.is_effective_on(trading_day)
                || request.calendar.is_trading_day(trading_day)
            {
                return Err(Error::Empty);
            }
            day = day
                .checked_add(Span::new().days(1))
                .map_err(|_| Error::Calendar)?;
        }
    }
    let factor_basis = (request.adjustment != Adjustment::None).then(|| json!({
        "instrument_id":request.instrument.to_string(),
        "anchor":request.anchor.map(|d|json!({"schema_version":1,"value":d.to_string()})),
        "anchor_factor":anchor.normalized().to_string(),
        "factors":used_factors.iter().map(|(d,n)| (d.to_string(), n.normalized().to_string())).collect::<BTreeMap<_,_>>()
    }));
    checked(
        deadline,
        DailyResult {
            bars,
            evidence,
            factor_basis,
            normalized_daily_fingerprint: daily_digest
                .finalize()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect(),
            identical_duplicates: duplicates,
        },
    )
}
type RowsByDay = BTreeMap<Date, BTreeMap<String, Value>>;

fn by_day(
    table: &Table,
    code: &str,
    start: Date,
    end: Date,
    deadline: Instant,
) -> Result<(RowsByDay, usize)> {
    let mut rows = BTreeMap::new();
    let mut duplicates = 0;
    for row in &table.rows {
        ensure_time(deadline)?;
        if text(row, "ts_code")? != code {
            return Err(Error::Shape);
        }
        let day = date(text(row, "trade_date")?)?;
        if day < start || day > end {
            return Err(Error::Shape);
        }
        if let Some(previous) = rows.insert(day, row.clone()) {
            if previous != *row {
                return Err(Error::Conflict);
            }
            duplicates += 1;
        }
    }
    Ok((rows, duplicates))
}
