//! Offline BTCUSDT Spot one-minute archive. The caller supplies the trusted
//! content digest and full-file range from the archive manifest.
use crate::{
    spot_normalize,
    spot_rest::{Error, MINUTE_MS, Result},
};
use onlyalpha_domain::{instrument::OnlyInstrument, market::OnlyBar, time::OnlyTimestamp};
use onlyalpha_market_crypto::reference::raw_sha256;
use serde_json::{Value, json};
use std::io::Read;

const MAX_BYTES: u64 = 16 * 1024 * 1024;
const MAX_ROWS: usize = 31 * 24 * 60;
const SOURCE: &str = "BINANCE_SPOT_BTCUSDT_KLINE_1M_PUBLIC_ARCHIVE";
const DATA_VERSION: &str = "BINANCE_SPOT_BTCUSDT_KLINE_1M_CSV@1";

/// Validated original CSV for one Binance Spot archive file.
pub struct SpotMinuteArchive {
    csv: String,
    snapshot: String,
    start_ms: i64,
    end_ms: i64,
}

impl SpotMinuteArchive {
    /// Read an already decompressed, headerless millisecond archive. The
    /// expected SHA-256 covers the original CSV bytes, including line endings.
    pub fn open(
        reader: impl Read,
        expected_sha256: &str,
        start_ms: i64,
        rows: usize,
    ) -> Result<Self> {
        if start_ms < 0 || start_ms % MINUTE_MS != 0 || !(1..=MAX_ROWS).contains(&rows) {
            return Err(Error::Range);
        }
        let end_ms = start_ms
            .checked_add(rows as i64 * MINUTE_MS)
            .ok_or(Error::Range)?;
        OnlyTimestamp::from_unix_millis(end_ms.into())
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
        let snapshot = raw_sha256(&bytes);
        if snapshot != expected_sha256 {
            return Err(Error::Evidence);
        }
        let csv = String::from_utf8(bytes).map_err(|_| Error::Shape)?;
        let mut expected_open = start_ms;
        for line in csv.lines() {
            if expected_open == end_ms {
                return Err(Error::Range);
            }
            let row = Kline::parse(line)?;
            if row.open_ms != expected_open {
                return Err(Error::Order);
            }
            expected_open += MINUTE_MS;
            if row.close_ms != expected_open - 1 {
                return Err(Error::Range);
            }
        }
        if expected_open != end_ms {
            return Err(Error::Range);
        }
        Ok(Self {
            csv,
            snapshot,
            start_ms,
            end_ms,
        })
    }

    /// Normalize the nonempty minute-aligned half-open range of opening times
    /// with the supplied BTCUSDT Spot instrument specification.
    pub fn bars(
        &self,
        instrument: &OnlyInstrument,
        from_ms: i64,
        to_ms: i64,
    ) -> Result<SpotMinuteWindow> {
        if from_ms < self.start_ms
            || to_ms > self.end_ms
            || from_ms >= to_ms
            || from_ms % MINUTE_MS != 0
            || to_ms % MINUTE_MS != 0
        {
            return Err(Error::Range);
        }
        let spec = instrument.specification();
        if spec.instrument_id().to_string() != "BTCUSDT.BINANCE"
            || spec.raw_symbol().value() != "BTCUSDT"
            || spec
                .base_currency()
                .as_ref()
                .is_none_or(|currency| currency.code() != "BTC")
            || spec.quote_currency().code() != "USDT"
            || spec.settlement_currency().code() != "USDT"
        {
            return Err(Error::Shape);
        }
        let offset = ((from_ms - self.start_ms) / MINUTE_MS) as usize;
        let count = ((to_ms - from_ms) / MINUTE_MS) as usize;
        let bars = self
            .csv
            .lines()
            .skip(offset)
            .take(count)
            .map(|line| spot_normalize::rest_bar(&Kline::parse(line)?.as_rest_row(), instrument))
            .collect::<Result<Vec<_>>>()?;
        let id = raw_sha256(SOURCE.as_bytes());
        let binding = json!([
            DATA_VERSION,
            id,
            self.snapshot,
            from_ms,
            to_ms,
            spec.price_precision(),
            spec.quantity_precision()
        ]);
        Ok(SpotMinuteWindow {
            id,
            snapshot: self.snapshot.clone(),
            dataset_binding: raw_sha256(binding.to_string().as_bytes()),
            bars,
        })
    }
}

/// Immutable bounded window and the provenance required to assemble replay.
#[derive(Debug)]
pub struct SpotMinuteWindow {
    id: String,
    snapshot: String,
    dataset_binding: String,
    bars: Vec<OnlyBar>,
}

impl SpotMinuteWindow {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn snapshot(&self) -> &str {
        &self.snapshot
    }

    pub fn dataset_binding(&self) -> &str {
        &self.dataset_binding
    }

    pub fn data_version(&self) -> &str {
        DATA_VERSION
    }

    pub fn bars(&self) -> &[OnlyBar] {
        &self.bars
    }

    pub fn into_bars(self) -> Vec<OnlyBar> {
        self.bars
    }
}

struct Kline<'a> {
    fields: [&'a str; 12],
    open_ms: i64,
    close_ms: i64,
    trades: i64,
}

