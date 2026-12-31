//! 2026-12-03 至 05 日 UTC 的官方成交柱。封印和目录在本机模拟，不签发实库授权。
use super::*;
use crate::worker::{minute::calculation::official_history::research_days, research};
use bigdecimal::{BigDecimal, RoundingMode};

// 从官方成交柱独立运行研究 Worker，核对回测两个日界及检查点恢复前后的所有信号。
pub(crate) fn check_price_rows(events: &[Value], perpetual: bool) {
    let days = research_days(perpetual);
    let volume = events[0]["factors"].get("atr").is_some();
    let channel = events[0]["factors"].get("donchian_upper").is_some();
    let multi = events[0]["factors"].get("bop").is_some() || volume || channel;
    let rows = days
        .iter()
        .flatten()
        .map(|bar| {
            let time = i64::try_from(bar.bar_end().timestamp().total_nanoseconds()).unwrap();
            if multi {
                json!([
                    time,
                    bar.open().value().to_string(),
                    bar.high().value().to_string(),
                    bar.low().value().to_string(),
                    bar.close().value().to_string()
                ])
            } else {
                json!([time, bar.close().value().to_string()])
            }
        })
        .collect::<Vec<_>>();
    assert_eq!(events.len(), rows.len());
    let mut input = research::probe_input().unwrap();
    input["snapshot"] = json!(onlyalpha_domain::execution_history::record_digest(&json!(
        rows
    )));
    input["instrument"] = json!(days[0][0].instrument_id().to_string());
    input["observations_end_ns"] = json!(rows.last().unwrap()[0].as_i64().unwrap() + BAR_NS);
    input["sampling"]["replicates"] = json!(400);
    input["rows"] = Value::Array(rows);
    let mut assets = Vec::new();
    if channel || events[0]["factors"].get("bbands_middle").is_some() {
        let members = if channel {
            crate::factor_build::donchian::MEMBERS
        } else {
            crate::factor_build::bbands::MEMBERS
        };
        for (file, source) in members {
            let name = file.strip_suffix(".json").unwrap();
            if events[0]["factors"].get(name).is_some() {
                assets.push((name, source, 19, json!({})))
            }
        }
    } else if events[0]["factors"].get("macd_bar").is_some() {
        for (file, source) in crate::factor_build::macd::MEMBERS {
            let name = file.strip_suffix(".json").unwrap();
            assets.push((
                name,
                source,
                if name.ends_with("_cross") { 34 } else { 33 },
                json!({}),
            ));
        }
    } else if volume {
        for (name, source) in crate::factor_build::VOLUME_ASSETS {
            assets.push((
                name,
                source,
                if name == "atr" { 5 } else { 0 },
                if name == "atr" {
                    json!({"period":5})
                } else {
                    json!({})
                },
            ));
        }
    } else if multi {
        for ((name, source), warmup) in crate::factor_build::BAR_ASSETS.into_iter().zip([0, 1, 5]) {
            assets.push((
                name,
                source,
                warmup,
                if name == "midprice" {
                    json!({"period":6})
                } else {
                    json!({})
                },
            ));
        }
    } else {
        for (name, source, lag) in crate::factor_build::PRICE_ASSETS {
            assets.push((name, source, 4 + lag as usize, json!({"period":5})));
        }
    }
    for (name, source, warmup, overrides) in assets {
        let published = PublishedFactor::test_publication(name, source);
        let parameters = crate::admission::operator::parse_parameters(&overrides).unwrap();
        let plan = PreparedBuild::new(&"a".repeat(64), &published, source, &parameters).unwrap();
        assert_eq!(plan.expression().minimum_observations(), warmup + 1);
        if volume {
            input["rows"] = Value::Array(
                days.iter()
                    .flatten()
                    .map(|bar| {
                        let time =
                            i64::try_from(bar.bar_end().timestamp().total_nanoseconds()).unwrap();
                        let close = bar.close().value().to_string();
                        let volume = bar.volume().value().to_string();
                        let high = bar.high().value().to_string();
                        let low = bar.low().value().to_string();
                        match name {
                            "obv" => json!([time, close, volume]),
                            "ad" => json!([time, high, low, close, volume]),
                            "atr" => {
                                json!([time, bar.open().value().to_string(), high, low, close])
                            }
                            _ => unreachable!(),
                        }
                    })
                    .collect(),
            );
            input["snapshot"] = json!(onlyalpha_domain::execution_history::record_digest(
                &input["rows"]
            ));
        }
        input["warmup"] = json!(warmup);
        input["observations_start_ns"] = input["rows"][warmup][0].clone();
        input["study"] = study_for(&input).unwrap().to_record();
        input["revision"] = json!(published.revision_fingerprint());
        input["expression"] = execution::expression_input(&plan, &published, &overrides);
        input["graph"] = json!(plan.expression().fingerprint());
        let result = research::compute(&input).unwrap().into_members();
        let values = result["CALCULATION_VALUES"].as_array().unwrap();
        assert_eq!(values.len(), events.len());
        for (i, (value, event)) in values.iter().zip(events).enumerate() {
            // 研究成员保存 i64，信号页为防止客户端损失精度使用十进制字符串。
            assert_eq!(
                event["timestamp_ns"],
                value["timestamp_ns"].as_i64().unwrap().to_string()
            );
            assert_eq!(value["feature"].is_string(), i >= warmup);
            assert_eq!(
                event["factors"].get(name).unwrap(),
                &value["feature"],
                "{name} 第 {} 根",
                i + 1
            );
        }
    }
}

