use std::{
    env, fs,
    fs::File,
    io::{Read, Seek},
    path::PathBuf,
};

use onlyalpha_calculation::factor_expr::TargetExpr;
use onlyalpha_data_source_binance::{
    reference_capture::{original_sha256, read_json},
    spot_archive::{OfficialSpotDayPins, SpotMinuteArchive},
    usdm_archive::{OfficialUsdmDayPins, UsdmArchiveKind, UsdmMinuteArchive},
    usdm_facts::{Context, funding_boundary},
    usdm_funding_replay::{OfficialFundingHistory, SOURCE},
    wire::{self, Error},
};
use onlyalpha_domain::{
    funding::{FundingReplay, FundingTiming},
    market_source::OnlyMarketSourceCut,
    numeric::OnlyDecimal,
    time::OnlyTimestamp,
};
use onlyalpha_runtime::{
    NamedFactorExpr, OnlyAlphaRuntime,
    research::{ResearchPanel, ResearchPlan},
    trading::callback::FrozenFactor,
};
use serde_json::{Value, json};

// 同一原件由功能入口用标准库独立复核。实际测试程序只需要已认证的 ZIP 和 CSV。
#[path = "../src/official_zip.rs"]
mod official_zip;

#[path = "support/backtest_funding_goldens.rs"]
mod goldens;
#[path = "../../../examples/strategy/minute_round_trip.rs"]
mod minute_round_trip;
#[path = "support/backtest_minute_spot.rs"]
mod minute_spot;
#[path = "support/backtest_minute_usdm.rs"]
mod minute_usdm;

const DAY_EVIDENCE_DIR: &str = "ONLYALPHA_BACKTEST_DAY_EVIDENCE_DIR";
const INSTRUMENT: &str = "BTCUSDT-PERP.BINANCE";
const OFFICIAL_FUNDING: &[u8] = include_bytes!("fixtures/binance-btcusdt-funding-2026-12-01.json");
const OFFICIAL_FUNDING_SHA: &str =
    "480fb0679d7953eba1593cc3368e7e4d945072ed5ef03eaef431f2b42db7eed5";
const ARCHIVE_SOURCE_PINS: &[u8] =
    include_bytes!("../../../test-data/crypto-backtest/usdm-official-day-sources-2026-12-01.json");
const ARCHIVE_PINS_SHA: &str = "9573ac6768bd7b737a3023bb5d424348544a7431b72a5c6bc13f55519df2f7ce";
const DAY_START_MS: i64 = 1_796_083_200_000;
const DAY_END_MS: i64 = 1_796_169_600_000;

fn close_factor() -> FrozenFactor {
    let expression = NamedFactorExpr::compile("close", "$close").unwrap();
    let revision = onlyalpha_broker::digest(&json!([
        "BINANCE_OFFICIAL_MINUTE_MODEL_V1",
        "close",
        expression.expr().fingerprint(),
    ]));
    FrozenFactor {
        revision,
        expression,
    }
}

fn assert_research_close(panel: &ResearchPanel, observed: &[(OnlyTimestamp, OnlyDecimal)]) {
    let close = close_factor();
    let plan = ResearchPlan::new(
        vec![("close".into(), close.expression.expr().clone())],
        vec![("close_label".into(), TargetExpr::compile("$close").unwrap())],
        2,
    )
    .unwrap();
    let report = OnlyAlphaRuntime::new()
        .unwrap()
        .run_research(panel, &plan)
        .unwrap();
    let [factor] = report.factors() else {
        panic!("预期一条冻结因子");
    };
    let [values] = factor.values.as_slice() else {
        panic!("预期单标的的向量因子");
    };
    assert_eq!(factor.fingerprint, close.expression.expr().fingerprint());
    assert_eq!(report.timestamps().len(), 1_440);
    assert_eq!(values.len(), 1_440);
    assert_eq!(observed.len(), 1_440);
    for ((at, value), (observed_at, actual)) in report.timestamps().iter().zip(values).zip(observed)
    {
        assert_eq!(at, observed_at);
        let value = value
            .as_ref()
            .unwrap()
            .to_string()
            .parse::<OnlyDecimal>()
            .unwrap();
        assert_eq!(&value, actual, "向量与事件因子值不同。{at:?}");
    }
}

