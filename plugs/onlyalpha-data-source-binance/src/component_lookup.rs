//! 将规范行情映射到当前 world 的值类型。
use super::*;
use onlyalpha_data_source_binance::{reference_capture::read_json, spot_normalize};
use onlyalpha_domain::value::{OnlyCurrency, OnlyMoney, OnlyPrice, OnlyQuantity};
fn currency(c: &OnlyCurrency) -> Currency {
    Currency {
        code: c.code().into(),
        precision: c.precision(),
        kind: c.currency_type().as_str().into(),
    }
}
fn price(p: &OnlyPrice) -> Amount {
    (p.value().to_string(), p.precision())
}
fn qty(q: &OnlyQuantity) -> Amount {
    (q.value().to_string(), q.precision())
}
fn money(m: &OnlyMoney) -> Money {
    Money {
        value: m.amount().to_string(),
        currency: currency(m.currency()),
    }
}
pub(super) fn instruments(bytes: &[u8], symbols: &[String]) -> Option<Vec<Instrument>> {
    let document = read_json(bytes).ok()?;
    let rows = document["symbols"]
        .as_array()
        .filter(|r| r.len() <= 10001)?;
    let mut seen = std::collections::BTreeSet::new();
    rows.iter()
        .map(|row| {
            let i = spot_normalize::instrument(row).ok()?;
            let f = i.specification();
            let raw_symbol = f.raw_symbol().value().to_owned();
            if !seen.insert(raw_symbol.clone())
                || (!symbols.is_empty() && !symbols.contains(&raw_symbol))
            {
                return None;
            }
            Some(Instrument {
                id: f.instrument_id().to_string(),
                raw_symbol,
                asset_class: f.asset_class().as_str().into(),
                instrument_type: f.instrument_type().as_str().into(),
                market_type: f.market_type().as_str().into(),
                quote_currency: currency(f.quote_currency()),
                settlement_currency: currency(f.settlement_currency()),
                base_currency: f.base_currency().as_ref().map(currency),
                margin_currency: f.margin_currency().as_ref().map(currency),
                price_precision: *f.price_precision(),
                quantity_precision: *f.quantity_precision(),
                tick_size: price(f.tick_size()),
                step_size: qty(f.step_size()),
                multiplier: f.contract_multiplier().value().to_string(),
                minimum_quantity: f.minimum_quantity().as_ref().map(qty),
                maximum_quantity: f.maximum_quantity().as_ref().map(qty),
                minimum_notional: f.minimum_notional().as_ref().map(money),
                maximum_notional: f.maximum_notional().as_ref().map(money),
                minimum_price: f.minimum_price().as_ref().map(price),
                maximum_price: f.maximum_price().as_ref().map(price),
                lot_size: f.lot_size().as_ref().map(qty),
                version: f.version().to_string(),
                activation: f.activation_time().map(|v| v.to_string()),
                effective_from: f.effective_from().map(|v| v.to_string()),
                effective_to: f.effective_to().map(|v| v.to_string()),
                timezone: f.timezone().clone(),
                calendar_id: f.trading_calendar_id().as_ref().map(|v| v.value().into()),
                session_profile: f.session_profile_id().as_ref().map(|v| v.value().into()),
                status: f.status().as_str().into(),
            })
        })
        .collect()
}
pub(super) fn quotes(bytes: &[u8], symbols: &[String]) -> Option<Vec<Quote>> {
    let doc = read_json(bytes).ok()?;
    let mut seen = std::collections::BTreeSet::new();
    doc.as_array()?
        .iter()
        .map(|row| {
            let symbol = row["symbol"].as_str()?;
            if !seen.insert(symbol) || !symbols.iter().any(|s| s == symbol) {
                return None;
            }
            let q = spot_normalize::quote(row).ok()?;
            Some(Quote {
                instrument: q.instrument_id,
                last: q.last_price,
                change_percent: q.change_pct,
                event_ns: q.ts_event_ns,
            })
        })
        .collect()
}
