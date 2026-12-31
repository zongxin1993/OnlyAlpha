use onlyalpha_data_source_binance::{spot_facts, spot_normalize, spot_rest::Error, usdm_facts};
use onlyalpha_domain::{base::OnlyDomainModel, trading::OnlyReferencePriceKind};
use serde_json::json;
fn instrument() -> onlyalpha_domain::instrument::OnlyInstrument {
    spot_normalize::instrument(&json!({"symbol":"BTCUSDT","baseAsset":"BTC","quoteAsset":"USDT","status":"TRADING","filters":[{"filterType":"PRICE_FILTER","tickSize":"0.01"},{"filterType":"LOT_SIZE","stepSize":"0.00001","minQty":"0.00001"}]})).unwrap()
}

#[test]
fn two_official_days_align_spot_contract_mark_and_index_at_every_minute_close() {
    use onlyalpha_data_source_binance::{
        reference_capture::{original_sha256, read_json},
        spot_archive::{OfficialSpotDayPins, SpotMinuteArchive},
        usdm_archive::{OfficialUsdmDayPins, UsdmArchiveKind, UsdmMinuteArchive},
    };
    use onlyalpha_domain::{instrument::OnlyInstrument, time::OnlyTimestamp};
    use std::{fs, path::Path};

    // Binance 官方日档。用受控零延迟时钟对齐微秒现货和毫秒永续，不推断公网到达时间。
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/crypto-backtest");
    let usdm = OnlyInstrument::from_record(
        &read_json(&fs::read(data.join("usdm-instrument-v1.json")).unwrap()).unwrap(),
    )
    .unwrap();
    let mut start = 1_796_083_200_000_i64;
    for (date, manifest, pin) in [
        (
            "2026-12-01",
            "usdm-official-day-sources-2026-12-01.json",
            "9573ac6768bd7b737a3023bb5d424348544a7431b72a5c6bc13f55519df2f7ce",
        ),
        (
            "2026-12-02",
            "binance-2026-12-02/archives.json",
            "fe27ddbee744d3505197fbef909ca52d089623b73a5c204673ac039a89bf3b4d",
        ),
    ] {
        let end = start + 86_400_000;
        let raw = fs::read(data.join(manifest)).unwrap();
        assert_eq!(original_sha256(&raw), pin);
        let manifest = read_json(&raw).unwrap();
        assert_eq!(manifest["utc_day"], date);
        let read = |role: &str, object: &str| {
            fs::read(data.join(format!("binance-{date}/{role}/official-{object}.body"))).unwrap()
        };
        let spot = &manifest["archives"]["spot"];
        let spot = SpotMinuteArchive::open_official_day(
            &read("spot", "zip"),
            &read("spot", "checksum"),
            &OfficialSpotDayPins {
                archive_sha256: spot["zip_sha256"].as_str().unwrap(),
                checksum_sha256: spot["checksum_sha256"].as_str().unwrap(),
                member_sha256: spot["csv_sha256"].as_str().unwrap(),
            },
            start,
        )
        .unwrap()
        .bars(&instrument(), start, end)
        .unwrap();
        let open = |role: &str, kind| {
            let pins = &manifest["archives"][role];
            UsdmMinuteArchive::open_official_day(
                &read(role, "zip"),
                &read(role, "checksum"),
                &OfficialUsdmDayPins {
                    zip_uri: pins["zip_uri"].as_str().unwrap(),
                    archive_sha256: pins["zip_sha256"].as_str().unwrap(),
                    checksum_sha256: pins["checksum_sha256"].as_str().unwrap(),
                    member_sha256: pins["csv_sha256"].as_str().unwrap(),
                },
                start,
                kind,
            )
        };
        let contract = open("contract", UsdmArchiveKind::Contract)
            .unwrap()
            .bars(&usdm, start, end)
            .unwrap();
        assert_eq!(spot.bars().len(), 1440);
        assert_eq!(contract.len(), 1440);
        for (i, (spot, future)) in spot.bars().iter().zip(&contract).enumerate() {
            let close = OnlyTimestamp::from_unix_millis((start + (i as i64 + 1) * 60_000).into());
            for bar in [spot, future] {
                assert_eq!(OnlyTimestamp::from_datetime(*bar.ts_event()), close);
                assert_eq!(bar.ts_init(), bar.ts_event());
                // 末柱闭合于次日零点，交易日仍按开盘时刻归属。
                assert_eq!(bar.trading_day().to_string(), date);
            }
        }
        // 三种永续日档同名，即使 ZIP 与清单自身一致，也不能换用其他价格角色。
        assert!(matches!(
            open("mark", UsdmArchiveKind::Index),
            Err(Error::Evidence)
        ));
        for (role, kind, expected) in [
            ("mark", UsdmArchiveKind::Mark, "MARK"),
            ("index", UsdmArchiveKind::Index, "INDEX"),
        ] {
            let rows = open(role, kind)
                .unwrap()
                .reference_rows(&usdm, start, end, "controlled-v1", 0)
                .unwrap();
            assert_eq!(rows.len(), 1440);
            for (row, bar) in rows.iter().zip(&contract) {
                let fact = &row["facts"][0];
                assert_eq!(fact["kind"], expected);
                assert_eq!(fact["ts_event"], bar.ts_event().to_string());
                assert_eq!(fact["ts_init"], fact["ts_event"]);
            }
        }
        start = end;
    }
}