fn retained_path(directory: &str, name: &str) -> PathBuf {
    let root = env::var_os(DAY_EVIDENCE_DIR)
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../test-data/crypto-backtest/binance-2026-12-01")
        });
    root.join(directory).join(name)
}

fn retained_input(directory: &str, name: &str) -> Vec<u8> {
    let file = retained_path(directory, name);
    fs::read(&file).unwrap_or_else(|error| panic!("读取 {} 失败。{error}", file.display()))
}

fn read_zip(file: &mut File) -> Vec<u8> {
    const ZIP_LIMIT: u64 = 16 * 1024 * 1024;
    file.rewind().unwrap();
    let mut bytes = Vec::new();
    file.take(ZIP_LIMIT + 1).read_to_end(&mut bytes).unwrap();
    assert!(
        bytes.len() as u64 <= ZIP_LIMIT,
        "官方分钟 ZIP 超出离线体积限制"
    );
    bytes
}

fn verify_archive_receipt(directory: &str, file: &str, uri: &str, pin: &str, body: &[u8]) {
    let original = retained_input(directory, &format!("{file}.capture.json"));
    assert_eq!(original_sha256(&original), pin);
    let receipt = read_json(&original).unwrap();
    assert_eq!(receipt["uri"], uri);
    assert_eq!(receipt["http_status"], "200");
    assert_eq!(receipt["curl_exit_code"], 0);
    assert_eq!(receipt["ssl_verify_result"], 0);
    assert_eq!(receipt["body_file"], format!("{file}.body"));
    assert_eq!(receipt["received_body_bytes"], body.len());
    assert_eq!(receipt["received_body_sha256"], original_sha256(body));
    let headers = retained_input(directory, &format!("{file}.headers"));
    assert_eq!(receipt["headers_sha256"], original_sha256(&headers));
}

fn funding_page(name: &str, start: i64, end: i64, limit: i32, receipt_pin: &str) -> Vec<u8> {
    let body = retained_input("funding", &format!("{name}.body"));
    let raw_receipt = retained_input("funding", &format!("{name}.json"));
    assert_eq!(original_sha256(&raw_receipt), receipt_pin);
    let receipt = read_json(&raw_receipt).unwrap();
    let uri = format!(
        "https://www.binance.com/fapi/v1/fundingRate?symbol=BTCUSDT&startTime={start}&endTime={end}&limit={limit}"
    );
    assert_eq!(receipt["url"], uri);
    assert_eq!(receipt["method"], "GET");
    assert_eq!(receipt["curl_exit"], 0);
    assert_eq!(receipt["ssl_verify_result"], 0);
    assert_eq!(receipt["status"], format!("200 {}", body.len()));
    let headers = retained_input("funding", &format!("{name}.headers"));
    assert_eq!(receipt["headers_sha256"], original_sha256(&headers));
    assert_eq!(receipt["body_sha256"], original_sha256(&body));
    body
}

fn retained_official_funding() -> Vec<u8> {
    let body = funding_page(
        "www-funding-rate",
        1_796_054_340_000,
        1_796_169_660_000,
        1000,
        "b228c8166c438713b740768ebb4e0dafd92e6deb3eab978c25710429363aea4d",
    );
    assert_eq!(body, OFFICIAL_FUNDING);
    body
}

fn verify_official_funding_pagination() {
    let range = read_json(&retained_official_funding()).unwrap();
    let mut observed = Vec::new();
    for (name, start, count, receipt_pin) in [
        (
            "funding-paged-1",
            1_796_054_340_000,
            2,
            "19b78529865a9578917a49f2ab0b893edbefb593bf8054a9b0447ae2ad07ef5c",
        ),
        (
            "funding-paged-2",
            1_796_083_200_001,
            2,
            "24a9a712939d8d13d077e78438732f05b0c30920b743ef76f87db843e45f2163",
        ),
        (
            "funding-paged-3",
            1_796_140_800_008,
            1,
            "ef678a13ce3f37220c614525d2f343088d82b20db7c4ecf9c6a326e8cf08ae6c",
        ),
        (
            "funding-after-right",
            1_796_169_600_001,
            0,
            "65b97b7ea43e194de8d96c7ca770b815cdcd432ae30599bf203fbe0cb3e4f60a",
        ),
    ] {
        if let Some(last) = observed.last() {
            let last: &Value = last;
            assert_eq!(last["fundingTime"].as_i64().unwrap() + 1, start);
        }
        let page = funding_page(name, start, 1_796_169_660_000, 2, receipt_pin);
        let rows = read_json(&page).unwrap();
        let rows = rows.as_array().unwrap();
        assert_eq!(rows.len(), count);
        observed.extend_from_slice(rows);
    }
    assert_eq!(Value::Array(observed), range);
    let exact = funding_page(
        "funding-exact-slot",
        1_796_140_800_007,
        1_796_140_800_007,
        2,
        "305aa9c6048c9b464c15abd3476d195b8cd4e90cf6859db81cef759038c0122d",
    );
    assert_eq!(read_json(&exact).unwrap(), json!([range[3]]));
}

