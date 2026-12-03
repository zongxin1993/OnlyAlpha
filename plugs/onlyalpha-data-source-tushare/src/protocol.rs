//! Bounded Tushare wire decoding and immutable security selection.
use jiff::civil::Date;
use onlyalpha_json::{JsonError, JsonLimits};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Configuration,
    Request,
    Deadline,
    Status,
    TooLarge,
    Unavailable,
    Shape,
    Permission,
    Provider,
    Conflict,
    Calendar,
    Empty,
    Evidence,
}
impl Error {
    pub fn code(self) -> &'static str {
        match self {
            Self::Configuration => "TUSHARE_CONFIG_INVALID",
            Self::Request => "TUSHARE_REQUEST_FAILED",
            Self::Deadline => "TUSHARE_DEADLINE_EXCEEDED",
            Self::Status => "TUSHARE_HTTP_STATUS",
            Self::TooLarge => "TUSHARE_RESPONSE_TOO_LARGE",
            Self::Unavailable => "TUSHARE_RESPONSE_UNAVAILABLE",
            Self::Shape => "TUSHARE_RESPONSE_INVALID",
            Self::Permission => "TUSHARE_PERMISSION_DENIED",
            Self::Provider => "TUSHARE_PROVIDER_ERROR",
            Self::Conflict => "TUSHARE_DUPLICATE_CONFLICT",
            Self::Calendar => "TUSHARE_CALENDAR_INVALID",
            Self::Empty => "TUSHARE_EMPTY_RESPONSE",
            Self::Evidence => "TUSHARE_EVIDENCE_INVALID",
        }
    }
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.code())
    }
}
impl std::error::Error for Error {}
pub type Result<T> = std::result::Result<T, Error>;
pub const MAX_RESPONSE: usize = 8 * 1024 * 1024;
/// Non-secret request context; the credential is never part of evidence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Query {
    pub api: String,
    pub parameters: BTreeMap<String, String>,
    pub fields: String,
}
impl Query {
    pub fn public_body(&self) -> Vec<u8> {
        onlyalpha_json::compact_bytes(&self.record())
    }

    pub(crate) fn record(&self) -> Value {
        serde_json::json!({"api_name":self.api,"params":self.parameters,"fields":self.fields})
    }
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn restore(value: &Value) -> Result<Self> {
        let query = Self::new(
            value["api_name"].as_str().ok_or(Error::Configuration)?,
            serde_json::from_value(value["params"].clone()).map_err(|_| Error::Configuration)?,
            value["fields"].as_str().ok_or(Error::Configuration)?,
        )?;
        if query.record() != *value {
            return Err(Error::Configuration);
        }
        Ok(query)
    }
    pub fn new(api: &str, parameters: BTreeMap<String, String>, fields: &str) -> Result<Self> {
        if !matches!(
            api,
            "daily" | "fund_daily" | "adj_factor" | "stock_basic" | "fund_basic" | "trade_cal"
        ) || parameters.keys().any(|k| {
            !matches!(
                k.as_str(),
                "ts_code" | "start_date" | "end_date" | "exchange" | "list_status" | "market"
            )
        }) || parameters.values().any(|v| v.len() > 128)
            || fields.len() > 1024
        {
            return Err(Error::Configuration);
        }
        Ok(Self {
            api: api.into(),
            parameters,
            fields: fields.into(),
        })
    }
}
pub(crate) const RESPONSE_LIMITS: JsonLimits = JsonLimits {
    max_input_bytes: MAX_RESPONSE,
    max_output_bytes: MAX_RESPONSE,
    max_depth: 64,
    max_nodes: MAX_RESPONSE,
    max_object_members: MAX_RESPONSE,
    max_errors: 1,
    max_number_bytes: MAX_RESPONSE,
    max_abs_exponent: Some(4096),
};
pub(crate) fn response_json(bytes: &[u8]) -> Result<Value> {
    onlyalpha_json::parse_value(bytes, &RESPONSE_LIMITS).map_err(|error| match error {
        JsonError::ResourceLimit => Error::TooLarge,
        JsonError::Unavailable => Error::Unavailable,
        _ => Error::Shape,
    })
}

