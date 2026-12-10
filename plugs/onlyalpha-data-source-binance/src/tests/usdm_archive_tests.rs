use super::*;
use crate::reference_capture::original_sha256;
use onlyalpha_domain::base::OnlyDomainModel;

const DAY: i64 = 1_788_220_800_000;
const MINUTE: i64 = 60_000;
const SIMULATED_DELAY: u64 = 1_000_000_000;
const HEADER: &str = "open_time,open,high,low,close,volume,close_time,quote_volume,count,taker_buy_volume,taker_buy_quote_volume,ignore";
const INSTRUMENT: &str =
    include_str!("../../../../test-data/crypto-backtest/usdm-instrument-v1.json");

fn instrument() -> OnlyInstrument {
    OnlyInstrument::from_record(&serde_json::from_str(INSTRUMENT).unwrap()).unwrap()
}

fn lines() -> Vec<String> {
    let mut lines = vec![HEADER.into()];
    for minute in 0..1440 {
        let open = DAY + minute * MINUTE;
        lines.push(format!(
            "{open},78633.31,78635.00,78614.70,78614.80,0,{},0,60,0,0,0",
            open + MINUTE - 1
        ));
    }
    lines
}

fn csv(lines: &[String]) -> String {
    format!("{}\n", lines.join("\n"))
}

fn open(csv: &str, kind: UsdmArchiveKind) -> Result<UsdmMinuteArchive> {
    let pin = original_sha256(csv.as_bytes());
    UsdmMinuteArchive::open(csv.as_bytes(), &pin, DAY, kind)
}

#[test]
fn contract_archive_preserves_the_opening_slot_and_exposes_only_closed_bars() {
    let archive = open(&csv(&lines()), UsdmArchiveKind::Contract).unwrap();
    let instrument = instrument();
    let bars = archive.bars(&instrument, DAY, DAY + MINUTE).unwrap();

    let [bar] = bars.as_slice() else {
        panic!("expected one minute")
    };
    let record = bar.to_record();
    assert_eq!(record["open"]["value"], "78633.31");
    assert_eq!(record["close"]["value"], "78614.8");
    assert_eq!(bar.bar_start().to_string(), "2026-09-01T00:00:00Z");
    assert_eq!(bar.bar_end().to_string(), "2026-09-01T00:01:00Z");
    assert_eq!(bar.ts_event(), bar.bar_end());
    assert_eq!(bar.ts_init(), bar.bar_end());
    assert!(archive.bars(&instrument, DAY, DAY).is_err());
    assert!(archive.bars(&instrument, DAY + 1, DAY + MINUTE).is_err());
    assert!(archive.bars(&instrument, DAY - MINUTE, DAY).is_err());
    assert!(archive.bars(&instrument, DAY, DAY + 1441 * MINUTE).is_err());
    assert!(
        archive
            .reference_rows(
                &instrument,
                DAY,
                DAY + MINUTE,
                "archive-v1",
                SIMULATED_DELAY
            )
            .is_err()
    );
}

#[test]
fn archive_requires_all_minutes_in_order_and_the_exact_header() {
    let original = lines();
    let mut hole = original.clone();
    hole.remove(50);
    let mut duplicate = original.clone();
    duplicate[50] = duplicate[49].clone();
    let mut reordered = original.clone();
    reordered.swap(50, 51);
    let mut wrong_header = original.clone();
    wrong_header[0] = HEADER.replace("open_time", "open_ms");
    let mut cross_day = original.clone();
    cross_day.push(original[1].clone());
    let mut invalid_price = original.clone();
    invalid_price[50] = invalid_price[50].replace("78614.80", "99999.99");
    let mut false_close = original;
    false_close[50] = false_close[50].replace(
        &(DAY + 50 * MINUTE - 1).to_string(),
        &(DAY + 50 * MINUTE).to_string(),
    );
    for invalid in [
        hole,
        duplicate,
        reordered,
        wrong_header,
        cross_day,
        invalid_price,
        false_close,
    ] {
        assert!(open(&csv(&invalid), UsdmArchiveKind::Mark).is_err());
    }
    assert!(open(&csv(&[HEADER.into()]), UsdmArchiveKind::Mark).is_err());
}