#[test]
fn spot_trade_rest_and_websocket_share_exact_original_trade_identity() {
    let i = instrument();
    let rest = json!({"id":123,"price":"10.5000","qty":"1.23000","time":1001,"isBuyerMaker":true});
    let ws =
        json!({"e":"trade","s":"BTCUSDT","t":123,"p":"10.5000","q":"1.23000","T":1001,"m":true});
    let first = spot_facts::rest_trade(&rest, &i).unwrap();
    assert_eq!(first, spot_facts::websocket_trade(&ws, &i).unwrap());
    let record = first.to_record();
    assert_eq!(record["trade_id"]["value"], "123");
    assert_eq!(record["sequence"], 123);
    assert_eq!(record["source"], "BINANCE_SPOT");
    assert_eq!(record["price"]["value"], "10.5");
    assert_eq!(record["quantity"]["value"], "1.23");
    assert_eq!(record["aggressor_side"], "SELL");
    assert_eq!(record["ts_event"], "1970-01-01T00:00:01.001000Z");
    for (field, value) in [
        ("isBuyerMaker", json!(1)),
        ("id", json!(-1)),
        ("time", json!(true)),
        ("qty", json!("0")),
        ("price", json!("NaN")),
        ("price", json!("10.001")),
    ] {
        let mut raw = rest.clone();
        raw[field] = value;
        assert!(spot_facts::rest_trade(&raw, &i).is_err());
    }
    let mut wrong = ws;
    wrong["s"] = json!("ETHUSDT");
    assert!(spot_facts::websocket_trade(&wrong, &i).is_err());
}
#[test]
fn venue_reference_null_is_a_fact_and_average_price_is_not_reference() {
    let i = instrument();
    let raw = json!({"symbol":"BTCUSDT","referencePrice":null,"timestamp":1000});
    let fact = spot_facts::reference_price(&raw, &i).unwrap().to_record();
    assert_eq!(fact["reference_kind"], "VENUE_REFERENCE_PRICE");
    assert!(fact["price"].is_null());
    assert_eq!(fact["sequence"], 1000);
    assert!(
        spot_facts::reference_price(&json!({"mins":5,"price":"10.00","closeTime":1000}), &i)
            .is_err()
    );
    assert!(
        spot_facts::reference_price(
            &json!({"e":"referencePrice","s":"ETHUSDT","r":"10","t":1000}),
            &i
        )
        .is_err()
    );
    let a = spot_facts::reference_price(
        &json!({"e":"referencePrice","s":"BTCUSDT","r":"10.5000","t":1000}),
        &i,
    )
    .unwrap();
    let b = spot_facts::reference_price(
        &json!({"symbol":"BTCUSDT","referencePrice":"10.5000","timestamp":1000}),
        &i,
    )
    .unwrap();
    assert_eq!(a, b);
}

