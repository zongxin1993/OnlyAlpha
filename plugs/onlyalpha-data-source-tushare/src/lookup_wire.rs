//! 证券候选与独立交易日历的 Tushare 原件查询及语义投影。
use super::{calendar_wire, wire::*};
use jiff::civil::Date;
use onlyalpha_data_source_tushare::{
    daily,
    protocol::{self, Asset, Query},
};
pub enum Lookup {
    Securities(SecurityScope),
    Calendar(HistoricalCalendarRequest),
}
fn asset(scope: SecurityScope) -> Asset {
    match scope {
        SecurityScope::ListedEquities => Asset::Equity,
        SecurityScope::ListedFundCandidates => Asset::Etf,
    }
}
fn interval(venue: &str, input: &HistoricalCalendarRequest) -> Option<(Date, Date)> {
    let first = input.start.parse::<Date>().ok()?;
    let last = input.end.parse::<Date>().ok()?;
    let template = calendar_wire::template(venue, &input.template)?;
    if last < first
        || last > first.checked_add(jiff::Span::new().days(5000)).ok()?
        || template.effective_from().is_some_and(|d| first < d)
        || template.effective_to().is_some_and(|d| last >= d)
    {
        return None;
    }
    Some((first, last))
}
impl Lookup {
    pub fn query(&self, venue: &str) -> Option<Query> {
        let exchange = protocol::exchange(venue)?;
        match self {
            Self::Securities(scope) => protocol::securities_query(exchange, asset(*scope)).ok(),
            Self::Calendar(input) => {
                let (start, end) = interval(venue, input)?;
                daily::calendar_query(venue, start, end).ok()
            }
        }
    }
}
pub fn securities(
    venue: &str,
    scope: SecurityScope,
    bytes: &[u8],
) -> Option<HistoricalSecuritiesResult> {
    let rows =
        protocol::securities_rows(protocol::exchange(venue)?, asset(scope), bytes, || Ok(()))
            .ok()?;
    let rows = rows
        .iter()
        .map(|r| {
            let code = r.get("ts_code")?.as_str()?.split_once('.')?.0;
            let instrument = format!("{code}.{venue}");
            if matches!(scope, SecurityScope::ListedEquities)
                && protocol::equity_identity(venue, r).ok()?.0 != instrument
            {
                return None;
            }
            let date = |s: &str| protocol::date(s).ok().map(|d| d.to_string());
            let delisted_on = match r.get("delist_date")? {
                v if v.is_null() => None,
                v => match v.as_str()? {
                    "" => None,
                    s => Some(date(s)?),
                },
            };
            Some(HistoricalSecurity {
                instrument,
                name: r.get("name")?.as_str()?.into(),
                market: r.get("market")?.as_str()?.into(),
                listed_on: date(r.get("list_date")?.as_str()?)?,
                delisted_on,
            })
        })
        .collect::<Option<_>>()?;
    Some(HistoricalSecuritiesResult { scope, rows })
}
pub fn calendar(
    venue: &str,
    input: &HistoricalCalendarRequest,
    bytes: Vec<u8>,
) -> Option<Calendar> {
    let (start, end) = interval(venue, input)?;
    let template = calendar_wire::template(venue, &input.template)?;
    let query = daily::calendar_query(venue, start, end).ok()?;
    Some(calendar_wire::project(
        &daily::frozen_calendar(
            template.input(),
            start,
            end,
            daily::Evidence {
                query,
                response: bytes,
            },
            (),
        )
        .ok()?
        .calendar,
    ))
}
