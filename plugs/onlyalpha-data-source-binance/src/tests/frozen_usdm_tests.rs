use super::*;
use onlyalpha_wasm_guest::frozen::{Session, sha256};

const START: i64 = 1_796_083_200_000;
const DAY: i64 = 86_400_000;
const ZIP: &[u8] = include_bytes!(
    "../../../../test-data/crypto-backtest/binance-2026-12-01/contract/official-zip.body"
);
const CHECK: &[u8] = include_bytes!(
    "../../../../test-data/crypto-backtest/binance-2026-12-01/contract/official-checksum.body"
);
const MODEL: &[u8] =
    include_bytes!("../../../../test-data/crypto-backtest/usdm-instrument-v1.json");

fn request() -> Request {
    Request {
        instrument: "BTCUSDT-PERP.BINANCE".into(),
        minutes: 1,
        start_ms: START,
        end_ms: START + DAY,
    }
}

fn config() -> Value {
    let catalog = parse_record(
        include_bytes!(
            "../../../../test-data/crypto-backtest/usdm-official-day-sources-2026-12-01.json"
        ),
        8192,
    )
    .unwrap();
    let pins = &catalog["archives"]["contract"];
    json!({"schema_version":3,"environment":"GLOBAL","timeout_ns":1_000_000_000,
         "objects":{"archive":pins["zip_sha256"],"checksum":pins["checksum_sha256"],"instrument":sha256(MODEL)},
         "zip_uri":pins["zip_uri"],"day_start_ms":START,"member_sha256":pins["csv_sha256"]})
}

fn begin(config: &Value, q: Request, zip: &[u8]) -> Result<Session<Reader>> {
    begin_with_model(config, q, zip, MODEL)
}

fn begin_with_model(
    config: &Value,
    q: Request,
    zip: &[u8],
    model: &[u8],
) -> Result<Session<Reader>> {
    let (mut session, _) = Session::<Reader>::create(&config.to_string())?;
    let objects = [("archive", zip), ("checksum", CHECK), ("instrument", model)]
        .map(|(key, b)| (key.to_owned(), sha256(b), b.to_vec()))
        .to_vec();
    session.begin(q, "b".repeat(64), objects)?;
    Ok(session)
}

#[test]
fn perpetual_day_rejects_cross_market_and_unbound_objects() {
    let mut wrong = config();
    wrong["zip_uri"] = json!(
        wrong["zip_uri"]
            .as_str()
            .unwrap()
            .replace("/klines/", "/markPriceKlines/")
    );
    assert!(Reader::profile(&wrong).is_err());
    let mut spot = request();
    spot.instrument = "BTCUSDT.BINANCE".into();
    assert!(begin(&config(), spot, ZIP).is_err());
    let mut shifted = request();
    shifted.start_ms += 60_000;
    assert!(begin(&config(), shifted, ZIP).is_err());
    let mut wrong = config();
    wrong["member_sha256"] = json!("a".repeat(64));
    assert!(begin(&wrong, request(), ZIP).is_err());
    let mut wrong = config();
    let mut instrument = parse_record(MODEL, 65536).unwrap();
    instrument["instrument_id"]["symbol"]["value"] = json!("ETHUSDT-PERP");
    instrument["raw_symbol"]["value"] = json!("ETHUSDT");
    let body = instrument.to_string();
    wrong["objects"]["instrument"] = json!(sha256(body.as_bytes()));
    assert!(begin_with_model(&wrong, request(), ZIP, body.as_bytes()).is_err());
    let mut instrument = parse_record(MODEL, 65536).unwrap();
    instrument["margin_currency"]["code"] = json!("USDC");
    let body = instrument.to_string();
    wrong["objects"]["instrument"] = json!(sha256(body.as_bytes()));
    assert!(begin_with_model(&wrong, request(), ZIP, body.as_bytes()).is_err());
    let mut corrupted = ZIP.to_vec();
    corrupted[86] ^= 1;
    assert!(begin(&config(), request(), &corrupted).is_err());
}

#[test]
fn perpetual_day_reads_only_contract_bars_in_order() {
    let profile = Reader::profile(&config()).unwrap();
    assert_eq!(profile["frozen_scope"]["market"], "USDM");
    let mut session = begin(&config(), request(), ZIP).unwrap();
    let key = "b".repeat(64);
    assert!(session.page(&key, 1, 8).is_err());
    let mut seen = std::collections::BTreeSet::new();
    let mut raw = include_str!(
        "../../../../test-data/crypto-backtest/binance-2026-12-01/contract/original.csv"
    )
    .lines()
    .skip(1);
    for page in 0..180 {
        let (rows, done) = session.page(&key, page, 8).unwrap();
        assert_eq!(done, page == 179);
        for (id, body) in rows {
            assert!(seen.insert(id));
            let bar = OnlyBar::from_record(&parse_record(body.as_bytes(), 8192).unwrap()).unwrap();
            let row = raw.next().unwrap().split(',').collect::<Vec<_>>();
            let open = row[0].parse::<i64>().unwrap();
            assert_eq!(
                OnlyTimestamp::from_datetime(*bar.bar_start()),
                OnlyTimestamp::from_unix_millis(open.into())
            );
            assert_eq!(
                OnlyTimestamp::from_datetime(*bar.ts_event()),
                OnlyTimestamp::from_unix_millis((open + 60_000).into())
            );
            assert_eq!(bar.ts_event(), bar.ts_init());
            assert_eq!(bar.instrument_id().to_string(), "BTCUSDT-PERP.BINANCE");
            assert_eq!(bar.close().value(), &row[4].parse().unwrap());
        }
    }
    assert_eq!(seen.len(), 1440);
    assert!(raw.next().is_none());
    assert!(session.page(&key, 180, 8).is_err());
}
