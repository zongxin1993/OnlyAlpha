//! 两市场整日研究的独立预期。输入来自官方成交柱 CSV，永续的 MARK 和 INDEX 不参与研究。
use bigdecimal::{BigDecimal, RoundingMode};
use onlyalpha::publication::Published;
use onlyalpha_calculation::factor_expr::{FactorExpr, TargetExpr};
use onlyalpha_json::{Value, compact_bytes, compact_matches, json};

use crate::{research_operator::Operator, sha256};

const START: i64 = 1_796_083_200_000_000_000;
const MINUTE: i64 = 60_000_000_000;
const END: i64 = START + 1_440 * MINUTE;
pub(super) const OBSERVATIONS: std::ops::Range<i64> = START + MINUTE..END + MINUTE;

struct Day {
    market: &'static str,
    instrument: &'static str,
    type_id: &'static str,
    first_close: &'static str,
    csv: &'static str,
    checksum: &'static str,
    tick_ns: i64,
    correlations: [(&'static str, &'static str); 2],
}

const SPOT: Day = Day {
    market: "SPOT",
    instrument: "BTCUSDT.BINANCE",
    type_id: "binance.spot.market_data",
    first_close: "59514.8",
    csv: include_str!("../../../test-data/crypto-backtest/binance-2026-12-01/spot/original.csv"),
    checksum: "e47a94c6c03fa18563145b3e975fc9f75314e3ca6e00a74ada1baf7dc0cd916c",
    tick_ns: 1_000,
    correlations: [
        ("-0.045635209397", "-0.058988218403"),
        ("-0.040282160796", "-0.065303270993"),
    ],
};
const USDM: Day = Day {
    market: "USDM",
    instrument: "BTCUSDT-PERP.BINANCE",
    type_id: "binance.usdm.contract.archive",
    first_close: "59492.9",
    csv: include_str!(
        "../../../test-data/crypto-backtest/binance-2026-12-01/contract/original.csv"
    ),
    checksum: "2e8df214cdf2dfaa0e62a64275f4823f730ae82f68984e0f1ec5c0f9c2bd174d",
    tick_ns: 1_000_000,
    correlations: [
        ("-0.04520905009", "-0.060802602449"),
        ("-0.040519555293", "-0.063704583579"),
    ],
};

pub(super) struct SealedDay {
    day: &'static Day,
    evidence: Value,
    selection: Value,
}

impl SealedDay {
    pub(super) fn scope(&self) -> &Value {
        &self.evidence["catalog"]["revision"]["scope"]
    }

    pub(super) fn assert_dataset(&self, dataset: &Value) {
        // selection 属于集成入口，scope 属于归档。两端共同指向同一次完整封存。
        assert_eq!(dataset["selection"], self.selection);
        assert_eq!(dataset["acquisition_id"], self.evidence["acquisition_id"]);
        assert_eq!(dataset["catalog_fingerprint"], digest(&self.evidence));
    }

    pub(super) fn revision(&self) -> &Value {
        &self.evidence["catalog"]["revision"]["fingerprint"]
    }
}

impl Day {
    async fn read(&'static self, operator: &mut Operator, source: &Value) -> SealedDay {
        assert_eq!(source["kind"], "RECORDED_REVISION");
        assert_eq!(source["expected_type_id"], self.type_id);
        assert_eq!(source["instrument_id"], self.instrument);
        assert_eq!(source["start_ns"], START);
        assert_eq!(source["end_ns"], END);
        // 管道有 1 MiB 帧限制。读首根时仍核验完整封存，并返回原修订的整日范围。
        let mut first = source.clone();
        first["end_ns"] = json!(START + MINUTE);
        let observed = operator
            .call("read_recorded_bars", &json!({"source":first}))
            .await
            .unwrap();
        assert_eq!(observed["source"], first);
        assert_eq!(observed["bars"].as_array().unwrap().len(), 1);
        assert_eq!(observed["bars"][0]["close"]["value"], self.first_close);
        let sealed = SealedDay {
            day: self,
            selection: source.clone(),
            evidence: observed["evidence"].clone(),
        };
        let revision = &source["market_data_revision_fingerprint"];
        assert_eq!(sealed.revision(), revision);
        assert_eq!(
            sealed.evidence["catalog"]["seal"]["revision_fingerprint"],
            *revision
        );
        let scope = sealed.scope();
        assert_eq!(scope["market"], self.market);
        for key in ["instrument_id", "start_ns", "end_ns"] {
            assert_eq!(scope[key], source[key]);
        }
        sealed
    }
}