#[test]
fn official_funding_history_preserves_exact_times_and_neighboring_settlements() {
    // Binance public GET /fapi/v1/fundingRate on www.binance.com. The query
    // included both adjacent slots, from 2026-11-30 15:59 to 2026-12-02 00:01 UTC.
    let original = OFFICIAL_FUNDING;
    assert_eq!(original_sha256(original), OFFICIAL_FUNDING_SHA);
    let response = read_json(original).unwrap();
    let rows = response.as_array().unwrap();
    let expected = [
        (1_796_054_400_000_i64, "0.00003966", "58880.04483333"),
        (1_796_083_200_000, "0.00009087", "59586.80000000"),
        (1_796_112_000_000, "0.00009480", "60669.90000000"),
        (1_796_140_800_007, "0.00008935", "60998.32397826"),
        (1_796_169_600_000, "0.00002097", "59673.00000000"),
    ];
    assert_eq!(rows.len(), expected.len());
    let instrument = INSTRUMENT.parse().unwrap();
    let received_at = "2026-12-09T13:04:37.618203Z".parse().unwrap();
    for (sequence, (row, (millis, rate, price))) in rows.iter().zip(expected).enumerate() {
        assert_eq!(row["fundingTime"], millis);
        assert_eq!(row["rateType"], "Regular");
        let context = Context {
            instrument_id: &instrument,
            data_version: "binance-public-funding-2026-12-01",
            source_sequence: sequence as i64,
            received_at,
        };
        let (mark, funding) = funding_boundary(row, &context).unwrap();
        assert_eq!(
            OnlyTimestamp::from_datetime(*funding.funding_time()),
            OnlyTimestamp::from_unix_millis(millis.into())
        );
        assert_eq!(mark.ts_event(), funding.funding_time());
        assert_eq!(mark.source_record_hash(), funding.source_record_hash());
        assert_eq!(funding.rate(), &rate.parse().unwrap());
        assert_eq!(mark.value().value(), &price.parse().unwrap());
    }
}

