//! Offline BTCUSDT Spot one-minute archive. The caller supplies the trusted
//! content digest and full-file range from the archive manifest.
use crate::{
    spot_normalize,
    wire::{Error, MINUTE_MS, Result},
};
use onlyalpha_domain::{instrument::OnlyInstrument, market::OnlyBar, time::OnlyTimestamp};
use onlyalpha_market_crypto::reference::raw_sha256;
use serde_json::{Value, json};
use std::io::Read;

const MAX_BYTES: u64 = 16 * 1024 * 1024;
const MAX_ROWS: usize = 31 * 24 * 60;
const SOURCE: &str = "BINANCE_SPOT_BTCUSDT_KLINE_1M_PUBLIC_ARCHIVE";
const DATA_VERSION: &str = "BINANCE_SPOT_BTCUSDT_KLINE_1M_CSV@1";
const MICROSECOND_DATA_VERSION: &str = "BINANCE_SPOT_BTCUSDT_KLINE_1M_CSV@2";

/// Digests pinned by the owner of the captured Binance download.
pub struct OfficialSpotDayPins<'a> {
    pub archive_sha256: &'a str,
    pub checksum_sha256: &'a str,
    pub member_sha256: &'a str,
}

/// Validated original CSV for one Binance Spot archive file.
pub struct SpotMinuteArchive {
    csv: String,
    snapshot: String,
    start_ms: i64,
    end_ms: i64,
    units_per_ms: i64,
}

impl SpotMinuteArchive {
    /// Stable source and schema identities for the official microsecond archive.
    pub fn official_day_source() -> (String, &'static str) {
        (raw_sha256(SOURCE.as_bytes()), MICROSECOND_DATA_VERSION)
    }

    /// Verify a retained Binance BTCUSDT Spot daily ZIP and its official checksum
    /// before exposing any normalized observations. The whole UTC day is checked.
    pub fn open_official_day(
        archive: &[u8],
        checksum: &[u8],
        pins: &OfficialSpotDayPins<'_>,
        start_ms: i64,
    ) -> Result<Self> {
        const DAY_MS: i64 = 24 * 60 * MINUTE_MS;
        const ROWS: usize = 24 * 60;
        if start_ms < 0 || start_ms % DAY_MS != 0 {
            return Err(Error::Range);
        }
        if archive.len() as u64 > MAX_BYTES || checksum.len() > 4096 {
            return Err(Error::TooLarge);
        }
        if raw_sha256(archive) != pins.archive_sha256
            || raw_sha256(checksum) != pins.checksum_sha256
        {
            return Err(Error::Evidence);
        }
        let day = OnlyTimestamp::from_unix_millis(start_ms.into())
            .to_datetime_exact()
            .map_err(|_| Error::Range)?
            .to_string();
        let (date, _) = day.split_once('T').ok_or(Error::Range)?;
        let name = format!("BTCUSDT-1m-{date}");
        let zip = format!("{name}.zip");
        let mut fields = std::str::from_utf8(checksum)
            .map_err(|_| Error::Evidence)?
            .split_ascii_whitespace();
        if fields.next() != Some(pins.archive_sha256)
            || fields.next() != Some(zip.as_str())
            || fields.next().is_some()
        {
            return Err(Error::Evidence);
        }
        let member = format!("{name}.csv");
        let csv =
            crate::official_zip::csv_member(archive, member.as_bytes(), MAX_BYTES as usize, false)?;
        Self::open_microseconds(csv.as_slice(), pins.member_sha256, start_ms, ROWS)
    }

    /// Read an already decompressed, headerless millisecond archive. The
    /// expected SHA-256 covers the original CSV bytes, including line endings.
    pub fn open(
        reader: impl Read,
        expected_sha256: &str,
        start_ms: i64,
        rows: usize,
    ) -> Result<Self> {
        Self::open_with_units(reader, expected_sha256, start_ms, rows, 1)
    }

