//! Binance Spot payload normalization. No storage, clock or Product authority.
use crate::wire::{Error, Result};
use bigdecimal::BigDecimal;
use onlyalpha_domain::{
    enums::{OnlyAdjustmentType, OnlySessionType},
    instrument::OnlyInstrument,
    market::{OnlyBar, OnlyBarInput, OnlyBarSemantic, OnlyBarType, OnlyBarTypeInput},
    numeric::OnlyDecimal,
    time::OnlyTimestamp,
    value::{OnlyPrice, OnlyQuantity},
};
use serde_json::Value;
use std::str::FromStr;
fn text(v: &Value) -> Result<&str> {
    v.as_str()
        .filter(|s| !s.is_empty() && s.len() <= 128)
        .ok_or(Error::Shape)
}
fn number(v: &Value) -> Result<BigDecimal> {
    let value = BigDecimal::from_str(text(v)?).map_err(|_| Error::Shape)?;
    let (coefficient, scale) = value.as_bigint_and_exponent();
    if scale.unsigned_abs() > 128 || coefficient.to_string().len() > 128 {
        return Err(Error::TooLarge);
    }
    Ok(value)
}
fn positive(v: &Value) -> Result<BigDecimal> {
    let n = number(v)?;
    if n <= 0 { Err(Error::Shape) } else { Ok(n) }
}
pub(crate) fn raw_decimal(v: &Value, normalize: bool) -> Result<OnlyDecimal> {
    let n = number(v)?;
    if normalize {
        let spelling = if n == 0 && text(v)?.starts_with('-') {
            "-0".into()
        } else {
            n.normalized().to_string()
        };
        spelling.parse().map_err(|_| Error::Shape)
    } else {
        text(v)?.parse().map_err(|_| Error::Shape)
    }
}
pub fn instrument(raw: &Value) -> Result<OnlyInstrument> {
    onlyalpha_market_crypto::spot::instrument(raw).map_err(|error| match error {
        onlyalpha_market_crypto::spot::InstrumentError::Shape => Error::Shape,
        onlyalpha_market_crypto::spot::InstrumentError::TooLarge => Error::TooLarge,
    })
}
/// Canonical provider-base 1m only. Event/init are the closed interval end,
/// matching the existing normalization; receive/ingest times belong to evidence.
pub fn rest_bar(raw: &Value, instrument: &OnlyInstrument) -> Result<OnlyBar> {
    rest_bar_interval(raw, instrument, 1)
}