impl<'a> Kline<'a> {
    fn parse(line: &'a str) -> Result<Self> {
        let mut columns = line.split(',');
        let fields: [_; 12] = std::array::from_fn(|_| columns.next().unwrap_or_default());
        if columns.next().is_some() || fields.iter().any(|s| s.is_empty() || s.len() > 128) {
            return Err(Error::Shape);
        }
        for index in [1, 2, 3, 4, 5, 7, 9, 10, 11] {
            let (whole, fraction) = fields[index]
                .split_once('.')
                .map_or((fields[index], None), |(whole, fraction)| {
                    (whole, Some(fraction))
                });
            if !digits(whole) || fraction.is_some_and(|s| !digits(s)) {
                return Err(Error::Shape);
            }
        }
        let integer = |s: &str| {
            if !digits(s) {
                return Err(Error::Shape);
            }
            s.parse().map_err(|_| Error::Shape)
        };
        Ok(Self {
            fields,
            open_ms: integer(fields[0])?,
            close_ms: integer(fields[6])?,
            trades: integer(fields[8])?,
        })
    }

    fn as_rest_row(&self) -> Value {
        let f = &self.fields;
        json!([
            self.open_ms,
            f[1],
            f[2],
            f[3],
            f[4],
            f[5],
            self.close_ms,
            f[7],
            self.trades,
            f[9],
            f[10],
            f[11]
        ])
    }
}

fn digits(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;
    use onlyalpha_domain::base::OnlyDomainModel;

    const FIRST: &str = "0,10.00,12.00,9.00,11.00,2.50000,59999,27.5000000,3,1,11,0";
    const SECOND: &str = "60000,11.00,12.00,10.00,10.50,3.00000,119999,31.5000000,1,1,10,0";

    fn open(csv: &str, rows: usize) -> Result<SpotMinuteArchive> {
        SpotMinuteArchive::open(csv.as_bytes(), &raw_sha256(csv.as_bytes()), 0, rows)
    }

    #[test]
    fn validates_the_whole_archive_before_exposing_bars() {
        let csv = format!("{FIRST}\n{SECOND}\n");
        assert!(matches!(
            SpotMinuteArchive::open(csv.as_bytes(), &"0".repeat(64), 0, 2),
            Err(Error::Evidence)
        ));
        assert!(matches!(open(&csv, 1), Err(Error::Range)));
        assert!(matches!(open(&csv, 3), Err(Error::Range)));
        assert!(matches!(
            open(&format!("{FIRST}\n{FIRST}"), 2),
            Err(Error::Order)
        ));
        assert!(matches!(
            open(&csv.replace("119999", "120000"), 2),
            Err(Error::Range)
        ));
        assert!(matches!(
            open(&format!("{FIRST}\n{SECOND},0"), 2),
            Err(Error::Shape)
        ));
        let (short, _) = SECOND.rsplit_once(',').unwrap();
        assert!(matches!(
            open(&format!("{FIRST}\n{short}"), 2),
            Err(Error::Shape)
        ));
    }

    #[test]
    fn freezes_the_original_file_and_selected_window() {
        let mut raw = json!({"symbol":"BTCUSDT","baseAsset":"BTC","quoteAsset":"USDT","status":"TRADING","filters":[
            {"filterType":"PRICE_FILTER","tickSize":"0.01000000"},
            {"filterType":"LOT_SIZE","stepSize":"0.00001000","minQty":"0.00001000"}
        ]});
        let instrument = spot_normalize::instrument(&raw).unwrap();
        let csv = format!("{FIRST}\n{SECOND}\n");
        let archive = open(&csv, 2).unwrap();
        let first = archive.bars(&instrument, 0, 60_000).unwrap();
        let second = archive.bars(&instrument, 60_000, 120_000).unwrap();
        assert_eq!(second.bars().len(), 1);
        assert_eq!(
            second.bars()[0].to_record()["bar_start"],
            "1970-01-01T00:01:00Z"
        );
        assert_eq!(second.bars()[0].to_record()["close"]["value"], "10.5");
        assert_eq!(first.id(), second.id());
        assert_eq!(first.snapshot(), raw_sha256(csv.as_bytes()));
        assert_eq!(first.snapshot(), second.snapshot());
        assert_ne!(first.dataset_binding(), second.dataset_binding());
        let other_bytes = open(&csv.replace('\n', "\r\n"), 2).unwrap();
        assert_ne!(
            first.dataset_binding(),
            other_bytes
                .bars(&instrument, 0, 60_000)
                .unwrap()
                .dataset_binding()
        );
        assert!(archive.bars(&instrument, 1, 60_000).is_err());
        assert!(archive.bars(&instrument, 0, 180_000).is_err());
        raw["baseAsset"] = json!("ETH");
        let wrong_base = spot_normalize::instrument(&raw).unwrap();
        assert!(archive.bars(&wrong_base, 0, 60_000).is_err());
        raw["symbol"] = json!("ETHUSDT");
        let foreign = spot_normalize::instrument(&raw).unwrap();
        assert!(archive.bars(&foreign, 0, 60_000).is_err());
    }
}
