//! 从本次参考行 core 工件生成组件，经正式宿主校验，逐行对照授权原档。
use super::{bytes, original_sha256};
use onlyalpha_domain::{market_source::OnlyMarketSourceCut, numeric::OnlyDecimal};
use onlyalpha_json::{Value, json, parse_record};
use onlyalpha_wasm_host::frozen_source::{
    FrozenArtifact, FrozenObject, FrozenReferences, FrozenRequest, FrozenSource,
};
use std::{env, fs, path::Path};

const VERSION: &str = "official-minute-usdm-2026-12-01-v1";
const MODEL: &str = "ONLYALPHA_BINANCE_USDM_OFFICIAL_MINUTE_MODEL_V1";
const EXACT: [i64; 3] = [1796083200000, 1796112000000, 1796140800007];
const FUNDING: [(&str, &str); 6] = [
    (
        "www-funding-rate",
        "b228c8166c438713b740768ebb4e0dafd92e6deb3eab978c25710429363aea4d",
    ),
    (
        "funding-paged-1",
        "19b78529865a9578917a49f2ab0b893edbefb593bf8054a9b0447ae2ad07ef5c",
    ),
    (
        "funding-paged-2",
        "24a9a712939d8d13d077e78438732f05b0c30920b743ef76f87db843e45f2163",
    ),
    (
        "funding-paged-3",
        "ef678a13ce3f37220c614525d2f343088d82b20db7c4ecf9c6a326e8cf08ae6c",
    ),
    (
        "funding-after-right",
        "65b97b7ea43e194de8d96c7ca770b815cdcd432ae30599bf203fbe0cb3e4f60a",
    ),
    (
        "funding-exact-slot",
        "305aa9c6048c9b464c15abd3476d195b8cd4e90cf6859db81cef759038c0122d",
    ),
];

fn object(role: &str, bytes: Vec<u8>) -> FrozenObject {
    FrozenObject {
        role: role.into(),
        sha256: original_sha256(&bytes),
        bytes,
    }
}

fn fixture(kind: &str) -> (Value, Vec<FrozenObject>) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/crypto-backtest");
    let dir = root
        .join("binance-2026-12-01")
        .join(kind.to_ascii_lowercase());
    let mut objects = vec![object(
        "instrument",
        fs::read(root.join("usdm-instrument-v1.json")).unwrap(),
    )];
    assert_eq!(
        objects[0].sha256,
        "635595644baf34b88c85972eae5be1b8839dd56adaa39b8520e5c026db615e0e"
    );
    let mut config = json!({"schema_version":4,"environment":"GLOBAL","timeout_ns":1_000_000_000,
        "kind":kind,"day_start_ms":EXACT[0],"data_version":VERSION,"objects":{}});
    if kind == "FUNDING" {
        config["rule_version"] = json!(MODEL);
        config["exact_ms"] = json!(EXACT);
        let mut bundle = json!({});
        for (name, pin) in FUNDING {
            let read =
                |suffix: &str| fs::read_to_string(dir.join(format!("{name}.{suffix}"))).unwrap();
            let receipt = read("json");
            let headers = read("headers");
            assert_eq!(original_sha256(receipt.as_bytes()), pin);
            bundle[name] = json!({"receipt":receipt,"headers":headers});
            objects.push(object(name, read("body").into_bytes()));
        }
        objects.push(object("receipts", onlyalpha_json::compact_bytes(&bundle)));
    } else {
        let catalog = parse_record(
            &fs::read(root.join("usdm-official-day-sources-2026-12-01.json")).unwrap(),
            8192,
        )
        .unwrap();
        let pins = &catalog["archives"][kind.to_ascii_lowercase()];
        config["zip_uri"] = pins["zip_uri"].clone();
        config["member_sha256"] = pins["csv_sha256"].clone();
        objects.push(object(
            "archive",
            fs::read(dir.join("official-zip.body")).unwrap(),
        ));
        objects.push(object(
            "checksum",
            fs::read(dir.join("official-checksum.body")).unwrap(),
        ));
        assert_eq!(objects[1].sha256, pins["zip_sha256"]);
        assert_eq!(objects[2].sha256, pins["checksum_sha256"]);
    }
    for item in &objects {
        config["objects"][&item.role] = json!(item.sha256);
    }
    (config, objects)
}