pub(super) async fn recorded_days(operator: &mut Operator, sources: &Value) -> [SealedDay; 2] {
    let contract = &sources["recorded_usdm"];
    assert_eq!(contract["source_id"], USDM.type_id);
    let spot = SPOT.read(operator, &sources["recorded_a"]).await;
    let usdm = USDM.read(operator, contract).await;
    assert_ne!(spot.revision(), usdm.revision());
    [spot, usdm]
}

fn digest(value: &Value) -> String {
    sha256(&compact_bytes(value))
}

fn assert_observations(day: &Day, rows: &Value, axis: &Value) {
    assert_eq!(sha256(day.csv.as_bytes()), day.checksum);
    let mut lines = day.csv.lines();
    if day.market == "USDM" {
        assert_eq!(
            lines.next(),
            Some(
                "open_time,open,high,low,close,volume,close_time,quote_volume,count,taker_buy_volume,taker_buy_quote_volume,ignore"
            )
        );
    }
    let rows = rows.as_array().unwrap();
    let axis = axis.as_array().unwrap();
    assert_eq!((rows.len(), axis.len()), (1440, 1440));
    let mut close = Vec::with_capacity(1440);
    for (i, line) in lines.enumerate() {
        let fields = line.split(',').collect::<Vec<_>>();
        let opened = START + i as i64 * MINUTE;
        let visible = opened + MINUTE;
        assert_eq!(fields[0].parse::<i64>().unwrap() * day.tick_ns, opened);
        assert_eq!(
            (fields[6].parse::<i64>().unwrap() + 1) * day.tick_ns,
            visible
        );
        assert_eq!(
            axis[i],
            json!([day.instrument, opened, visible, visible, 0])
        );
        assert_eq!(rows[i]["timestamp_ns"], visible);
        let price = fields[4].parse::<BigDecimal>().unwrap();
        assert_eq!(
            rows[i]["feature"],
            price.normalized().to_plain_string(),
            "收盘价行 {i}"
        );
        close.push(price);
    }
    assert_eq!(close.len(), 1440);
    // 整轴标签包含开发段末行的跨界收益，统计时再按段排除。末根不能借下一日补值。
    for (i, pair) in close.windows(2).enumerate() {
        let expected = ((&pair[1] - &pair[0]) / &pair[0])
            .with_scale_round(12, RoundingMode::HalfEven)
            .normalized()
            .to_plain_string();
        assert_eq!(rows[i]["target"], expected, "前瞻收益行 {i}");
    }
    assert_eq!(rows[1439].get("target"), Some(&Value::Null));
    assert_eq!(
        rows.iter().filter(|row| row["target"].is_string()).count(),
        1439
    );
}