#[test]
fn independent_csv_pin_rejects_an_economically_revised_archive() {
    let original = csv(&lines());
    let pin = original_sha256(original.as_bytes());
    let revised = original.replacen("78614.80", "78614.90", 1);
    assert!(matches!(
        UsdmMinuteArchive::open(revised.as_bytes(), &pin, DAY, UsdmArchiveKind::Mark),
        Err(Error::Evidence)
    ));
    let instrument = instrument();
    let original = open(&original, UsdmArchiveKind::Mark).unwrap();
    let revised = open(&revised, UsdmArchiveKind::Mark).unwrap();
    let read = |archive: &UsdmMinuteArchive| {
        archive
            .reference_rows(
                &instrument,
                DAY,
                DAY + MINUTE,
                "archive-v1",
                SIMULATED_DELAY,
            )
            .unwrap()
    };
    assert_ne!(
        read(&original)[0]["facts"][0]["fact_id"],
        read(&revised)[0]["facts"][0]["fact_id"]
    );
}

#[test]
fn funding_replay_uses_one_source_and_keeps_the_mark_open_separate() {
    let csv = csv(&lines());
    let mark = open(&csv, UsdmArchiveKind::Mark).unwrap();
    let index = open(&csv, UsdmArchiveKind::Index).unwrap();
    let instrument = instrument();

    assert_eq!(
        mark.mark_open(&instrument, DAY).unwrap().to_string(),
        "78633.31"
    );
    assert!(index.mark_open(&instrument, DAY).is_err());
    for archive in [&mark, &index] {
        let legacy = archive
            .reference_rows(
                &instrument,
                DAY,
                DAY + MINUTE,
                "fixture-v1",
                SIMULATED_DELAY,
            )
            .unwrap();
        let simulated = archive
            .funding_sim_reference_rows(
                &instrument,
                DAY,
                DAY + MINUTE,
                "fixture-v1",
                SIMULATED_DELAY,
            )
            .unwrap();
        assert_eq!(legacy[0]["raw_sha256"], simulated[0]["raw_sha256"]);
        assert_ne!(
            legacy[0]["facts"][0]["fact_id"],
            simulated[0]["facts"][0]["fact_id"]
        );
        assert_eq!(
            simulated[0]["facts"][0]["source"],
            crate::usdm_funding_replay::SOURCE
        );
        assert_eq!(simulated[0]["facts"][0]["ts_init"], "2026-09-01T00:01:01Z");
        assert_eq!(simulated[0]["facts"][0]["data_version"], "fixture-v1");
    }
}

#[test]
fn archive_reference_facts_bind_the_original_row_kind_and_simulated_availability() {
    let source_lines = lines();
    let csv = csv(&source_lines);
    let mark = open(&csv, UsdmArchiveKind::Mark).unwrap();
    let index = open(&csv, UsdmArchiveKind::Index).unwrap();
    let instrument = instrument();
    let read = |archive: &UsdmMinuteArchive, delay| {
        archive
            .reference_rows(&instrument, DAY, DAY + MINUTE, "archive-v1", delay)
            .unwrap()
    };
    let marks = read(&mark, SIMULATED_DELAY);
    let indexes = read(&index, SIMULATED_DELAY);
    let late = read(&mark, 2 * SIMULATED_DELAY);
    let [row] = marks.as_slice() else {
        panic!("expected one minute")
    };
    let record = &row["facts"][0];
    let raw = &source_lines[1];

    assert_eq!(row["raw"], *raw);
    assert_eq!(row["raw_sha256"], original_sha256(raw.as_bytes()));
    assert_eq!(record["source_record_hash"], row["raw_sha256"]);
    assert_eq!(record["kind"], "MARK");
    assert_eq!(record["value"]["value"], "78614.80");
    assert_eq!(record["value"]["precision"], 2);
    assert_eq!(record["ts_event"], "2026-09-01T00:01:00Z");
    assert_eq!(record["ts_init"], "2026-09-01T00:01:01Z");
    assert_eq!(record["source"], "BINANCE_USDM_ARCHIVE_BACKTEST");
    assert_eq!(record["data_version"], "archive-v1");
    assert_eq!(indexes[0]["facts"][0]["kind"], "INDEX");
    assert_ne!(record["fact_id"], indexes[0]["facts"][0]["fact_id"]);
    assert_ne!(record["fact_id"], late[0]["facts"][0]["fact_id"]);
    assert_eq!(marks, read(&mark, SIMULATED_DELAY));
    assert!(mark.bars(&instrument, DAY, DAY + MINUTE).is_err());
    assert!(
        mark.reference_rows(&instrument, DAY, DAY + MINUTE, "archive-v1", 1)
            .is_err()
    );
}