fn request_for(
    dataset: &MaterializedDataset,
    period: usize,
    horizon: usize,
    rows: &[Value],
) -> ResearchRequest {
    let mut record = tests::example_record();
    let manifest = dataset.manifest();
    let lineage = dataset.lineage();
    let selection = research_market(manifest, lineage).unwrap();
    let sources = manifest["provenance"]
        .as_array()
        .unwrap()
        .iter()
        .map(|part| {
            let input = &part["source_metadata"]["sealed_input"];
            json!({"source_scope":input["scope"],
            "source_revision_fingerprint":input["evidence"]["revision"]["fingerprint"]})
        })
        .collect::<Vec<_>>();
    assert_eq!(sources.len(), 3);
    record["sources"] = json!(sources);
    record["parameters"] = json!({"period":period});
    record["observations_start_ns"] = rows[period - 1][0].clone();
    record["observations_end_ns"] = json!(rows.last().unwrap()[0].as_i64().unwrap() + BAR_NS);
    // 同一四项比较族、95% 置信度。分别覆盖能形成区间和尾部样本不足的计划。
    record["forecast_bars"] = json!(horizon);
    record["sampling"]["expected_block_length"] = json!(5.max(horizon + 1));
    record["sampling"]["replicates"] = json!(if period == 5 && horizon == 1 {
        3200
    } else {
        400
    });
    let request = ResearchRequest::from_record(&record).unwrap();
    let frozen = json!({"dataset_manifest":manifest, "dataset_lineage":lineage});
    assert_eq!(request.frozen_proofs(&frozen).unwrap().len(), 3);
    let mut changed = record.clone();
    changed["sources"].as_array_mut().unwrap().swap(0, 1);
    assert!(
        ResearchRequest::from_record(&changed)
            .unwrap()
            .frozen_proofs(&frozen)
            .is_err()
    );
    let mut changed = frozen.clone();
    changed["dataset_lineage"]["market_data_revision_bindings"][1]["revision_fingerprint"] =
        json!("a".repeat(64));
    assert!(request.frozen_proofs(&changed).is_err());
    let mut market = selection;
    market["manifest"] = manifest.clone();
    market["lineage"] = lineage.clone();
    verify_research_market(&market).unwrap();
    for field in ["seals", "versions"] {
        let mut changed = market.clone();
        changed[field][1] = json!("a".repeat(64));
        assert!(verify_research_market(&changed).is_err());
    }
    market["manifest"]["provenance"]
        .as_array_mut()
        .unwrap()
        .remove(1);
    assert!(verify_research_market(&market).is_err());
    request
}