fn assert_statistics(day: &Day, stats: &Value, proof: &Value, sampling: &Value) {
    let study = &proof["study"];
    assert_eq!(study["bar_ns"], MINUTE);
    assert_eq!(study["horizon_bars"], 1);
    assert_eq!(study["samples"].as_array().unwrap().len(), 2);
    assert_eq!(study["random_stream"], "SHA256_COUNTER_UNIFORM_V1");
    for key in [
        "expected_block_length",
        "confidence_bps",
        "replicates",
        "seed",
    ] {
        assert_eq!(study[key], sampling[key]);
    }
    // 每段独立取 719 对官方收盘价与 Q12 收益。Pearson 用中心化内积，
    // Spearman 对并列值赋平均秩后计算相同内积，最终按 HALF_EVEN 保留 12 位。
    assert_eq!(stats.as_array().unwrap().len(), 2);
    let mut family = Vec::new();
    for (i, role) in ["DEVELOPMENT", "OUT_OF_SAMPLE"].into_iter().enumerate() {
        let (pearson, spearman) = day.correlations[i];
        let start = START + (1 + 720 * i as i64) * MINUTE;
        let end = start + 720 * MINUTE;
        assert_eq!(
            study["samples"][i],
            json!({"role":role,"start_ns":start,"end_ns":end})
        );
        let sample = &stats[i];
        let plan = &sample["plan"];
        assert_eq!(plan["start_ns"], start);
        assert_eq!(plan["end_ns"], end);
        assert_eq!(plan["dataset"], proof["snapshot"]);
        assert_eq!(plan["approved_study"], digest(study));
        for key in ["factor_revision", "feature_result", "target_result"] {
            assert_eq!(plan[key], proof[key]);
        }
        assert_eq!(plan["family"], study["family"]);
        assert_eq!(
            sample["diagnostics"],
            json!({"expected_rows":720,"observed_rows":720,
            "complete_pairs":719,"boundary_exclusions":1,"missing_feature":0,
            "missing_target":0,"axis_gaps":0})
        );
        for (key, expected) in [("pearson", pearson), ("spearman", spearman)] {
            family.push(json!({"start_ns":start,"end_ns":end,"horizon_bars":1,"metric":key.to_ascii_uppercase()}));
            assert_eq!(sample[key]["point"]["status"], "VALID");
            assert_eq!(sample[key]["point"]["decimal_value"], expected);
            assert_eq!(sample[key]["interval"]["status"], "AVAILABLE");
        }
    }
    assert_eq!(study["family"], json!(family));
}