    /// 读取原始时间字段使用微秒的档案。窗口参数仍为 Unix 毫秒。
    pub fn open_microseconds(
        reader: impl Read,
        expected_sha256: &str,
        start_ms: i64,
        rows: usize,
    ) -> Result<Self> {
        Self::open_with_units(reader, expected_sha256, start_ms, rows, 1_000)
    }

    fn open_with_units(
        reader: impl Read,
        expected_sha256: &str,
        start_ms: i64,
        rows: usize,
        units_per_ms: i64,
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
        let minute = MINUTE_MS * units_per_ms;
        let mut expected_open = start_ms.checked_mul(units_per_ms).ok_or(Error::Range)?;
        let end = end_ms.checked_mul(units_per_ms).ok_or(Error::Range)?;
        for line in csv.lines() {
            if expected_open == end {
                return Err(Error::Range);
            }
            let row = Kline::parse(line)?;
            if row.open != expected_open {
                return Err(Error::Order);
            }
            expected_open += minute;
            if row.close != expected_open - 1 {
                return Err(Error::Range);
            }
        }
        if expected_open != end {
            return Err(Error::Range);
        }
        Ok(Self {
            csv,
            snapshot,
            start_ms,
            end_ms,
            units_per_ms,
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
            .map(|line| {
                let normalized = Kline::parse(line)?.as_rest_row(self.units_per_ms);
                spot_normalize::rest_bar(&normalized, instrument)
            })
            .collect::<Result<Vec<_>>>()?;
        let id = raw_sha256(SOURCE.as_bytes());
        let data_version = if self.units_per_ms == 1 {
            DATA_VERSION
        } else {
            MICROSECOND_DATA_VERSION
        };
        let binding = json!([
            data_version,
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
            data_version,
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
    data_version: &'static str,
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

    pub fn data_version(&self) -> &'static str {
        self.data_version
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
    open: i64,
    close: i64,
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
            open: integer(fields[0])?,
            close: integer(fields[6])?,
            trades: integer(fields[8])?,
        })
    }

    fn as_rest_row(&self, units_per_ms: i64) -> Value {
        let f = &self.fields;
        json!([
            self.open / units_per_ms,
            f[1],
            f[2],
            f[3],
            f[4],
            f[5],
            self.close / units_per_ms,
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
    fn validates_microsecond_boundaries_before_normalizing_to_milliseconds() {
        let first = FIRST.replace("59999", "59999999");
        let second = SECOND
            .replacen("60000", "60000000", 1)
            .replacen("119999", "119999999", 1);
        let microsecond_csv = format!("{first}\n{second}\n");
        let open_micros = |raw: &str| {
            SpotMinuteArchive::open_microseconds(raw.as_bytes(), &raw_sha256(raw.as_bytes()), 0, 2)
        };
        let microsecond_archive = open_micros(&microsecond_csv).unwrap();
        for bad_close in ["59999998", "60000000", "59999"] {
            assert!(matches!(
                open_micros(&microsecond_csv.replace("59999999", bad_close)),
                Err(Error::Range)
            ));
        }
        assert!(matches!(open(&microsecond_csv, 2), Err(Error::Range)));

        let instrument = spot_normalize::instrument(&json!({
            "symbol":"BTCUSDT","baseAsset":"BTC","quoteAsset":"USDT","status":"TRADING","filters":[
                {"filterType":"PRICE_FILTER","tickSize":"0.01000000"},
                {"filterType":"LOT_SIZE","stepSize":"0.00001000","minQty":"0.00001000"}
            ]
        }))
        .unwrap();
        let micros = microsecond_archive
            .bars(&instrument, MINUTE_MS, 2 * MINUTE_MS)
            .unwrap();
        let millis = open(&format!("{FIRST}\n{SECOND}\n"), 2)
            .unwrap()
            .bars(&instrument, MINUTE_MS, 2 * MINUTE_MS)
            .unwrap();
        assert_eq!(micros.bars()[0].to_record(), millis.bars()[0].to_record());
        assert_eq!(micros.snapshot(), raw_sha256(microsecond_csv.as_bytes()));
        assert_ne!(micros.dataset_binding(), millis.dataset_binding());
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