const FUNDING_ROW: &str = r#"{"fundingRate":"0.0001","fundingTime":1788249600000,"markPrice":"60000.10","rateType":"REGULAR","symbol":"BTCUSDT"}"#;
const FUNDING_MARK_ID: &str =
    "BINANCE-USDM-FUNDING_MARK-60b74aa2f0f9b17c17b996b352998f8ea39b86600e0c13c10f1364aa73c9627b";
const FUNDING_RATE_ID: &str =
    "BINANCE-USDM-FUNDING_RATE-d895a6149eba08e576eec3f5d3b7bbb51bc04009e5504925beebcd08aae725b1";

fn funding_context(
    id: &onlyalpha_domain::identifiers::OnlyInstrumentId,
) -> usdm_facts::Context<'_> {
    usdm_facts::Context {
        instrument_id: id,
        data_version: "fixture-v2",
        source_sequence: 7,
        received_at: "2026-09-01T08:00:01Z".parse().unwrap(),
    }
}

#[test]
fn funding_mark_and_rate_have_versioned_ids_and_shared_source_evidence() {
    let id = "BTCUSDT-PERP.BINANCE".parse().unwrap();
    let c = funding_context(&id);
    let raw = serde_json::from_str(FUNDING_ROW).unwrap();
    let (mark, rate) = usdm_facts::funding_boundary(&raw, &c).unwrap();
    assert_eq!(mark.fact_id(), FUNDING_MARK_ID);
    assert_eq!(rate.fact_id(), FUNDING_RATE_ID);
    assert_eq!(
        mark.source_record_hash().as_deref(),
        Some("d235a225d39fe9906f2c6ff2ca082e4699d4e09fd58f235d6a84be94dc3c7a75")
    );
    assert_eq!(mark.source_record_hash(), rate.source_record_hash());
    assert_eq!(mark.provider_evidence_id(), rate.provider_evidence_id());
    assert_eq!(mark.to_record()["value"]["value"], "60000.10");
    assert_eq!(mark.to_record()["revision"], 1);
    assert_eq!(rate.to_record()["revision"], 0);
    assert_eq!(mark.data_version(), c.data_version);
    assert_eq!(rate.data_version(), c.data_version);
    assert!(mark.stable_order().1 < rate.stable_order().1);
    let mut next_millisecond = raw.clone();
    next_millisecond["fundingTime"] = json!(1788249600001_i64);
    let (mark, rate) = usdm_facts::funding_boundary(&next_millisecond, &c).unwrap();
    assert_eq!(
        mark.fact_id(),
        "BINANCE-USDM-FUNDING_MARK-85bea82bb764008bbf1e2c8850e26aa6b9e16cac031768352d9ac6c33befb5c5"
    );
    assert_eq!(
        rate.fact_id(),
        "BINANCE-USDM-FUNDING_RATE-91de5e0f834dbb769faf60a716dbacf411c7e26af122798e2a8a29bd2e2ac109"
    );
    for (field, value) in [
        ("markPrice", json!(null)),
        ("rateType", json!("SPECIAL")),
        ("fundingTime", json!(true)),
        (
            "fundingTime",
            serde_json::from_str("1788249600000.0").unwrap(),
        ),
        ("symbol", json!("ETHUSDT")),
        ("fundingRate", json!("Infinity")),
    ] {
        let mut raw = raw.clone();
        raw[field] = value;
        assert!(usdm_facts::funding_boundary(&raw, &c).is_err());
    }
}