// 按原收盘价独立核对均线及各周期收益，跨日和样本切分处均不截断计算轴。
fn verify_values(input: &Value, members: &Value, period: usize) {
    let horizon = input["forecast_bars"].as_u64().unwrap() as usize;
    let prices = input["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row[1].as_str().unwrap().parse::<BigDecimal>().unwrap())
        .collect::<Vec<_>>();
    let values = members["CALCULATION_VALUES"].as_array().unwrap();
    assert_eq!(values.len(), 4320);
    let rounded = |price: BigDecimal| price.with_scale_round(12, RoundingMode::HalfEven);
    for (index, value) in values.iter().enumerate() {
        assert_eq!(value["timestamp_ns"], input["rows"][index][0]);
        let actual = |key: &str| {
            value[key]
                .as_str()
                .map(|v| v.parse::<BigDecimal>().unwrap())
        };
        let mean = (index + 1 >= period).then(|| {
            let sum = prices[index + 1 - period..=index]
                .iter()
                .cloned()
                .sum::<BigDecimal>();
            rounded(sum / BigDecimal::from(period as u32))
        });
        assert_eq!(actual("feature"), mean, "SMA{period} 第 {index} 根");
        let target = prices
            .get(index + horizon)
            .map(|next| rounded(next / &prices[index] - BigDecimal::from(1)));
        assert_eq!(actual("target"), target, "{horizon} 分钟收益第 {index} 根");
    }
}

fn verify_publication(
    dataset: &MaterializedDataset,
    input: &Value,
    members: &Value,
    published: &PublishedFactor,
    build: &PreparedBuild,
    run: &str,
) -> (crate::publication::Study, crate::publication::Signals) {
    let axis = market_axis(dataset).unwrap();
    let target = study_for(input).unwrap().target().unwrap();
    let ready = build.binding();
    let prepared = json!({
        "dataset_manifest":dataset.manifest(), "dataset_lineage":dataset.lineage(),
        "materialization_id":dataset.materialization_id(),"dataset_axis_fingerprint":digest(&axis).unwrap(),
        "warmup_rows":input["warmup"],
        "authoring":{"factor":crate::runtime_generation::research_factor_record(published),
            "execution_binding":{"artifact_sha256":ready.builder_artifact()},
            "ready":{"parameters_fingerprint":input["expression"]["parameters_fingerprint"],
                "certificate_fingerprint":ready.certificate_fingerprint(),"program_fingerprint":ready.program_fingerprint(),
                "proof_fingerprint":ready.proof_fingerprint()}},
        "specification":{"study":input["study"],"runtime_generation_fingerprint":"d".repeat(64),
            "dataset_snapshot_fingerprint":input["snapshot"],"revision":{"revision_fingerprint":input["revision"]},
            "candidate":{"expression":input["expression"]["canonical"],"graph_fingerprint":input["graph"]},
            "target_expression":{"fingerprint":target.fingerprint(),"canonical":target.canonical(),"horizon_bars":input["forecast_bars"]}}
    });
    let subject =
        AuthenticatedSubject::from_authenticated_identity(published.owner_subject_id()).unwrap();
    let binding = frozen_binding(&subject, "test", run, &prepared).unwrap();
    crate::storage::publication::assert_research_history(&binding, input);
    let (_, pin) = encode_binding(&binding).unwrap();
    let candidate = crate::publication::research_roundtrip(&binding, axis, members);
    assert_eq!(candidate.binding_fingerprint, pin);
    assert_eq!(candidate.members.len(), 4);
    let times = input["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row[0].as_i64().unwrap())
        .collect();
    if input["warmup"] == 4 && input["forecast_bars"] == 1 {
        let mut changed = binding.clone();
        for invalid in [Value::Null, json!("OTHER")] {
            changed["market"]["manifest"]["provenance"][1]["source_metadata"]["sealed_input"]["scope"]
                ["market"] = invalid;
            assert!(
                crate::publication::describe(
                    &changed,
                    &candidate.members,
                    candidate.inventory.fingerprint()
                )
                .is_err()
            );
        }
    }
    let study = crate::publication::project(&binding, &candidate.members, &times).unwrap();
    assert_eq!(study.values.len(), 4320);
    for row in members["CALCULATION_VALUES"].as_array().unwrap() {
        assert_eq!(
            study.values[&row["timestamp_ns"].as_i64().unwrap()],
            row["feature"]
        );
    }
    for (index, role) in ["DEVELOPMENT", "OUT_OF_SAMPLE"].iter().enumerate() {
        let sample = &study.summary["samples"][index];
        assert_eq!(sample["role"], *role);
        assert_eq!(
            sample["complete_pairs"],
            members["STATISTICS"][index]["diagnostics"]["complete_pairs"]
                .as_u64()
                .unwrap()
                .to_string()
        );
        for key in ["pearson", "spearman"] {
            assert_eq!(
                sample[key],
                members["STATISTICS"][index][key]["point"]["decimal_value"]
            );
        }
    }
    let mut signals = crate::publication::describe(
        &binding,
        &candidate.members,
        candidate.inventory.fingerprint(),
    )
    .unwrap();
    assert_eq!(
        signals.info["publication_fingerprint"],
        candidate.inventory.fingerprint()
    );
    assert_eq!(signals.info["run_id"], run);
    signals.effective_parameters = crate::factor_build::certificate_parameters(
        &binding["factor_bindings"][0],
        &binding["authoring_generation"],
        [
            ready.revision_fingerprint(),
            ready.program_fingerprint(),
            ready.source_sha256(),
            ready.parameters_fingerprint(),
        ],
        &build.certificate.payload,
        &build.parameters.payload,
    );
    assert!(signals.effective_parameters.is_some());
    (study, signals)
}

// 直接用三日官方收盘价和次分钟收益独立核算。每段最后一个信号保留，收益不跨段。
fn verify_analysis(profile: &crate::publication::Signals, perpetual: bool, period: usize) {
    let report = crate::admission::report::analysis(profile).unwrap();
    crate::http::assert_study_response(&report);
    assert_eq!(report["publication"], profile.info);
    let (cuts, oos, transitions, acf, spread) = match (perpetual, period) {
        (false, 5) => (
            ["51717.932", "52496.334", "53550.084", "56479.31"],
            [2024, 130, 4, 0, 0],
            [56, 4],
            ["0.999831581635", "0.999814200032"],
            "-0.000327713169",
        ),
        (false, 20) => (
            ["51726.073", "52439.081", "53403.6555", "56426.9545"],
            [2018, 133, 0, 0, 0],
            [28, 2],
            ["0.999960601284", "0.999968083059"],
            "-0.000272541315",
        ),
        (true, 5) => (
            ["51693.7", "52473.26", "53523.66", "56451.24"],
            [2024, 131, 3, 0, 0],
            [54, 6],
            ["0.999831577807", "0.999811633675"],
            "-0.000322278197",
        ),
        (true, 20) => (
            ["51699.745", "52412.14", "53377.845", "56403.815"],
            [2017, 134, 0, 0, 0],
            [28, 2],
            ["0.999960478589", "0.999967866638"],
            "-0.00025943862",
        ),
        _ => unreachable!(),
    };
    assert_eq!(report["boundaries"], json!(cuts));
    let dev = if period == 5 {
        [432, 432, 431, 432, 431]
    } else {
        [430; 5]
    };
    for (i, counts) in [dev, oos].into_iter().enumerate() {
        let sample = &report["samples"][i];
        assert_eq!(sample["transitions"], transitions[i].to_string());
        assert_eq!(sample["autocorrelation"]["decimal_value"], acf[i]);
        assert_eq!(
            sample["adjacent_pairs"],
            (counts.iter().sum::<i32>() - 1).to_string()
        );
        for (j, n) in counts.into_iter().enumerate() {
            let bucket = &sample["buckets"][j];
            assert_eq!(bucket["signal_count"], n.to_string());
            assert_eq!(
                bucket["complete_pairs"],
                (n - i32::from(j == 0)).to_string()
            );
            assert_eq!(bucket["mean_return"].is_null(), n == 0);
        }
    }
    let sample = &report["samples"][0];
    assert_eq!(sample["spread"], spread);
    assert!(report["samples"][1]["spread"].is_null());
    if perpetual && period == 5 {
        assert_eq!(sample["buckets"][0]["mean_return"], "0.000189716897");
        assert_eq!(sample["buckets"][4]["mean_return"], "-0.000132561299");
    }
}

// 独立从官方收盘价核算，三列分别是完整配对均值、Pearson 和 Spearman。
// 先提交 15 分钟再提交 5 分钟，检查周期按数值排列，变化量始终相对最短周期。
fn verify_outcomes(profiles: &mut [crate::publication::Signals], perpetual: bool) {
    use crate::admission::report::{compare_research as compare, decay};
    let expected = if perpetual {
        [
            [
                ["-0.000064809279", "-0.034307575449", "-0.028322143833"],
                ["-0.000075163194", "-0.033259932912", "-0.051896483537"],
            ],
            [
                ["-0.00032514942", "-0.077355745635", "-0.068272740635"],
                ["-0.000376574697", "-0.068780763966", "-0.1008902913"],
            ],
            [
                ["-0.000979920605", "-0.127962990816", "-0.138090949473"],
                ["-0.00117025217", "-0.115185939298", "-0.170886199248"],
            ],
        ]
    } else {
        [
            [
                ["-0.0000649053", "-0.034430787425", "-0.028945082369"],
                ["-0.000075260648", "-0.033264985267", "-0.052877405099"],
            ],
            [
                ["-0.000325445243", "-0.077455538776", "-0.068031527888"],
                ["-0.000376955028", "-0.068735547455", "-0.10063047813"],
            ],
            [
                ["-0.000981157993", "-0.127813363675", "-0.137625593562"],
                ["-0.001171215394", "-0.115213720131", "-0.170753574933"],
            ],
        ]
    };
    let result = decay(&profiles[..3]).unwrap();
    crate::http::assert_study_response(&result);
    assert_eq!(result["baseline_run_id"], profiles[0].info["run_id"]);
    let horizons = &result["horizons"];
    for (i, h) in [1, 5, 15].into_iter().enumerate() {
        let outcome = &horizons[i];
        assert_eq!(outcome["publication"]["horizon_bars"], h.to_string());
        assert_eq!(outcome["boundaries"], horizons[0]["boundaries"]);
        for (j, [mean, pearson, spearman]) in expected[i].into_iter().enumerate() {
            let sample = &outcome["samples"][j];
            assert_eq!(sample["complete_pairs"], (2158 - h).to_string());
            assert_eq!(sample["boundary_exclusions"], h.to_string());
            assert_eq!(sample["mean_return"], mean);
            assert_eq!(sample["pearson"]["point"]["decimal_value"], pearson);
            assert_eq!(sample["spearman"]["point"]["decimal_value"], spearman);
            assert_eq!(
                sample["pearson"]["interval"]["status"],
                if i == 0 {
                    "AVAILABLE"
                } else {
                    "TAIL_RESOLUTION"
                }
            );
            assert_eq!(sample["pearson"]["interval"]["lower"].is_null(), i != 0);
            assert_eq!(sample["change"].is_null(), i == 0);
            assert_eq!(sample["spread"].is_null(), j == 1);
            if i != 0 && j == 1 {
                assert!(sample["change"]["spread"].is_null());
            }
        }
        assert_eq!(
            outcome["samples"][0]["buckets"][0]["complete_pairs"],
            (432 - h).to_string()
        );
    }
    assert_eq!(
        horizons[1]["samples"][0]["change"]["spread"],
        if perpetual {
            "-0.001041304747"
        } else {
            "-0.001045873783"
        }
    );
    assert_eq!(
        horizons[2]["samples"][1]["change"]["spearman"],
        if perpetual {
            "-0.118989715711"
        } else {
            "-0.117876169834"
        }
    );
    let same = compare(&profiles[2], &profiles[3]).unwrap();
    crate::http::assert_study_response(&same);
    assert_eq!(
        same["definition_differences"],
        json!(["factor_revision_fingerprint", "graph_fingerprint"])
    );
    assert_eq!(same["changed_parameters"], json!([]));
    assert!(profiles[2].values.same_signals(&profiles[3].values));
    assert!(profiles[2].values.same_return_sample(&profiles[3].values));
    assert_eq!(same["comparable"], true);
    assert_eq!(same["right"]["samples"][0]["change"]["pearson"], "0");
    let different = compare(&profiles[0], &profiles[4]).unwrap();
    crate::http::assert_study_response(&different);
    assert_eq!(different["changed_parameters"], json!(["period"]));
    assert_eq!(
        different["left_effective_parameters_json"],
        r#"{"period":5}"#
    );
    assert_eq!(
        different["right_effective_parameters_json"],
        r#"{"period":20}"#
    );
    assert_eq!(
        different["input_differences"],
        json!(["warmup_rows", "samples", "sampling"])
    );
    assert_eq!(different["comparable"], false);
    assert!(different["right"]["samples"][0]["change"].is_null());
    let changed = compare(&profiles[0], &profiles[1]).unwrap();
    assert_eq!(
        changed["input_differences"],
        json!(["horizon_bars", "sampling"])
    );
    assert!(matches!(decay(&profiles[2..4]), Err(Error::Invalid)));
    assert!(matches!(decay(&profiles[3..]), Err(Error::Conflict)));
    let original = profiles[1].revisions[1].0.clone();
    profiles[1].revisions[1].0 = "f".repeat(64);
    assert!(matches!(decay(&profiles[..3]), Err(Error::Conflict)));
    profiles[1].revisions[1].0 = original;
    profiles[3].effective_parameters = None;
    assert!(matches!(
        compare(&profiles[2], &profiles[3]),
        Err(Error::MissingEvidence)
    ));
}

fn verify_correlations(profiles: &mut [crate::publication::Signals], perpetual: bool) {
    use crate::admission::report::correlations;
    let result = correlations(profiles).unwrap();
    crate::http::assert_study_response(&result);
    assert_eq!(
        result["publications"],
        json!([profiles[0].info, profiles[1].info])
    );
    let pair = &result["pairs"][0];
    assert_eq!(pair["left_run_id"], profiles[0].info["run_id"]);
    assert_eq!(pair["right_run_id"], profiles[1].info["run_id"]);
    assert_eq!(pair["input_differences"], json!([]));
    let expected = if perpetual {
        [
            ["0.996798263096", "0.989207281004"],
            ["0.997249757203", "0.987724162399"],
        ]
    } else {
        [
            ["0.996802011325", "0.989202597384"],
            ["0.997273978327", "0.987912694739"],
        ]
    };
    for (i, [pearson, spearman]) in expected.into_iter().enumerate() {
        let sample = &pair["samples"][i];
        assert_eq!(sample["complete_pairs"], ["2143", "2151"][i]);
        assert_eq!(sample["pearson"]["decimal_value"], pearson);
        assert_eq!(sample["spearman"]["decimal_value"], spearman);
    }
    profiles[1].revisions[1].0 = "e".repeat(64);
    let changed = correlations(profiles).unwrap();
    crate::http::assert_study_response(&changed);
    assert_eq!(changed["pairs"][0]["input_differences"], json!(["sources"]));
    assert_eq!(changed["pairs"][0]["samples"], json!([]));
    profiles[1].info["instrument_id"] = json!("other");
    profiles[1].info["start_ns"] = json!("0");
    let changed = correlations(profiles).unwrap();
    assert_eq!(
        changed["pairs"][0]["input_differences"],
        json!(["instrument_id", "window", "sources"])
    );
    assert_eq!(changed["pairs"][0]["samples"], json!([]));
}

#[tokio::test]
async fn three_official_days_keep_one_warmup_and_cross_midnight_labels() {
    let source = include_str!("../../../examples/tb-lib/indicator/sma.json");
    // 模拟同一因子的新修订。默认周期进入图的来源指纹，显式覆盖后信号和收益保持一致。
    let revised = source.replace("\"default\": 30", "\"default\": 15");
    assert_ne!(revised, source);
    for perpetual in [false, true] {
        let days = research_days(perpetual);
        let mut by_alias = BTreeMap::new();
        let mut profiles = Vec::new();
        use crate::admission::strategy_view::tests::{FAST, SLOW};
        for (period, horizon, run, source) in [
            (5_usize, 1, FAST, source),
            (5, 15, "81c335e6-361d-48dd-9b72-34e4c1a969ce", source),
            (5, 5, "32fe4f6f-df83-4134-8858-51a9036d5295", source),
            (
                5,
                5,
                "e0a577e2-935e-46b9-9674-627ca81536be",
                revised.as_str(),
            ),
            (20, 1, SLOW, source),
        ] {
            let published = PublishedFactor::test_publication("sma", source);
            let warmup = period - 1;
            let dataset =
                crate::research_dataset::materialize_test_days(days.clone(), warmup, horizon).await;
            let (instrument, rows) = execution::panel_rows(&dataset, &["close"]).unwrap();
            if period == 5 && horizon == 1 {
                let (_, ohlc) =
                    execution::panel_rows(&dataset, &["open", "high", "low", "close"]).unwrap();
                for ((bar, single), row) in days.iter().flatten().zip(&rows).zip(ohlc) {
                    assert_eq!(row[0], single[0]);
                    assert_eq!(row[4], single[1]);
                    for (index, price) in [(1, bar.open()), (2, bar.high()), (3, bar.low())] {
                        assert_eq!(
                            row[index].as_str().unwrap().parse::<BigDecimal>().unwrap(),
                            *price.value().as_big_decimal()
                        );
                    }
                }
            }
            for (original, row) in days.iter().flatten().zip(&rows) {
                assert_eq!(original.instrument_id().to_string(), instrument);
                assert_eq!(
                    original.bar_end().timestamp().total_nanoseconds(),
                    i128::from(row[0].as_i64().unwrap())
                );
                assert_eq!(
                    original.close().value().as_big_decimal(),
                    &row[1].as_str().unwrap().parse::<BigDecimal>().unwrap()
                );
            }
            let request = request_for(&dataset, period, horizon, &rows);
            let plan = PreparedBuild::new(&"a".repeat(64), &published, source, &request.parameters)
                .unwrap();
            plan.certify().unwrap();
            let original = &request.input;
            let input = json!({
                "instrument":instrument,"rows":rows,"warmup":warmup,
                "snapshot":dataset.snapshot_fingerprint(),"revision":published.revision_fingerprint(),
                "expression":execution::expression_input(&plan,&published,&original["parameters"]),
                "graph":plan.expression().fingerprint(),
                "observations_start_ns":original["observations_start_ns"],
                "observations_end_ns":original["observations_end_ns"],
                "forecast_bars":horizon,"sampling":original["sampling"],"study":study_for(original).unwrap().to_record()
            });
            let result = research::compute(&input).unwrap();
            let pairs = result
                .samples()
                .each_ref()
                .map(|sample| sample.diagnostics().complete_pairs);
            assert_eq!(
                pairs,
                if period == 5 {
                    [2158 - horizon; 2]
                } else {
                    [2149, 2150]
                }
            );
            let mut members = result.into_members();
            for sample in members["STATISTICS"].as_array().unwrap() {
                for metric in ["pearson", "spearman"] {
                    assert_eq!(sample[metric]["point"]["status"], "VALID");
                    assert_eq!(
                        sample[metric]["interval"]["status"],
                        if period == 5 && horizon == 1 {
                            "AVAILABLE"
                        } else {
                            "TAIL_RESOLUTION"
                        }
                    );
                }
            }
            verify_values(&input, &members, period);
            let replay = research::compute(&input).unwrap();
            replay.verify_members(&members).unwrap();
            let (study, signals) =
                verify_publication(&dataset, &input, &members, &published, &plan, run);
            if horizon == 1 {
                verify_analysis(&signals, perpetual, period);
            }
            profiles.push(signals);
            if horizon == 1 {
                let alias = if period == 5 { "fast" } else { "slow" };
                by_alias.insert(alias, study);
            }
            eprintln!(
                "{instrument} SMA{period} horizon={horizon} rows=4320 pairs={pairs:?} members={}",
                digest(&members).unwrap()
            );
            members["CALCULATION_VALUES"][1439]["target"] = Value::Null;
            assert!(replay.verify_members(&members).is_err());
        }
        verify_outcomes(&mut profiles, perpetual);
        profiles.drain(1..4);
        let handoff = crate::admission::report::verify_blend(&mut profiles, perpetual);
        verify_correlations(&mut profiles, perpetual);
        let closes = days
            .iter()
            .flatten()
            .map(|bar| bar.close().value().as_big_decimal().clone())
            .collect::<Vec<_>>();
        crate::admission::strategy_view::tests::verify_event_handoff(
            &closes, by_alias, &handoff, perpetual,
        );
    }
}