/// 表格值保留 JSON 数字精度。原始响应字节由读取边界单独保留。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Table {
    pub fields: Vec<String>,
    pub rows: Vec<BTreeMap<String, Value>>,
}
impl Table {
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        Self::from_value(&response_json(bytes)?)
    }
    pub(crate) fn from_value(v: &Value) -> Result<Self> {
        match v["code"].as_i64() {
            Some(0) => (),
            Some(2002) => return Err(Error::Permission),
            Some(_) => return Err(Error::Provider),
            None => return Err(Error::Shape),
        }
        let data = &v["data"];
        let fields = data["fields"]
            .as_array()
            .filter(|fields| !fields.is_empty() && fields.len() <= 64)
            .ok_or(Error::Shape)?
            .iter()
            .map(|v| {
                v.as_str()
                    .filter(|s| s.len() <= 128)
                    .map(str::to_owned)
                    .ok_or(Error::Shape)
            })
            .collect::<Result<Vec<_>>>()?;
        let items = data["items"].as_array().ok_or(Error::Shape)?;
        if items.len() > 6000 {
            return Err(Error::TooLarge);
        }
        if fields.iter().any(String::is_empty)
            || fields.iter().collect::<BTreeSet<_>>().len() != fields.len()
        {
            return Err(Error::Shape);
        }
        #[cfg(not(target_arch = "wasm32"))]
        crate::http::check_table_shape(data)?;
        let rows = items
            .iter()
            .map(|item| {
                let cells = item
                    .as_array()
                    .filter(|v| v.len() == fields.len())
                    .ok_or(Error::Shape)?;
                Ok(fields.iter().cloned().zip(cells.iter().cloned()).collect())
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Self { fields, rows })
    }
    pub fn require(&self, fields: &[&str]) -> Result<()> {
        if fields.iter().any(|f| !self.fields.iter().any(|v| v == f)) {
            Err(Error::Shape)
        } else {
            Ok(())
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Asset {
    Equity,
    Etf,
}
pub fn symbol(instrument_id: &str) -> Result<String> {
    let (code, venue) = instrument_id.rsplit_once('.').ok_or(Error::Configuration)?;
    if code.len() != 6 || !code.bytes().all(|c| c.is_ascii_digit()) {
        return Err(Error::Configuration);
    }
    let suffix = match venue {
        "XSHG" => "SH",
        "XSHE" => "SZ",
        "XBSE" => "BJ",
        _ => return Err(Error::Configuration),
    };
    Ok(format!("{code}.{suffix}"))
}
pub(crate) fn text<'a>(row: &'a BTreeMap<String, Value>, field: &str) -> Result<&'a str> {
    row.get(field)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty() && s.len() <= 128)
        .ok_or(Error::Shape)
}
pub fn date(raw: &str) -> Result<Date> {
    if raw.len() != 8 || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Error::Shape);
    }
    let year = raw[0..4].parse::<i16>().map_err(|_| Error::Shape)?;
    if year < 1 {
        return Err(Error::Shape);
    }
    Date::new(
        year,
        raw[4..6].parse().map_err(|_| Error::Shape)?,
        raw[6..8].parse().map_err(|_| Error::Shape)?,
    )
    .map_err(|_| Error::Shape)
}
pub fn exchange(venue: &str) -> Option<&'static str> {
    match venue {
        "XSHG" => Some("SSE"),
        "XSHE" => Some("SZSE"),
        "XBSE" => Some("BSE"),
        _ => None,
    }
}
pub fn securities_query(exchange: &str, asset: Asset) -> Result<Query> {
    if !matches!(exchange, "SSE" | "SZSE" | "BSE") {
        return Err(Error::Configuration);
    }
    let (api, params, fields) = match asset {
        Asset::Equity => (
            "stock_basic",
            BTreeMap::from([
                ("exchange".into(), exchange.into()),
                ("list_status".into(), "L".into()),
            ]),
            "ts_code,symbol,name,market,exchange,list_date,delist_date",
        ),
        Asset::Etf => (
            "fund_basic",
            BTreeMap::from([("market".into(), "E".into())]),
            "ts_code,name,market,list_date,delist_date",
        ),
    };
    Query::new(api, params, fields)
}

/// Decode the exact response and return the deduplicated rows in provider-symbol order.
pub fn securities_rows(
    exchange: &str,
    asset: Asset,
    raw: &[u8],
    mut check_budget: impl FnMut() -> Result<()>,
) -> Result<Vec<BTreeMap<String, Value>>> {
    securities_query(exchange, asset)?;
    let table = Table::decode(raw)?;
    table.require(&["ts_code", "name", "market", "list_date", "delist_date"])?;
    let mut by_symbol = BTreeMap::new();
    let expected_suffix = match exchange {
        "SSE" => "SH",
        "SZSE" => "SZ",
        _ => "BJ",
    };
    for row in &table.rows {
        check_budget()?;
        let code = text(row, "ts_code")?;
        let (n, suffix) = code.split_once('.').ok_or(Error::Shape)?;
        let venue = match suffix {
            "SH" => "XSHG",
            "SZ" => "XSHE",
            "BJ" => "XBSE",
            _ => return Err(Error::Shape),
        };
        symbol(&format!("{n}.{venue}"))?;
        if asset == Asset::Equity
            && (text(row, "exchange")? != exchange
                || suffix
                    != match exchange {
                        "SSE" => "SH",
                        "SZSE" => "SZ",
                        _ => "BJ",
                    })
        {
            return Err(Error::Shape);
        }
        text(row, "name")?;
        let market = text(row, "market")?;
        if asset == Asset::Etf && market != "E" {
            return Err(Error::Shape);
        }
        date(text(row, "list_date")?)?;
        if let Some(Value::String(d)) = row.get("delist_date")
            && !d.is_empty()
        {
            date(d)?;
        }
        if suffix != expected_suffix {
            continue;
        }
        if let Some(previous) = by_symbol.insert(code, row)
            && previous != row
        {
            return Err(Error::Conflict);
        }
    }
    Ok(by_symbol.into_values().cloned().collect())
}

pub fn equity_identity<'a>(
    venue: &str,
    row: &'a BTreeMap<String, Value>,
) -> Result<(String, &'a str)> {
    let display = text(row, "symbol")?;
    let instrument = format!("{display}.{venue}");
    if text(row, "ts_code")? != symbol(&instrument)? {
        return Err(Error::Evidence);
    }
    Ok((instrument, display))
}