/// Binance-native interval normalization; interval and grid are provider-owned.
pub fn rest_bar_interval(
    raw: &Value,
    instrument: &OnlyInstrument,
    minutes: u16,
) -> Result<OnlyBar> {
    bar_interval(raw, instrument, minutes, true)
}
pub(crate) fn bar_interval(
    raw: &Value,
    instrument: &OnlyInstrument,
    minutes: u16,
    spot: bool,
) -> Result<OnlyBar> {
    let f = instrument.specification();
    if f.venue().value() != "BINANCE"
        || f.asset_class().as_str() != "CRYPTOCURRENCY"
        || f.instrument_type().as_str()
            != if spot {
                "CRYPTO_SPOT"
            } else {
                "CRYPTO_PERPETUAL"
            }
        || f.market_type().as_str() != if spot { "CASH" } else { "DERIVATIVE" }
    {
        return Err(Error::Shape);
    }

    normalized_kline(
        raw,
        f.instrument_id(),
        *f.price_precision(),
        *f.quantity_precision(),
        minutes,
    )
}
/// 原生 REST 与 WASM 共用的规范 K 线转换。
pub fn normalized_kline(
    raw: &Value,
    instrument: &onlyalpha_domain::identifiers::OnlyInstrumentId,
    price_precision: u8,
    quantity_precision: u8,
    minutes: u16,
) -> Result<OnlyBar> {
    let stride = crate::wire::native_interval(minutes)?.1;
    let row = raw
        .as_array()
        .filter(|r| r.len() >= 11)
        .ok_or(Error::Shape)?;
    let start = row[0]
        .as_i64()
        .filter(|n| *n >= 0 && n % stride == 0)
        .ok_or(Error::Range)?;
    let end = start.checked_add(stride).ok_or(Error::Range)?;
    if row[6].as_i64() != Some(end - 1) {
        return Err(Error::Range);
    }
    let start = OnlyTimestamp::from_unix_millis(start.into())
        .to_datetime_exact()
        .map_err(|_| Error::Range)?;
    let end = OnlyTimestamp::from_unix_millis(end.into())
        .to_datetime_exact()
        .map_err(|_| Error::Range)?;
    let price = |v: &Value| {
        OnlyPrice::new(raw_decimal(v, true)?, price_precision).map_err(|_| Error::Shape)
    };
    // K 线记录已发生成交的汇总量。下单步长不限制历史原件的有效位数。
    let quantity = |v: &Value, floor: u8| {
        let amount = raw_decimal(v, true)?;
        let digits = u8::try_from(amount.fractional_precision()).map_err(|_| Error::Shape)?;
        OnlyQuantity::new(amount, floor.max(digits)).map_err(|_| Error::Shape)
    };
    let quote_precision = price_precision
        .checked_add(quantity_precision)
        .ok_or(Error::Shape)?;
    let count = row[8].as_i64().filter(|n| *n >= 0).ok_or(Error::Shape)?;
    let bar_type = OnlyBarType::new(OnlyBarTypeInput {
        instrument_id: instrument.clone(),
        semantic: OnlyBarSemantic::fixed_duration(minutes.into(), None)
            .map_err(|_| Error::Shape)?,
    })
    .map_err(|_| Error::Shape)?;
    OnlyBar::new(OnlyBarInput {
        bar_type,
        open: price(&row[1])?,
        high: price(&row[2])?,
        low: price(&row[3])?,
        close: price(&row[4])?,
        volume: quantity(&row[5], quantity_precision)?,
        quote_volume: Some(quantity(&row[7], quote_precision)?),
        trade_count: Some(count.into()),
        turnover: None,
        open_interest: None,
        bar_start: start,
        bar_end: end,
        ts_event: end,
        ts_init: end,
        is_closed: true,
        revision: 0.into(),
        adjustment_type: OnlyAdjustmentType::Raw,
        trading_day: start.date(),
        session_type: OnlySessionType::Continuous,
    })
    .map_err(|_| Error::Shape)
}
pub struct Quote {
    pub instrument_id: String,
    pub last_price: String,
    pub change_pct: String,
    pub ts_event_ns: i64,
}
pub fn quote(raw: &Value) -> Result<Quote> {
    let symbol = text(&raw["symbol"])?;
    if !crate::wire::symbol(symbol) {
        return Err(Error::Shape);
    }
    let _ = positive(&raw["lastPrice"])?;
    let _ = number(&raw["priceChangePercent"])?;
    let event = raw["closeTime"]
        .as_i64()
        .filter(|n| *n > 0)
        .and_then(|n| n.checked_mul(1000000))
        .ok_or(Error::Shape)?;
    Ok(Quote {
        instrument_id: format!("{symbol}.BINANCE"),
        last_price: raw_decimal(&raw["lastPrice"], false)?.to_string(),
        change_pct: raw_decimal(&raw["priceChangePercent"], false)?.to_string(),
        ts_event_ns: event,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use onlyalpha_domain::base::OnlyDomainModel;
    use serde_json::{Value, json};
    fn symbol() -> Value {
        json!({"symbol":"BTCUSDT","baseAsset":"BTC","quoteAsset":"USDT","status":"TRADING","filters":[
            {"filterType":"PRICE_FILTER","tickSize":"0.01000000"},
            {"filterType":"LOT_SIZE","stepSize":"0.00001000","minQty":"0.00001000"}
        ]})
    }
    #[test]
    fn unicode_spot_instruments_and_quotes_preserve_provider_spelling() {
        let mut raw = symbol();
        raw["symbol"] = json!("币安人生USDT");
        raw["baseAsset"] = json!("币安人生");
        let instrument = instrument(&raw).unwrap();
        assert_eq!(
            instrument.specification().instrument_id().to_string(),
            "币安人生USDT.BINANCE"
        );
        assert_eq!(
            instrument
                .specification()
                .base_currency()
                .as_ref()
                .unwrap()
                .code(),
            "币安人生"
        );
        assert_eq!(
            OnlyInstrument::from_record(&instrument.to_record()).unwrap(),
            instrument
        );
        let value = quote(&json!({"symbol":"币安人生USDT","lastPrice":"1.00","priceChangePercent":"0","closeTime":1})).unwrap();
        assert_eq!(value.instrument_id, "币安人生USDT.BINANCE");
    }
    fn row() -> Value {
        json!([
            0,
            "10.000",
            "11.0",
            "9.00000",
            "10.5000",
            "1.230000",
            59999,
            "12.915000",
            3,
            "0",
            "0",
            "0"
        ])
    }
    #[test]
    fn exchange_filters_and_rest_bar_use_the_original_canonical_domain() {
        let i = instrument(&symbol()).unwrap();
        let r = i.to_record();
        assert_eq!(r["model_type"], "OnlyInstrument");
        assert_eq!(r["price_precision"], 2);
        assert_eq!(r["quantity_precision"], 5);
        assert_eq!(
            r["tick_size"],
            json!({"schema_version":1,"value":"0.01","precision":2})
        );
        assert_eq!(
            r["step_size"],
            json!({"schema_version":1,"value":"0.00001","precision":5})
        );
        let b = rest_bar(&row(), &i).unwrap().to_record();
        assert_eq!(
            b["open"],
            json!({"schema_version":1,"value":"10","precision":2})
        );
        assert_eq!(
            b["close"],
            json!({"schema_version":1,"value":"10.5","precision":2})
        );
        assert_eq!(
            b["volume"],
            json!({"schema_version":1,"value":"1.23","precision":5})
        );
        assert_eq!(
            b["quote_volume"],
            json!({"schema_version":1,"value":"12.915","precision":7})
        );
        assert_eq!(b["bar_start"], "1970-01-01T00:00:00Z");
        assert_eq!(b["bar_end"], "1970-01-01T00:01:00Z");
        assert_eq!(b["ts_event"], b["bar_end"]);
        assert_eq!(b["ts_init"], b["bar_end"]);
        assert_eq!(b["session_type"], "CONTINUOUS");
        assert_eq!(b["revision"], 0);
        assert_eq!(b["is_closed"], true);
        assert_eq!(b["bar_type"]["semantic"]["formation"]["window_minutes"], 1);
    }
    // Binance 官方 BTCUSDT-1m-2024-03-08.zip，成交汇总精度超过下单步长。
    #[test]
    fn historical_volume_keeps_source_digits_without_changing_lot_or_price() {
        let instrument = instrument(&symbol()).unwrap();
        let mut original = json!([
            1709911680000_i64,
            "69049.99000000",
            "69484.00000000",
            "69044.05000000",
            "69484.00000000",
            "936.21215700",
            1709911739999_i64,
            "64889982.36850963",
            39149,
            "612.89677700",
            "42477381.47486333",
            "0"
        ]);
        let bar = rest_bar(&original, &instrument).unwrap();
        assert_eq!(bar.volume().value().to_string(), "936.212157");
        assert_eq!(bar.volume().precision(), 6);
        let quote = bar.quote_volume().as_ref().unwrap();
        assert_eq!(quote.value().to_string(), "64889982.36850963");
        assert_eq!(quote.precision(), 8);
        assert_eq!(*instrument.specification().quantity_precision(), 5);
        for (i, invalid) in [(5, "0.0000000000000000001"), (7, "-1"), (1, "69049.991")] {
            let saved = std::mem::replace(&mut original[i], json!(invalid));
            assert!(rest_bar(&original, &instrument).is_err());
            original[i] = saved;
        }
    }

    #[test]
    fn invalid_market_payloads_never_become_canonical_bars() {
        let i = instrument(&symbol()).unwrap();
        for (index, value) in [
            (0, json!(-1)),
            (0, json!(1)),
            (1, json!("NaN")),
            (1, json!("1E+999999999")),
            (1, json!("10.001")),
            (2, json!("8")),
            (5, json!("-1")),
            (8, json!(-1)),
            (8, json!(true)),
        ] {
            let mut r = row();
            r[index] = value;
            assert!(rest_bar(&r, &i).is_err());
        }
        let mut s = symbol();
        s["filters"][0]["tickSize"] = json!("0");
        assert!(instrument(&s).is_err());
        let mut s = symbol();
        s["filters"][1]["stepSize"] = json!("1E-100000000");
        assert!(instrument(&s).is_err());
        let mut s = symbol();
        let duplicate = s["filters"][0].clone();
        s["filters"].as_array_mut().unwrap().push(duplicate);
        assert!(instrument(&s).is_err());
    }
    #[test]
    fn quotes_keep_provider_scale_and_explicit_event_time() {
        let q=quote(&json!({"symbol":"BTCUSDT","lastPrice":"83547.33000000","priceChangePercent":"-0.614","closeTime":1800000000123_i64})).unwrap();
        assert_eq!(q.instrument_id, "BTCUSDT.BINANCE");
        assert_eq!(q.last_price, "83547.33000000");
        assert_eq!(q.change_pct, "-0.614");
        assert_eq!(q.ts_event_ns, 1800000000123000000_i64);
        assert!(
            quote(
                &json!({"symbol":"BTCUSDT","lastPrice":"0","priceChangePercent":"1","closeTime":1})
            )
            .is_err()
        );
    }
    #[test]
    fn signed_zero_and_foreign_instruments_keep_distinct_meanings() {
        let i = instrument(&symbol()).unwrap();
        let mut r = row();
        for index in [1, 3, 4, 5, 7] {
            r[index] = json!("-0.000");
        }
        let b = rest_bar(&r, &i).unwrap().to_record();
        assert_eq!(b["open"]["value"], "-0");
        assert_eq!(b["volume"]["value"], "-0");
        let mut foreign = i.to_record();
        foreign["instrument_id"]["venue"]["value"] = json!("X");
        let foreign = OnlyInstrument::from_record(&foreign).unwrap();
        assert!(rest_bar(&row(), &foreign).is_err());
        let q=quote(&json!({"symbol":"BTCUSDT","lastPrice":"1.00","priceChangePercent":"-0.000","closeTime":1})).unwrap();
        assert_eq!(q.change_pct, "-0.000");
    }
}