#[test]
fn retained_archive_bytes_cover_the_four_official_minute_series() {
    assert_eq!(original_sha256(ARCHIVE_SOURCE_PINS), ARCHIVE_PINS_SHA);
    let pins = read_json(ARCHIVE_SOURCE_PINS).unwrap();
    for directory in ["spot", "contract", "mark", "index"] {
        let mut zip_file = File::open(retained_path(directory, "official-zip.body")).unwrap();
        let zip = read_zip(&mut zip_file);
        let checksum = retained_input(directory, "official-checksum.body");
        let pinned = &pins["archives"][directory];
        assert_eq!(
            original_sha256(&zip),
            pinned["zip_sha256"],
            "{directory} ZIP"
        );
        assert_eq!(
            original_sha256(&checksum),
            pinned["checksum_sha256"],
            "{directory} checksum"
        );
        let mut fields = std::str::from_utf8(&checksum).unwrap().split_whitespace();
        assert_eq!(fields.next(), pinned["zip_sha256"].as_str());
        assert_eq!(fields.next(), pins["zip_file"].as_str());
        assert_eq!(fields.next(), None);
        let uri = pinned["zip_uri"].as_str().unwrap();
        verify_archive_receipt(
            directory,
            "official-zip",
            uri,
            pinned["zip_receipt_sha256"].as_str().unwrap(),
            &zip,
        );
        verify_archive_receipt(
            directory,
            "official-checksum",
            &format!("{uri}.CHECKSUM"),
            pinned["checksum_receipt_sha256"].as_str().unwrap(),
            &checksum,
        );
        let expected_member = pins["csv_member"].as_str().unwrap();
        let unix = directory != "spot";
        let extract = |bytes: &[u8], metadata| {
            official_zip::csv_member(
                bytes,
                expected_member.as_bytes(),
                16 * 1024 * 1024,
                metadata,
            )
        };
        let extracted =
            extract(&zip, unix).expect("固定归档必须且只能包含所选 CSV，长度和 CRC 均须匹配");
        assert!(extract(&zip, !unix).is_err());
        if unix {
            let local = 30 + expected_member.len();
            let central = zip.len() - 22 - 24;
            for offset in [28, local, local + 5, local + 13, central + 2, central + 19] {
                let mut damaged = zip.clone();
                damaged[offset] ^= 1;
                assert!(extract(&damaged, true).is_err());
            }
        }
        assert_eq!(original_sha256(&extracted), pinned["csv_sha256"]);
        assert!(
            extracted == retained_input(directory, "original.csv"),
            "{directory} 回放 CSV 与 ZIP 成员不一致"
        );
        assert!(
            zip == read_zip(&mut zip_file),
            "{directory} ZIP 在验证期间发生变化"
        );
    }
    let mut zip = retained_input("spot", "official-zip.body");
    let checksum = retained_input("spot", "official-checksum.body");
    let spot = &pins["archives"]["spot"];
    let spot_pins = OfficialSpotDayPins {
        archive_sha256: spot["zip_sha256"].as_str().unwrap(),
        checksum_sha256: spot["checksum_sha256"].as_str().unwrap(),
        member_sha256: spot["csv_sha256"].as_str().unwrap(),
    };
    SpotMinuteArchive::open_official_day(&zip, &checksum, &spot_pins, DAY_START_MS)
        .expect("通过正式插件入口验证现货 ZIP 原件及完整 UTC 日分钟槽");
    zip[100] ^= 1;
    assert_eq!(
        SpotMinuteArchive::open_official_day(&zip, &checksum, &spot_pins, DAY_START_MS).err(),
        Some(Error::Evidence),
    );

    const MARK_DIGEST: &str = "eff6e9110d36016800c32375181ad6f31582d6e66eeff32aa72b39a28dc827c2";
    for (directory, kind, digest) in [
        (
            "contract",
            UsdmArchiveKind::Contract,
            "2e8df214cdf2dfaa0e62a64275f4823f730ae82f68984e0f1ec5c0f9c2bd174d",
        ),
        ("mark", UsdmArchiveKind::Mark, MARK_DIGEST),
        (
            "index",
            UsdmArchiveKind::Index,
            "bd4060926dfed98c7d947dee4839371b81f566752b7cdea047c7f4f14f976d86",
        ),
    ] {
        let original = retained_input(directory, "original.csv");
        let p = &pins["archives"][directory];
        let archive = retained_input(directory, "official-zip.body");
        let checksum = retained_input(directory, "official-checksum.body");
        let proof = OfficialUsdmDayPins {
            zip_uri: p["zip_uri"].as_str().unwrap(),
            archive_sha256: p["zip_sha256"].as_str().unwrap(),
            checksum_sha256: p["checksum_sha256"].as_str().unwrap(),
            member_sha256: digest,
        };
        let open = |role| {
            UsdmMinuteArchive::open_official_day(&archive, &checksum, &proof, DAY_START_MS, role)
        };
        open(kind).unwrap();
        for other in [
            UsdmArchiveKind::Contract,
            UsdmArchiveKind::Mark,
            UsdmArchiveKind::Index,
        ] {
            if other != kind {
                assert!(matches!(open(other), Err(Error::Evidence)));
            }
        }
        UsdmMinuteArchive::open(original.as_slice(), digest, DAY_START_MS, kind).unwrap_or_else(
            |error| panic!("验证 {directory} 原件及完整 UTC 日分钟槽失败。{error:?}"),
        );
        if kind != UsdmArchiveKind::Mark {
            assert!(matches!(
                UsdmMinuteArchive::open(
                    original.as_slice(),
                    MARK_DIGEST,
                    DAY_START_MS,
                    UsdmArchiveKind::Mark
                ),
                Err(Error::Evidence)
            ));
        }
    }
}