pub(super) fn assert_day(
    sealed: &SealedDay,
    publication: &Published,
    members: &Value,
    request: &Value,
    prepared: &Value,
    ready: &Value,
    installed: &Value,
) {
    let day = sealed.day;
    let binding = publication.binding();
    let authoring = &binding["authoring_generation"];
    let factor = &authoring["factor"];
    assert_eq!(
        factor["confirmation_command_id"],
        request["factor_confirmation_command_id"]
    );
    assert_eq!(
        factor["publication_command_id"],
        request["factor_publication_command_id"]
    );
    assert_eq!(factor["factor_id"], ready["factor_id"]);
    assert_eq!(
        factor["revision_fingerprint"],
        ready["factor_revision_fingerprint"]
    );
    assert_eq!(factor["source_sha256"], ready["source_sha256"]);
    for key in [
        "program_fingerprint",
        "parameters_fingerprint",
        "certificate_fingerprint",
        "proof_fingerprint",
        "interface_fingerprint",
    ] {
        assert_eq!(authoring["ready"][key], ready[key]);
    }
    let catalog = &installed["catalog"];
    assert_eq!(
        authoring["catalog_generation_fingerprint"],
        catalog["catalog_generation_fingerprint"]
    );
    assert_eq!(
        ready["builder_artifact_fingerprint"],
        installed["loaded_image"]["artifact_sha256"]
    );
    assert_eq!(
        binding["kernel_artifact"],
        ready["builder_artifact_fingerprint"]
    );
    let feature = FactorExpr::compile("$close").unwrap();
    let target = TargetExpr::compile("Lead($close, 1) / $close - 1").unwrap();
    assert_eq!(
        binding["factor_bindings"],
        json!([{
            "revision":ready["factor_revision_fingerprint"],"expression":"$close",
            "expression_fingerprint":feature.fingerprint(),"program":ready["program_fingerprint"],
            "parameters":sha256(b"{}"),"certificate":ready["certificate_fingerprint"],
            "numeric_policy":catalog["numeric_policy"]
        }])
    );
    assert_eq!(
        binding["target_expressions"],
        json!([{
            "contract":"CLOSE_FORWARD_RETURN_V1","canonical":target.canonical(),
            "fingerprint":target.fingerprint(),"horizon_bars":1
        }])
    );
    let market = &binding["market"];
    assert_eq!(
        market["source_revision"],
        crate::research_novelty::single_source(request)["source_revision_fingerprint"]
    );
    assert_eq!(market["instruments"], json!([day.instrument]));
    let provenance = market["manifest"]["provenance"].as_array().unwrap();
    assert_eq!(provenance.len(), 1);
    let input = &provenance[0]["source_metadata"]["sealed_input"];
    assert_eq!(&input["scope"], sealed.scope());
    assert_eq!(input["evidence"], sealed.evidence["catalog"]);
    assert_eq!(input["segments"], sealed.evidence["segments"]);
    assert_eq!(market["start_ns"], START);
    assert_eq!(market["end_ns"], START + 1440 * MINUTE);
    assert_eq!(market["rows"], 1440);
    assert_eq!(market["sample_rows"], 1440);
    assert_eq!(market["warmup_rows"], 0);
    assert_eq!(
        market["dataset_snapshot"],
        prepared["dataset_snapshot_fingerprint"]
    );
    assert_eq!(market["axis"], prepared["dataset_axis_fingerprint"]);

    let evidence = &members["causal_evidence"];
    for (key, value) in members.as_object().unwrap() {
        let raw = publication.member(key).unwrap().as_bytes();
        assert!(
            compact_matches(value, raw),
            "{key} 传输正文与低权限读者查回的原件不同"
        );
        if key != "causal_evidence" {
            assert_eq!(evidence["members"][key], sha256(raw));
        }
    }
    assert_eq!(
        evidence["join"]["attempt_id"],
        publication.attempt().as_str()
    );
    assert_eq!(evidence["join"]["run_id"], binding["scope"]["run_id"]);
    assert_eq!(
        evidence["join"]["generation"],
        request["runtime_generation_fingerprint"]
    );
    assert_eq!(evidence["binding"], digest(binding));
    assert_eq!(digest(&evidence["axis"]), market["axis"]);
    let proof = &evidence["body"];
    assert_eq!(proof["snapshot"], market["dataset_snapshot"]);
    assert_eq!(proof["instrument"], day.instrument);
    assert_eq!(proof["warmup"], 0);
    assert_eq!(
        proof["factor_revision"],
        ready["factor_revision_fingerprint"]
    );
    assert_eq!(proof["feature_expression"], feature.fingerprint());
    assert_eq!(proof["target_expression"], target.fingerprint());
    assert_observations(day, &members["calculation_values"], &evidence["axis"]);
    assert_statistics(day, &members["statistics"], proof, &request["sampling"]);
    let report = &members["research_report"];
    assert_eq!(report["contract"], "TIME_SERIES_FACTOR_RESEARCH_REPORT_V1");
    assert_eq!(report["study"], digest(&proof["study"]));
    assert_eq!(
        report["calculation"],
        evidence["members"]["calculation_values"]
    );
    assert_eq!(report["statistics"], evidence["members"]["statistics"]);
    assert_eq!(
        report["scientific_plan"],
        digest(&json!([
            "ONLYALPHA_FACTOR_RESEARCH_SCIENTIFIC_PLAN_V1",
            market["dataset_snapshot"],
            market["axis"],
            1440,
            0,
            1440,
            "$close",
            feature.fingerprint(),
            sha256(b"{}"),
            catalog["numeric_policy"],
            target.canonical(),
            target.fingerprint(),
            1,
            report["study"]
        ]))
    );
}