#[test]
fn usdm_reference_types_identity_and_receive_time_fail_closed() {
    let id = "BTCUSDT-PERP.BINANCE".parse().unwrap();
    let mut c = usdm_facts::Context {
        instrument_id: &id,
        data_version: "v1",
        source_sequence: 2,
        received_at: "1970-01-01T00:00:02Z".parse().unwrap(),
    };
    let raw = json!({"T":1000,"p":"60000.10","i":"60001.20"});
    let mark = usdm_facts::reference_price(&raw, OnlyReferencePriceKind::Mark, &c).unwrap();
    let index = usdm_facts::reference_price(&raw, OnlyReferencePriceKind::Index, &c).unwrap();
    assert_eq!(mark.to_record()["value"]["value"], "60000.10");
    assert_eq!(index.to_record()["value"]["value"], "60001.20");
    assert_ne!(mark.fact_id(), index.fact_id());
    assert!(usdm_facts::reference_price(&raw, OnlyReferencePriceKind::Settlement, &c).is_err());
    c.received_at = "1970-01-01T00:00:00Z".parse().unwrap();
    assert!(usdm_facts::reference_price(&raw, OnlyReferencePriceKind::Mark, &c).is_err());
}
#[test]
fn usdm_closed_contract_bar_preserves_derivative_identity_and_rejects_spot() {
    let spot = instrument();
    let mut record = spot.to_record();
    record["model_type"] = json!("OnlyCryptoPerpetual");
    record["instrument_id"]["symbol"]["value"] = json!("BTCUSDT-PERP");
    record["instrument_type"] = json!("CRYPTO_PERPETUAL");
    record["market_type"] = json!("DERIVATIVE");
    record["margin_currency"] = record["quote_currency"].clone();
    record["contract_type"] = json!("LINEAR");
    let perpetual = onlyalpha_domain::instrument::OnlyInstrument::from_record(&record).unwrap();
    let row = json!([
        0, "10", "11", "9", "10.5", "1.23", 59999, "12.915", 3, "0", "0", "0"
    ]);
    let bar = usdm_facts::contract_bar(&row, &perpetual)
        .unwrap()
        .to_record();
    assert_eq!(
        bar["bar_type"]["instrument_id"]["symbol"]["value"],
        "BTCUSDT-PERP"
    );
    assert_eq!(bar["bar_end"], "1970-01-01T00:01:00Z");
    assert_eq!(bar["volume"]["value"], "1.23");
    assert!(usdm_facts::contract_bar(&row, &spot).is_err());
    assert!(spot_normalize::rest_bar(&row, &perpetual).is_err());
}
#[test]
fn funding_source_identity_uses_the_complete_exact_record() {
    let id = "BTCUSDT-PERP.BINANCE".parse().unwrap();
    let c = funding_context(&id);
    // SHA-256 computed from independently written v2 domain and payload bytes.
    for (extra, expected) in [
        (
            "1",
            "0139e53c1bfeab29c776e4db37721bf2d35e373aa044a3d2ecd8c7dde5f2280b",
        ),
        (
            "1.0",
            "ac16aab8a1f7553ef0fb5d5c49736514778fd2eb4b5fe2cc1bc00e103c279015",
        ),
        (
            "1e0",
            "371fdf57d0f447bab595a41a3e935c2052e9062470c889f4c26278cb01b0c654",
        ),
        (
            "1e+0",
            "371fdf57d0f447bab595a41a3e935c2052e9062470c889f4c26278cb01b0c654",
        ),
        (
            "-0",
            "125f89f375021d00a4bad64bd214a26389e9af2360864ae4f2fd2460b9df409e",
        ),
        (
            "0",
            "0096e15add3c7e30b2d9c6d414540a11cbd1a8d4742a6c130fc455b4f054a0c7",
        ),
        (
            "-0.0",
            "168c8910a593571d1461fa03f56a400459c759c8f18ecd724bb8d46981d00b99",
        ),
        (
            "1e-7",
            "57dc5e12ef4794304d1450ae1fd39cf4fe44f7fa8aa341b2a5aedca86f0e954c",
        ),
        (
            "18446744073709551616",
            "7b9c14ce55d1464b0b5eb03397b8b574620191c6f521810a31e285d822934d4e",
        ),
    ] {
        let raw = format!(r#"{{"extra":{extra},{rest}"#, rest = &FUNDING_ROW[1..]);
        let row = usdm_facts::source_cut_row(raw.as_bytes(), None, &c).unwrap();
        assert_eq!(row["raw"], raw);
        let facts = row["facts"].as_array().unwrap();
        assert_eq!(facts.len(), 2);
        for (fact, id) in facts.iter().zip([FUNDING_MARK_ID, FUNDING_RATE_ID]) {
            assert_eq!(fact["fact_id"], id, "{extra}");
            assert_eq!(fact["source_record_hash"], expected, "{extra}");
            assert_eq!(
                fact["provider_evidence_id"],
                format!("BINANCE-USDM-FUNDING-{expected}"),
                "{extra}"
            );
        }
    }
}

#[test]
fn funding_source_unicode_escape_keeps_a_distinct_original_byte_digest() {
    let id = "BTCUSDT-PERP.BINANCE".parse().unwrap();
    let c = funding_context(&id);
    let [literal, escaped] = [
        r#"{"e":1e-7,"n":-0.0,"x":1.0,"备注":"币安🌕"}"#,
        r#"{ "\u5907\u6ce8":"\u5e01\u5b89\ud83c\udf15", "x":1.0, "n":-0.0, "e":1e-7 }"#,
    ]
    .map(|extra| {
        let raw = format!(r#"{{"extra":{extra},{rest}"#, rest = &FUNDING_ROW[1..]);
        let row = usdm_facts::source_cut_row(raw.as_bytes(), None, &c).unwrap();
        assert_eq!(row["raw"], raw);
        row
    });
    assert_eq!(
        literal["raw_sha256"],
        "ae8736c4b31073ff5408903b32d9c09b04389d0b5410d40364f85e6484f5b77f"
    );
    assert_eq!(
        escaped["raw_sha256"],
        "a8d3fdcf4e2efbf5be81f9a392d6b5f98bdd5ffb6acd87255141e86b1692511c"
    );
    assert_eq!(literal["facts"], escaped["facts"]);
    for fact in literal["facts"].as_array().unwrap() {
        assert_eq!(
            fact["source_record_hash"],
            "3535e5cdab9fe126b129ea5a47897d7a444ec0c478e4375f5936844d82f84516"
        );
    }
}

#[test]
fn funding_source_row_keeps_original_bytes_and_rejects_invalid_json() {
    let id = "BTCUSDT-PERP.BINANCE".parse().unwrap();
    let c = funding_context(&id);
    let reordered = " { \"symbol\":\"BTCUSDT\", \"rateType\":\"REGULAR\", \"markPrice\":\"60000.10\", \"fundingTime\":1788249600000, \"fundingRate\":\"0.0001\" }\n";
    let compact = usdm_facts::source_cut_row(FUNDING_ROW.as_bytes(), None, &c).unwrap();
    let reordered_row = usdm_facts::source_cut_row(reordered.as_bytes(), None, &c).unwrap();
    assert_eq!(reordered_row["raw"], reordered);
    assert_eq!(
        compact["raw_sha256"],
        "0aeb924dfb0efdb871320c40117e1363d64ce0387cf124f0a7044e9931de2a45"
    );
    assert_eq!(
        reordered_row["raw_sha256"],
        "ec373bb66b1ddc9e009b7d060d66965955a9725c34115e809f0ef13afbe64aee"
    );
    assert_eq!(compact["facts"], reordered_row["facts"]);

    let duplicate = format!(r#"{{"\u0073ymbol":"BTCUSDT",{}"#, &FUNDING_ROW[1..]);
    assert_eq!(
        usdm_facts::source_cut_row(duplicate.as_bytes(), None, &c),
        Err(Error::Json)
    );
    assert_eq!(
        usdm_facts::source_cut_row(b"{\"\xff\":0}", None, &c),
        Err(Error::Json)
    );
    let too_large = format!(r#"{{"extra":1e4097,{}"#, &FUNDING_ROW[1..]);
    assert_eq!(
        usdm_facts::source_cut_row(too_large.as_bytes(), None, &c),
        Err(Error::TooLarge)
    );
    let exact_wide = format!(r#"{{"extra":1e309,{}"#, &FUNDING_ROW[1..]);
    let row = usdm_facts::source_cut_row(exact_wide.as_bytes(), None, &c).unwrap();
    assert_ne!(
        row["facts"][0]["source_record_hash"],
        compact["facts"][0]["source_record_hash"]
    );
}