#[test]
fn retained_funding_observation_derives_a_simulation_pair_from_the_same_row() {
    let history =
        OfficialFundingHistory::open(OFFICIAL_FUNDING, OFFICIAL_FUNDING_SHA, "BTCUSDT").unwrap();
    let pair = history
        .source_row(
            &INSTRUMENT.parse().unwrap(),
            "official-funding-controlled-0800-v1",
            1_796_112_000_000,
            "2026-12-01T08:00:20Z".parse().unwrap(),
        )
        .unwrap();
    let mark = &pair["facts"][0];
    let funding = &pair["facts"][1];
    assert_eq!(
        read_json(pair["raw"].as_str().unwrap().as_bytes()).unwrap(),
        read_json(OFFICIAL_FUNDING).unwrap()[2]
    );
    assert_eq!(mark["value"]["value"], "60669.90000000");
    assert_eq!(funding["rate"], "0.00009480");
    assert_eq!(mark["ts_event"], "2026-12-01T08:00:00Z");
    assert_eq!(funding["funding_time"], mark["ts_event"]);
    assert_eq!(mark["source_record_hash"], funding["source_record_hash"]);
    assert_eq!(funding["source"], SOURCE);
    assert_eq!(funding["ts_init"], "2026-12-01T08:00:20Z");
}

#[test]
fn input_funding_original_0800() {
    let original = retained_official_funding();
    let history = OfficialFundingHistory::open(&original, OFFICIAL_FUNDING_SHA, "BTCUSDT").unwrap();
    goldens::check_0800(&history);
}

#[test]
fn input_funding_original_1600() {
    let original = retained_official_funding();
    let history = OfficialFundingHistory::open(&original, OFFICIAL_FUNDING_SHA, "BTCUSDT").unwrap();
    goldens::check_1600(&history);
}

#[test]
fn input_official_minute_day_replay() -> Result<(), String> {
    verify_official_funding_pagination();
    retained_archive_bytes_cover_the_four_official_minute_series();

    let original = retained_official_funding();
    let history = OfficialFundingHistory::open(&original, OFFICIAL_FUNDING_SHA, "BTCUSDT")
        .map_err(|error| format!("解析币安官方资金费原件失败。{error:?}"))?;
    let [spot, contract, mark, index] =
        ["spot", "contract", "mark", "index"].map(|name| retained_input(name, "original.csv"));
    minute_spot::verify(&spot);
    minute_usdm::verify(&contract, &mark, &index, &history);
    Ok(())
}

#[test]
fn retained_millisecond_observation_cannot_be_rounded_into_a_simulation_pair() {
    let history =
        OfficialFundingHistory::open(OFFICIAL_FUNDING, OFFICIAL_FUNDING_SHA, "BTCUSDT").unwrap();
    let instrument = INSTRUMENT.parse().unwrap();
    let visible = "2026-12-01T16:00:20Z".parse().unwrap();
    for (millis, error) in [
        (1_796_140_800_007, Error::Range),
        (1_796_140_800_000, Error::Evidence),
    ] {
        assert!(matches!(
            history.source_row(&instrument, "official-funding-controlled-1600-v1", millis, visible),
            Err(actual) if std::mem::discriminant(&actual) == std::mem::discriminant(&error)
        ));
    }
}