#[test]
fn installed_worlds_reopen_archives_and_same_row_funding() {
    let dir = env::var_os("ONLYALPHA_WASM_CORE_DIR").unwrap();
    let dir = Path::new(&dir).join("references");
    let modules = ["frozen_component", "frozen_verifier"].map(|role| bytes(&dir, role));
    let hashes = modules.each_ref().map(|wasm| original_sha256(wasm));
    let artifact = |index: usize| FrozenArtifact {
        bytes: &modules[index],
        sha256: &hashes[index],
    };
    let install = |config: &Value| {
        FrozenReferences::install(
            artifact(0),
            artifact(1),
            "onlyalpha-data-source-binance",
            config,
        )
    };
    let request = FrozenRequest {
        instrument: "BTCUSDT-PERP.BINANCE".into(),
        minutes: 1,
        start_ms: EXACT[0],
        end_ms: 1_796_169_600_000,
    };
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../test-data/crypto-backtest/binance-2026-12-01");
    let mut all = Vec::new();
    for kind in ["MARK", "INDEX"] {
        let (config, originals) = fixture(kind);
        let source = install(&config).unwrap();
        let output = source.read(&request, &originals).unwrap();
        assert_eq!(output.provenance["kind"], kind);
        assert_eq!(output.rows.len(), 1440);
        assert_eq!(output.fact_ids.len(), 1440);
        let csv =
            fs::read_to_string(root.join(kind.to_ascii_lowercase()).join("original.csv")).unwrap();
        assert_eq!(original_sha256(csv.as_bytes()), config["member_sha256"]);
        let mut lines = csv.lines().skip(1);
        for (row, id) in output.rows.iter().zip(&output.fact_ids) {
            let raw = lines.next().unwrap();
            assert_eq!(row["raw"], raw);
            let fact = &row["facts"][0];
            assert_eq!(fact["fact_id"], *id);
            assert_eq!(fact["kind"], kind);
            assert_eq!(fact["ts_event"], fact["ts_init"]);
            assert_eq!(
                fact["value"]["value"]
                    .as_str()
                    .unwrap()
                    .parse::<OnlyDecimal>()
                    .unwrap(),
                raw.split(',').nth(4).unwrap().parse().unwrap()
            );
        }
        assert!(lines.next().is_none());
        all.extend(output.rows);
        if kind == "MARK" {
            let (index, other) = fixture("INDEX");
            assert!(source.read(&request, &other).is_err());
            let mut swapped = config.clone();
            swapped["zip_uri"] = index["zip_uri"].clone();
            assert!(install(&swapped).is_err());
            assert!(
                FrozenSource::install(
                    artifact(0),
                    artifact(1),
                    "onlyalpha-data-source-binance",
                    &config
                )
                .is_err()
            );
        }
    }
    let (config, objects) = fixture("FUNDING");
    let output = install(&config).unwrap().read(&request, &objects).unwrap();
    assert_eq!(output.rows.len(), 3);
    let range = parse_record(&objects[1].bytes, 4096).unwrap();
    for (i, row) in output.rows.iter().enumerate() {
        let raw = parse_record(row["raw"].as_str().unwrap().as_bytes(), 4096).unwrap();
        assert_eq!(raw, range[i + 1]);
        assert_eq!(raw["fundingTime"], EXACT[i]);
        assert_eq!(row["funding_timing"]["exact_ns"], EXACT[i] * 1_000_000);
        assert_eq!(
            row["funding_timing"]["slot_ns"],
            (EXACT[0] + i as i64 * 28_800_000) * 1_000_000
        );
        assert_eq!(row["facts"][0]["value"]["value"], raw["markPrice"]);
        assert_eq!(row["facts"][1]["rate"], raw["fundingRate"]);
        assert_eq!(row["facts"][1]["fact_id"], output.fact_ids[i]);
    }
    all.extend(output.rows);
    let all = Value::Array(all);
    let cut = OnlyMarketSourceCut::read_record(
        &all,
        &original_sha256(&onlyalpha_json::compact_bytes(&all)),
    )
    .unwrap();
    for row in &all.as_array().unwrap()[2880..] {
        assert!(cut.contains_same_row(&row["facts"][0], &row["facts"][1]));
    }
    let mut rounded = config.clone();
    rounded["exact_ms"][2] = json!(EXACT[2] - 7);
    assert!(install(&rounded).unwrap().read(&request, &objects).is_err());
    let mut truncated = objects;
    truncated[3] = object("funding-paged-2", truncated[2].bytes.clone());
    let mut repinned = config;
    repinned["objects"]["funding-paged-2"] = json!(truncated[3].sha256);
    assert!(
        install(&repinned)
            .unwrap()
            .read(&request, &truncated)
            .is_err()
    );
}
