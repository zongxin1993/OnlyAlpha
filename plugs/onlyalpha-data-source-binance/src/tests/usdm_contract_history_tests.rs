use super::*;
use onlyalpha_domain::base::OnlyDomainModel;
use serde_json::Value;

const MANIFEST: &str =
    include_str!("../../../../test-data/crypto-backtest/usdm-contract-capture-v1.json");
const RAW: &[u8] =
    include_bytes!("../../../../test-data/crypto-backtest/usdm-contract-klines-v1.json");
const BARS: &str = include_str!("../../../../test-data/crypto-backtest/usdm-contract-bars-v1.json");
const INSTRUMENT: &str =
    include_str!("../../../../test-data/crypto-backtest/usdm-instrument-v1.json");

fn capture(manifest: &Value) -> FrozenContractCapture<'_> {
    FrozenContractCapture {
        provider: manifest["provider"].as_str().unwrap(),
        product: manifest["product"].as_str().unwrap(),
        endpoint: manifest["endpoint"].as_str().unwrap(),
        price_family: manifest["price_family"].as_str().unwrap(),
        symbol: manifest["symbol"].as_str().unwrap(),
        interval_minutes: manifest["interval_minutes"]
            .as_u64()
            .unwrap()
            .try_into()
            .unwrap(),
        data_version: manifest["data_version"].as_str().unwrap(),
        start_ms: manifest["start_ms"].as_i64().unwrap(),
        end_ms: manifest["end_ms"].as_i64().unwrap(),
        captured_at_ms: manifest["captured_at_ms"].as_i64().unwrap(),
        raw_sha256: manifest["raw_sha256"].as_str().unwrap(),
        raw: RAW,
    }
}

fn instrument() -> OnlyInstrument {
    OnlyInstrument::from_record(&serde_json::from_str(INSTRUMENT).unwrap()).unwrap()
}

#[test]
fn frozen_contract_history_replays_six_closed_bars_from_the_requested_grid() {
    let manifest: Value = serde_json::from_str(MANIFEST).unwrap();
    let capture = capture(&manifest);
    let instrument = instrument();
    let expected = manifest["fingerprint"].as_str().unwrap();
    let bars = replay_bars(&capture, expected, &instrument).unwrap();

    let expected_bars: Vec<Value> = serde_json::from_str(BARS).unwrap();
    assert_eq!(
        bars.iter()
            .map(OnlyDomainModel::to_record)
            .collect::<Vec<_>>(),
        expected_bars
    );
    assert_eq!(bars.len(), 6);
    assert_eq!(
        [0, 3, 5].map(|i| bars[i].bar_start().to_string()),
        [
            "2026-09-01T07:57:00Z",
            "2026-09-01T08:00:00Z",
            "2026-09-01T08:02:00Z"
        ]
    );
    assert_eq!(bars[5].bar_end().to_string(), "2026-09-01T08:03:00Z");
    assert!(bars.iter().all(|bar| {
        *bar.is_closed() && bar.bar_end() == bar.ts_event() && bar.ts_event() == bar.ts_init()
    }));
    assert_eq!(replay_bars(&capture, expected, &instrument).unwrap(), bars);
}

#[test]
fn capture_with_any_hole_duplicate_or_reordered_row_is_not_complete() {
    let manifest: Value = serde_json::from_str(MANIFEST).unwrap();
    let frozen = capture(&manifest);
    let instrument = instrument();
    let raw: Vec<Value> = serde_json::from_slice(RAW).unwrap();
    let mut missing_middle = raw.clone();
    missing_middle.remove(2);
    let mut duplicate = raw.clone();
    duplicate[3] = duplicate[2].clone();
    let mut reordered = raw.clone();
    reordered.swap(2, 3);
    let mut early_close = raw.clone();
    early_close[2][6] = json!(raw[2][0].as_i64().unwrap() + 10);

    for (rows, error) in [
        (missing_middle.as_slice(), Error::Range),
        (&raw[..raw.len() - 1], Error::Range),
        (&raw[..1], Error::Range),
        (&raw[..0], Error::Range),
        (duplicate.as_slice(), Error::Order),
        (reordered.as_slice(), Error::Order),
        (early_close.as_slice(), Error::Range),
    ] {
        // The candidate has a valid bound identity. Its time grid is still incomplete or invalid.
        let bytes = serde_json::to_vec(rows).unwrap();
        let sha = original_sha256(&bytes);
        let candidate = FrozenContractCapture {
            raw: &bytes,
            raw_sha256: &sha,
            ..frozen
        };
        assert_eq!(
            replay_bars(&candidate, &candidate.fingerprint(), &instrument),
            Err(error)
        );
    }
}

#[test]
fn runtime_capture_requires_original_bytes_and_the_bound_contract_scope() {
    let manifest: Value = serde_json::from_str(MANIFEST).unwrap();
    let frozen = capture(&manifest);
    let expected = manifest["fingerprint"].as_str().unwrap();
    let instrument = instrument();
    let mut changed = RAW.to_vec();
    changed.push(b' ');
    let changed_sha = original_sha256(&changed);
    for raw_sha256 in [frozen.raw_sha256, &changed_sha] {
        let candidate = FrozenContractCapture {
            raw: &changed,
            raw_sha256,
            ..frozen
        };
        assert_eq!(
            replay_bars(&candidate, expected, &instrument),
            Err(Error::Evidence)
        );
    }
    for candidate in [
        FrozenContractCapture {
            symbol: "ETHUSDT",
            ..frozen
        },
        FrozenContractCapture {
            interval_minutes: 5,
            ..frozen
        },
        FrozenContractCapture {
            endpoint: "/fapi/v1/markPriceKlines",
            price_family: "MARK",
            ..frozen
        },
        FrozenContractCapture {
            endpoint: "/fapi/v1/indexPriceKlines",
            price_family: "INDEX",
            ..frozen
        },
    ] {
        // These candidates carry the same numerical rows and a matching digest.
        assert_eq!(
            replay_bars(&candidate, &candidate.fingerprint(), &instrument),
            Err(Error::Evidence)
        );
    }
    let different_version = FrozenContractCapture {
        data_version: "other-version",
        ..frozen
    };
    assert_eq!(
        replay_bars(&different_version, expected, &instrument),
        Err(Error::Evidence)
    );
    let before_close = FrozenContractCapture {
        captured_at_ms: frozen.end_ms - 1,
        ..frozen
    };
    assert_eq!(
        replay_bars(&before_close, &before_close.fingerprint(), &instrument),
        Err(Error::Range)
    );
}