#[test]
fn controlled_millisecond_funding_pair_revalidates_the_independent_original_row() {
    let history =
        OfficialFundingHistory::open(OFFICIAL_FUNDING, OFFICIAL_FUNDING_SHA, "BTCUSDT").unwrap();
    let instrument = INSTRUMENT.parse().unwrap();
    let binding = json!({
        "version": 1, "kind": "CONTROLLED_REPLAY",
        "slot_ns": 1_796_140_800_000_000_000_u64,
        "exact_ns": 1_796_140_800_007_000_000_u64,
        "cutoff_ns": 1_796_140_800_007_000_000_u64,
        "observed_ns": 1_796_141_100_035_576_001_u64,
        "rule_version": "backtest-input-fixture",
        "before": [], "after": []
    });
    let timing = FundingTiming::from_record(&binding).unwrap();
    let row = history
        .controlled_source_row(&instrument, "official-funding-controlled-1600-v1", &timing)
        .unwrap();
    let raw = row["raw"].as_str().unwrap().as_bytes();
    assert_eq!(
        read_json(raw).unwrap(),
        read_json(OFFICIAL_FUNDING).unwrap()[3]
    );
    assert_eq!(row["raw_sha256"], original_sha256(raw));
    assert_eq!(row["funding_timing"], binding);
    assert_eq!(row["facts"][0]["ts_event"], "2026-12-01T16:00:00.007000Z");
    assert_eq!(row["facts"][1]["funding_time"], row["facts"][0]["ts_event"]);
    assert_eq!(row["facts"][0]["value"]["value"], "60998.32397826");
    assert_eq!(row["facts"][1]["rate"], "0.00008935");
    assert_eq!(row["facts"][1]["ts_init"], "2026-12-01T16:05:00.035577Z");
    // 重新打开同一原行，按纳秒观察时钟核对可见性，不能用微秒投影提前交付。
    let rows = json!([row]);
    let digest = original_sha256(&onlyalpha_json::compact_bytes(&rows));
    let cut = OnlyMarketSourceCut::read_record(&rows, &digest).unwrap();
    let start = 1_796_140_800_000_000_000_u64;
    let end = 1_796_169_600_000_000_000_u64;
    let report = FundingReplay::from_record(&json!({
        "sample_start_ns":start,"sample_end_ns":end,
        "rule_segments":[{"start_ns":start,"end_ns":end,"schedule":{
            "interval_seconds":28800,"boundary_offset_seconds":0,
            "provider_semantic_version":"backtest-input-fixture","valuation_price_kind":"MARK"
        }}]
    }))
    .unwrap();
    let visible = 1_796_141_100_035_576_001_u64;
    assert!(
        cut.funding_observations(&report, visible - 1)
            .unwrap()
            .is_empty()
    );
    let observed = cut.funding_observations(&report, visible).unwrap();
    assert_eq!(observed.len(), 1);
    assert_eq!(observed[0].mark, &row["facts"][0]);
    assert_eq!(observed[0].rate, &row["facts"][1]);
    assert_eq!(
        row["facts"][0]["source_record_hash"],
        row["facts"][1]["source_record_hash"]
    );

    let altered = std::str::from_utf8(OFFICIAL_FUNDING)
        .unwrap()
        .replace("60998.32397826", "60998.32397827");
    assert!(matches!(
        OfficialFundingHistory::open(altered.as_bytes(), OFFICIAL_FUNDING_SHA, "BTCUSDT"),
        Err(Error::Evidence)
    ));
    // 供应商封装即使自报摘要正确，也不符合 Binance 官方端点的响应形状。
    let mislabeled =
        json!({"source":"external-archive", "data":read_json(OFFICIAL_FUNDING).unwrap()})
            .to_string();
    assert!(matches!(
        OfficialFundingHistory::open(
            mislabeled.as_bytes(),
            &original_sha256(mislabeled.as_bytes()),
            "BTCUSDT"
        ),
        Err(Error::Shape)
    ));
}

#[test]
fn retained_archive_rejects_wrong_digest_missing_minutes_and_duplicate_slots() {
    let original = retained_input("mark", "original.csv");
    let pin = "eff6e9110d36016800c32375181ad6f31582d6e66eeff32aa72b39a28dc827c2";
    UsdmMinuteArchive::open(
        original.as_slice(),
        pin,
        DAY_START_MS,
        UsdmArchiveKind::Mark,
    )
    .expect("先从原摘要验证完整的 MARK 归档");
    let csv = std::str::from_utf8(&original).unwrap();
    let rows: Vec<_> = csv.lines().collect();
    let mut missing = rows.clone();
    missing.remove(100);
    let missing = missing.join("\n");
    assert!(matches!(
        UsdmMinuteArchive::open(missing.as_bytes(), pin, DAY_START_MS, UsdmArchiveKind::Mark),
        Err(Error::Evidence)
    ));
    // 重新计算候选摘要也无法绕过分钟槽连续性检查。
    assert!(matches!(
        UsdmMinuteArchive::open(
            missing.as_bytes(),
            &original_sha256(missing.as_bytes()),
            DAY_START_MS,
            UsdmArchiveKind::Mark
        ),
        Err(Error::Order)
    ));
    let mut duplicate = rows;
    duplicate[100] = duplicate[99];
    let duplicate = duplicate.join("\n");
    assert!(matches!(
        UsdmMinuteArchive::open(
            duplicate.as_bytes(),
            &original_sha256(duplicate.as_bytes()),
            DAY_START_MS,
            UsdmArchiveKind::Mark
        ),
        Err(Error::Order)
    ));
}
