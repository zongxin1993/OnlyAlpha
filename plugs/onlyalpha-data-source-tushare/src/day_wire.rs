//! Projection of the provider's daily normalization onto the two independent WIT worlds.
use super::calendar_wire;
use super::wire::*;
use jiff::{Span, civil::Date};
use onlyalpha_data_source_tushare::{
    daily::{self, Asset, Evidence, HistoricalDay},
    protocol::{self, Query},
};
use onlyalpha_domain::{
    calendar::OnlyTradingCalendar,
    enums::OnlyCurrencyType,
    identifiers::OnlyInstrumentId,
    time::{OnlyTimeZone, OnlyTimestamp, OnlyTradingDay, OnlyUtcDateTime},
    value::OnlyCurrency,
};
use sha2::{Digest, Sha256};

struct Plan {
    instrument: OnlyInstrumentId,
    start: OnlyUtcDateTime,
    end: OnlyUtcDateTime,
    anchor: Option<Date>,
    first: Date,
    cal_first: Date,
    cal_last: Date,
    template: OnlyTradingCalendar,
    asset: Asset,
    adjustment: daily::Adjustment,
    exchange: &'static str,
    queries: Vec<Query>,
}

fn plan(config: &TushareDayConfig, input: &DayHistory) -> Option<Plan> {
    let exchange = protocol::exchange(&config.venue)?;
    let asset = match input.asset {
        DayAsset::Equity => Asset::Equity,
        DayAsset::Etf => Asset::Etf,
    };
    let template = calendar_wire::template(&config.venue, &input.calendar)?;
    if input.currency.code != "CNY"
        || input.currency.kind != "FIAT"
        || input.currency.precision > 18
        || input.price_precision > 18
        || input.quantity_precision > 18
        || asset == Asset::Etf && config.adjustment != Adjustment::Raw
    {
        return None;
    }
    let adjustment = match config.adjustment {
        Adjustment::Raw => daily::Adjustment::None,
        Adjustment::Forward => daily::Adjustment::Qfq,
        Adjustment::Backward => daily::Adjustment::Hfq,
    };
    let instrument: OnlyInstrumentId = input.instrument.parse().ok()?;
    if instrument.venue().value() != config.venue
        || !matches!(&input.semantic.formation,Formation::Day(v) if v=="SESSION_START")
        || !matches!(input.semantic.price, PriceKind::Trade)
        || config.adjustment != input.semantic.adjustment
        || input.anchor.is_some() != matches!(config.adjustment, Adjustment::Forward)
    {
        return None;
    }
    let start: OnlyUtcDateTime = input.start.parse().ok()?;
    let end: OnlyUtcDateTime = input.end.parse().ok()?;
    if start >= end {
        return None;
    }
    let tz = OnlyTimeZone::new("Asia/Shanghai").ok()?;
    let first = tz.to_civil(start).ok()?.date();
    let last_ns = end.timestamp().total_nanoseconds().checked_sub(1000)?;
    let last = tz
        .to_civil(
            OnlyTimestamp::from_unix_nanos(last_ns.into())
                .to_datetime_exact()
                .ok()?,
        )
        .ok()?
        .date();
    let anchor = input
        .anchor
        .as_deref()
        .map(str::parse::<Date>)
        .transpose()
        .ok()?;
    let cal_first = first.min(anchor.unwrap_or(first));
    let cal_last = last.max(anchor.unwrap_or(last));
    if cal_first.checked_add(Span::new().days(5000)).ok()? < cal_last
        || template.effective_from().is_some_and(|d| cal_first < d)
        || template.effective_to().is_some_and(|d| cal_last >= d)
    {
        return None;
    }
    let mut queries = vec![daily::calendar_query(&config.venue, cal_first, cal_last).ok()?];
    if asset == Asset::Equity {
        queries.push(protocol::securities_query(exchange, asset).ok()?);
    }
    queries.extend(daily::price_queries(&instrument, asset, adjustment, first, last, anchor).ok()?);
    Some(Plan {
        instrument,
        start,
        end,
        anchor,
        first,
        cal_first,
        cal_last,
        template,
        asset,
        adjustment,
        exchange,
        queries,
    })
}
fn wire_query(q: &Query) -> DailyQuery {
    DailyQuery {
        api: q.api.clone(),
        fields: q.fields.clone(),
        parameters: q
            .parameters
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
    }
}
pub fn queries(config: &TushareDayConfig, input: &DayHistory) -> Option<Vec<DailyQuery>> {
    Some(
        plan(config, input)?
            .queries
            .iter()
            .map(wire_query)
            .collect(),
    )
}
pub fn digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
pub fn replay(
    config: &TushareDayConfig,
    input: &DayHistory,
    observed: Vec<DailyObservation>,
    at: &str,
) -> Option<DailyResult> {
    let p = plan(config, input)?;
    let at: OnlyUtcDateTime = at.parse().ok()?;
    if observed.len() != p.queries.len() {
        return None;
    }
    let mut evidence = Vec::new();
    let mut price_times = Vec::new();
    for (row, q) in observed.into_iter().zip(&p.queries) {
        let expected = wire_query(q);
        let started: OnlyUtcDateTime = row.producer_started.parse().ok()?;
        let received: OnlyUtcDateTime = row.received_at.parse().ok()?;
        if expected.api != row.query.api
            || expected.fields != row.query.fields
            || expected.parameters != row.query.parameters
            || received < started
            || received > at
            || digest(&row.bytes) != row.original_sha256
        {
            return None;
        }
        if matches!(q.api.as_str(), "daily" | "fund_daily" | "adj_factor") {
            price_times.push(started)
        }
        evidence.push(Evidence {
            query: q.clone(),
            response: row.bytes,
        });
    }
    let mut evidence = evidence.into_iter();
    let calendar = daily::frozen_calendar(
        p.template.input(),
        p.cal_first,
        p.cal_last,
        evidence.next()?,
        (),
    )
    .ok()?
    .calendar;
    if let Some(day) = p.anchor {
        let close = calendar
            .session_intervals_for_trading_day(OnlyTradingDay::new(day).ok()?)
            .ok()?
            .iter()
            .map(|(_, close)| *close)
            .max()?;
        if close > *price_times.get(1)? {
            return None;
        }
    }
    let code = protocol::symbol(&input.instrument).ok()?;
    let display = code.split_once('.')?.0;
    if p.asset == Asset::Equity {
        let securities =
            daily::frozen_securities(p.exchange, p.asset, evidence.next()?, ()).ok()?;
        let row = securities
            .rows
            .iter()
            .find(|r| r.get("ts_code").and_then(|v| v.as_str()) == Some(&code))?;
        if protocol::date(row.get("list_date")?.as_str()?).ok()? > p.first
            || protocol::equity_identity(&config.venue, row).ok()?.0 != input.instrument
        {
            return None;
        }
    }
    let currency = OnlyCurrency::new(
        &input.currency.code,
        input.currency.precision,
        OnlyCurrencyType::Fiat,
    )
    .ok()?;
    let request = HistoricalDay {
        instrument: &p.instrument,
        currency: &currency,
        price_precision: input.price_precision,
        quantity_precision: input.quantity_precision,
        calendar: &calendar,
        start: p.start,
        end: p.end,
        adjustment: p.adjustment,
        asset: p.asset,
        anchor: p.anchor,
    };
    let result = request
        .replay_originals(evidence.collect(), *price_times.iter().min()?)
        .ok()?;
    let bars = result
        .bars
        .iter()
        .map(|b| Bar {
            instrument: input.instrument.clone(),
            semantic: input.semantic.clone(),
            open: (b.open().value().to_string(), b.open().precision()),
            high: (b.high().value().to_string(), b.high().precision()),
            low: (b.low().value().to_string(), b.low().precision()),
            close: (b.close().value().to_string(), b.close().precision()),
            volume: (b.volume().value().to_string(), b.volume().precision()),
            quote_volume: None,
            turnover: b.turnover().as_ref().map(|m| Money {
                value: m.amount().to_string(),
                currency: input.currency.clone(),
            }),
            trade_count: None,
            open_interest: None,
            start: b.bar_start().to_string(),
            end: b.bar_end().to_string(),
            event_at: b.ts_event().to_string(),
            initialized_at: b.ts_init().to_string(),
            closed: *b.is_closed(),
            revision: b.revision().to_string(),
            adjustment: config.adjustment,
            day: b.trading_day().to_string(),
            session_kind: b.session_type().as_str().into(),
        })
        .collect();
    let trading_calendar = calendar_wire::project(&calendar);
    let factor_basis = match result.factor_basis {
        None => None,
        Some(v) => Some(FactorBasis {
            instrument: input.instrument.clone(),
            anchor: input.anchor.clone(),
            anchor_factor: v["anchor_factor"].as_str()?.into(),
            factors: v["factors"]
                .as_object()?
                .iter()
                .map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
                .collect::<Option<_>>()?,
        }),
    };
    let (class, kind) = match p.asset {
        Asset::Equity => ("EQUITY", "EQUITY"),
        Asset::Etf => ("FUND", "ETF"),
    };
    Some(DailyResult {
        bars,
        trading_calendar,
        security: DailySecurity {
            display: Security {
                instrument: input.instrument.clone(),
                display_symbol: display.into(),
                venue: config.venue.clone(),
                market: "CN_EQUITY".into(),
                asset_class: class.into(),
                instrument_type: kind.into(),
                status: "UNKNOWN".into(),
                capabilities: vec![Capability::HistoricalDay],
            },
            asset: kind.into(),
            currency: "CNY".into(),
            price_precision: input.price_precision,
            quantity_precision: input.quantity_precision,
            volume_unit: "SHARE".into(),
            turnover_unit: "CNY".into(),
            provider_volume_multiple: 100,
            provider_amount_multiple: 1000,
            session_profile: input.calendar.profile.clone(),
        },
        factor_basis,
        normalized_fingerprint: result.normalized_daily_fingerprint,
        bar_query: wire_query(
            p.queries
                .iter()
                .find(|q| matches!(q.api.as_str(), "daily" | "fund_daily"))?,
        ),
    })
}
