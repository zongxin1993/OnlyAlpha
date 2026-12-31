//! 只读组合只引用原发布。按别名固定顺序与权重，不生成可发布的因子、策略或回测资格。
use super::*;
use crate::admission::{
    strategy::is_average,
    strategy_view::{self, View},
};
use onlyalpha_runtime::research::time_series::Descriptive;
use publication::Signals;

const METHOD: &str = "TIME_SERIES_FACTOR_BLEND_V1";

pub(in crate::admission) fn blend_configuration_fingerprint(entries: &Value) -> Result<String> {
    Ok(canonical(&json!([METHOD, entries]))?.1)
}

pub(in crate::admission) fn validate_blend_components(components: &Value) -> Result<()> {
    parse(&json!({"components":components}), false).map(|_| ())
}

pub(in crate::admission) async fn verified_blend(
    settings: &PostgresSettings,
    subject: &AuthenticatedSubject,
    components: &Value,
    manager: &MemoryManager,
) -> std::result::Result<Value, Value> {
    if !subject.requires_source_check() {
        return Err(admission_error(Error::Denied));
    }
    let body = json!({"components":components});
    let (recipe, runs) = parse(&body, false).map_err(admission_error)?;
    signals::read(
        settings,
        subject,
        signals::Method::Configuration(recipe),
        &runs,
        manager,
    )
    .await
}

struct Target<'a> {
    origin: Value,
    configuration: &'a str,
}

pub(super) struct Recipe<'a> {
    // 与传给逐份核验入口的发布引用保持同一顺序。
    weights: BTreeMap<&'a str, &'a str>,
    target: Option<Target<'a>>,
}

pub(super) fn parse(body: &Value, compare: bool) -> Result<(Recipe<'_>, Vec<Reference<'_>>)> {
    let target = if compare {
        exact_fields(
            body,
            &[
                "strategy_id",
                "strategy_revision_fingerprint",
                "configuration_fingerprint",
                "components",
            ],
        )?;
        let origin = json!({"strategy_id":body["strategy_id"],"strategy_revision_fingerprint":body["strategy_revision_fingerprint"]});
        strategy_view::validate_strategy_query(&origin, false)?;
        Some(Target {
            origin,
            configuration: pin(&body["configuration_fingerprint"])?,
        })
    } else {
        exact_fields(body, &["components"])?;
        None
    };
    let items = body["components"]
        .as_array()
        .filter(|items| (2..=8).contains(&items.len()))
        .ok_or(Error::Invalid)?;
    let mut ordered = BTreeMap::new();
    let mut seen = BTreeSet::new();
    for item in items {
        exact_fields(
            item,
            &["alias", "weight", "run_id", "publication_fingerprint"],
        )?;
        let alias = text(&item["alias"])?;
        let weight = text(&item["weight"])?;
        let reference = identity(item)?;
        if !onlyalpha_strategy::weighted::valid_alias(alias)
            || !seen.insert(reference.run.as_str().to_owned())
            || ordered.insert(alias, (weight, reference)).is_some()
        {
            return Err(Error::Invalid);
        }
    }
    let (weights, runs): (BTreeMap<_, _>, _) =
        ordered.into_iter().map(|(a, (w, r))| ((a, w), r)).unzip();
    Descriptive::validate_weights(&weights.values().copied().collect::<Vec<_>>())
        .map_err(|_| Error::Invalid)?;
    Ok((Recipe { weights, target }, runs))
}

impl Recipe<'_> {
    pub(super) async fn read(
        self,
        settings: &PostgresSettings,
        subject: &AuthenticatedSubject,
        studies: &[Signals],
    ) -> Result<Value> {
        let Some(target) = &self.target else {
            return self.report(studies);
        };
        let view = strategy_view::lookup(settings, subject, &target.origin, false).await?;
        self.link(studies, &view, target)
    }

    pub(super) fn configuration(&self, studies: &[Signals]) -> Result<Value> {
        // 与研究分析核对同一组共同样本及标签。持久化只保留身份，统计结果仍由原发布派生。
        let mut report = self.report(studies)?;
        let mut entries = report["components"].take();
        for item in entries.as_array_mut().ok_or(Error::Corrupt)? {
            item.as_object_mut()
                .ok_or(Error::Corrupt)?
                .remove("analysis")
                .ok_or(Error::Corrupt)?;
        }
        Ok(
            json!({"configuration_fingerprint":report["configuration_fingerprint"],"components":entries,
            "market":studies[0].market_kind,"instrument_id":studies[0].info["instrument_id"]}),
        )
    }

    fn report(&self, studies: &[Signals]) -> Result<Value> {
        let first = studies.first().ok_or(Error::Corrupt)?;
        if self.weights.len() != studies.len() {
            return Err(Error::Corrupt);
        }
        let mut inputs = Vec::new();
        let mut components = Vec::new();
        for ((alias, weight), study) in self.weights.iter().zip(studies) {
            if !outcomes::market_differences(first, study).is_empty()
                || first.plan["horizon_bars"] != study.plan["horizon_bars"]
            {
                return Err(Error::Conflict);
            }
            if study.market_kind != first.market_kind {
                return Err(Error::Corrupt);
            }
            inputs.push((&study.values, *weight));
            components.push(json!({"alias":alias,"weight":weight,"publication":study.info}));
        }
        // 配置固定原发布、身份和方法，不含展示精度下的统计结果。
        let fingerprint = blend_configuration_fingerprint(&json!(components))?;
        let mut analysis = Descriptive::blend(&inputs).map_err(|e| match e.0.as_str() {
            "RESEARCH_TIME_SERIES_AXIS" => Error::Conflict,
            // 同一行情、同一周期出现不同标签，不能以普通输入差异掩盖原件不一致。
            _ => Error::Corrupt,
        })?;
        let members = analysis["components"]
            .as_array_mut()
            .filter(|v| v.len() == components.len())
            .ok_or(Error::Corrupt)?;
        for (entry, member) in components.iter_mut().zip(members) {
            entry["analysis"] = member.take();
        }
        Ok(
            json!({"method":METHOD,"configuration_fingerprint":fingerprint,
            "combination":analysis["combination"],"components":components}),
        )
    }

    fn link(&self, studies: &[Signals], view: &View, target: &Target<'_>) -> Result<Value> {
        let report = self.report(studies)?;
        if report["configuration_fingerprint"] != target.configuration {
            return Err(Error::Conflict);
        }
        let mut differences = Vec::new();
        let mut comparisons = json!([]);
        let mut handoff = target.origin.clone();
        let instrument = text(&studies[0].info["instrument_id"])?;
        if !view.matches_market(&studies[0].market_kind, instrument)? {
            differences.push("market");
        }
        let expected = if let Some(blend) = &view.blend {
            if blend["configuration_fingerprint"] != target.configuration {
                differences.push("configuration");
            }
            Some(blend["weights"].clone())
        } else if is_average(&view.entry) {
            Some(json!({"fast":"0.5","slow":"-0.5"}))
        } else {
            None
        };
        if let Some(expected) = expected {
            let aliases = expected.as_object().ok_or(Error::Corrupt)?;
            if aliases.len() != self.weights.len()
                || !self
                    .weights
                    .keys()
                    .all(|&alias| aliases.contains_key(alias))
            {
                differences.push("aliases");
            } else {
                if expected != json!(self.weights) {
                    differences.push("weights");
                }
                let mut results = BTreeMap::new();
                let mut research = Vec::new();
                for (&alias, study) in self.weights.keys().zip(studies) {
                    let reference = identity(&study.info)?;
                    research.push(json!({"alias":alias,"run_id":reference.run.as_str(),"publication_fingerprint":reference.fingerprint}));
                    let original = strategy_view::Reference {
                        run: reference.run,
                        publication: reference.fingerprint,
                    };
                    results.insert(alias, (original, study.identity.clone()));
                }
                let mut checked = view.compare(&target.origin, results)?;
                if checked["all_matched"] != true {
                    differences.push("bindings");
                }
                comparisons = checked["comparisons"].take();
                handoff["research"] = Value::Array(research);
            }
        } else {
            differences.push("entry_point");
        }
        Ok(
            json!({"strategy_id":target.origin["strategy_id"], "strategy_revision_fingerprint":target.origin["strategy_revision_fingerprint"],
            "configuration_fingerprint":target.configuration,"entry_point":view.entry,
            "comparisons":comparisons,"differences":differences,"all_matched":differences.is_empty(),
            "handoff":differences.is_empty().then_some(handoff)}),
        )
    }
}

#[cfg(test)]
pub(in crate::admission) use tests::verify_blend;

#[cfg(test)]
mod tests {
    use super::*;

    fn query(profiles: &[Signals]) -> Value {
        let mut rows = Vec::new();
        for (study, (alias, weight)) in profiles.iter().zip([("fast", "0.5"), ("slow", "-0.5")]) {
            rows.push(json!({"alias":alias,"weight":weight,"run_id":study.info["run_id"],"publication_fingerprint":study.info["publication_fingerprint"]}));
        }
        json!({"components":rows})
    }

    #[test]
    fn configuration_binds_distinct_publications_and_exact_nonzero_weights() {
        use strategy_view::tests::{FAST, SLOW};
        let base = json!({"components":[
            {"alias":"slow","weight":"-0.5","run_id":SLOW,"publication_fingerprint":"1".repeat(64)},
            {"alias":"fast","weight":"0.5","run_id":FAST,"publication_fingerprint":"2".repeat(64)}
        ]});
        let (recipe, refs) = parse(&base, false).unwrap();
        assert_eq!(recipe.weights["fast"], "0.5");
        assert_eq!(refs[0].run.as_str(), FAST);
        assert_eq!(refs[1].run.as_str(), SLOW);
        let valid = |body: &Value| validate_report_query("research_blend", body).is_ok();
        assert!(valid(&base));
        for (key, value) in [
            ("weight", json!("0.500000000000000001")),
            ("weight", json!("0.50")),
            ("weight", json!("0")),
            ("weight", json!(1)),
            ("weight", json!("+0.5")),
            ("alias", json!("slow")),
            ("alias", json!("")),
            ("alias", json!("5fast")),
            ("alias", json!("a".repeat(33))),
            ("alias", json!("f.ast")),
            ("alias", json!("α")),
            ("run_id", json!(SLOW)),
            ("publication_fingerprint", json!("latest")),
            ("owner", json!("other")),
        ] {
            let mut body = base.clone();
            body["components"][1][key] = value;
            assert!(!valid(&body), "{body}");
        }
        let mut full = base.clone();
        full["components"] = json!((0..9).map(|i|json!({"alias":format!("_s{i}"),"weight":"0.125",
            "run_id":format!("31e4d89f-f714-4c68-9fe7-0c453ee347b{i}"),"publication_fingerprint":"3".repeat(64)})).collect::<Vec<_>>());
        assert!(!valid(&full));
        full["components"].as_array_mut().unwrap().pop();
        assert!(valid(&full));
        let check = |body: &Value| validate_report_query("compare_strategy_blend", body).is_ok();
        assert!(!check(&base));
        full["strategy_id"] = json!("private.strategy.mean");
        full["strategy_revision_fingerprint"] = json!("e".repeat(64));
        full["configuration_fingerprint"] = json!("d".repeat(64));
        assert!(check(&full));
        assert!(!valid(&full));
        for key in [
            "strategy_id",
            "strategy_revision_fingerprint",
            "configuration_fingerprint",
            "components",
        ] {
            let mut wrong = full.clone();
            wrong[key] = json!("latest");
            assert!(!check(&wrong));
        }
    }

    // 日档收盘价独立核算 SMA5、SMA20、次分钟收益及并列平均秩。两份研究分界相差 7 根。
    fn golden(report: &Value, perpetual: bool) {
        let (cuts, expected, singles) = if perpetual {
            (
                ["-78.265", "-39.98", "-0.275", "42.365"],
                [
                    [
                        "-0.020766330401",
                        "-0.019121947308",
                        "-0.000109208463",
                        "427",
                        "0.97892487003",
                    ],
                    [
                        "-0.098754626746",
                        "-0.046114682467",
                        "-0.000291062595",
                        "474",
                        "0.972327863956",
                    ],
                ],
                [
                    ["-0.035344794417", "-0.033434832046"],
                    ["-0.033602012514", "-0.026054743627"],
                ],
            )
        } else {
            (
                ["-78.317", "-40.084", "0.062", "42.41575"],
                [
                    [
                        "-0.021600504723",
                        "-0.018831151435",
                        "-0.000111506304",
                        "422",
                        "0.978893478638",
                    ],
                    [
                        "-0.097302177096",
                        "-0.045493042711",
                        "-0.000313713454",
                        "475",
                        "0.972497888178",
                    ],
                ],
                [
                    ["-0.035463345415", "-0.033451405193"],
                    ["-0.033654787983", "-0.026210442577"],
                ],
            )
        };
        let combined = &report["combination"];
        assert_eq!(combined["boundaries"], json!(cuts));
        for (i, [pearson, spearman, spread, transitions, acf]) in expected.into_iter().enumerate() {
            let sample = &combined["samples"][i];
            assert_eq!(sample["signal_count"], ["2143", "2151"][i]);
            assert_eq!(sample["complete_pairs"], ["2142", "2150"][i]);
            assert_eq!(sample["boundary_exclusions"], "1");
            assert_eq!(sample["pearson"]["decimal_value"], pearson);
            assert_eq!(sample["spearman"]["decimal_value"], spearman);
            assert_eq!(sample["spread"], spread);
            assert_eq!(sample["transitions"], transitions);
            assert_eq!(sample["autocorrelation"]["decimal_value"], acf);
            for (j, values) in singles.iter().enumerate() {
                let original = &report["components"][j]["analysis"]["samples"][i];
                assert_eq!(original["pearson"]["decimal_value"], values[i]);
                for key in [
                    "role",
                    "start_ns",
                    "end_ns",
                    "signal_count",
                    "complete_pairs",
                    "mean_return",
                ] {
                    assert_eq!(sample[key], original[key]);
                }
            }
        }
    }

    pub(in crate::admission) fn verify_blend(studies: &mut [Signals], perpetual: bool) -> Value {
        let body = query(studies);
        let summarize = |q: &Value, inputs: &[Signals]| parse(q, false).unwrap().0.report(inputs);
        let report = summarize(&body, studies).unwrap();
        let config = parse(&body, false)
            .unwrap()
            .0
            .configuration(studies)
            .unwrap();
        crate::admission::blend::verify_official(&config);
        crate::http::assert_blend_response(&report, false);
        golden(&report, perpetual);
        let mut reordered = body.clone();
        reordered["components"].as_array_mut().unwrap().reverse();
        assert_eq!(summarize(&reordered, studies).unwrap(), report);
        let old = studies[1].revisions[1].0.clone();
        studies[1].revisions[1].0 = "e".repeat(64);
        assert_eq!(summarize(&body, studies), Err(Error::Conflict));
        studies[1].revisions[1].0 = old;
        studies[1].plan["horizon_bars"] = json!(5);
        assert_eq!(summarize(&body, studies), Err(Error::Conflict));
        studies[1].plan["horizon_bars"] = json!(1);

        let (subject, record, factors) = strategy_view::tests::strategy_fixture();
        let view = strategy_view::resolve(&subject, &record, factors).unwrap();
        let check_view = |view: &View, q: &Value, pin: &Value, inputs: &[Signals]| {
            let mut args = q.clone();
            args["strategy_id"] = json!("private.strategy.mean");
            args["strategy_revision_fingerprint"] = json!("e".repeat(64));
            args["configuration_fingerprint"] = pin.clone();
            let (recipe, _) = parse(&args, true).unwrap();
            recipe.link(inputs, view, recipe.target.as_ref().unwrap())
        };
        let compare =
            |q: &Value, pin: &Value, inputs: &[Signals]| check_view(&view, q, pin, inputs);
        let fingerprint = &report["configuration_fingerprint"];
        // 同一份研究经冻结权重入口衔接，不再把永续组合当成定时策略。
        let (_, mut pinned, publications) = strategy_view::tests::strategy_fixture();
        let callback = &mut pinned["callback"];
        callback["entry_point"] = json!(if perpetual {
            crate::admission::USDM_BLEND_ENTRY
        } else {
            crate::admission::SPOT_BLEND_ENTRY
        });
        let input = crate::admission::strategy::market_input(
            callback["entry_point"].as_str().unwrap(),
            &studies[0].market_kind,
            studies[0].info["instrument_id"].as_str().unwrap(),
        )
        .unwrap();
        callback["definition"]["universe_sha256"] = json!(input.universe_sha256);
        callback["definition"]["calendar_version"] = json!(input.calendar_version);
        callback["blend_id"] = json!("private.blend.sma");
        callback["blend_revision_fingerprint"] = json!("3".repeat(64));
        callback["configuration_fingerprint"] = fingerprint.clone();
        let params = &mut callback["definition"]["params"];
        if perpetual {
            params["quantity"] = params
                .as_object_mut()
                .unwrap()
                .remove("target_quantity")
                .unwrap();
        }
        params["weight_q18_fast"] = json!({"integer":500_000_000_000_000_000i64});
        params["weight_q18_slow"] = json!({"integer":-500_000_000_000_000_000i64});
        // 两市场各自的双均线也能绑定同一方向的研究，跨市场仍会被拒绝。
        let (_, means, assets) = strategy_view::tests::average_fixture(perpetual);
        let average = strategy_view::resolve(&subject, &means, assets).unwrap();
        let paired = check_view(&average, &body, fingerprint, studies).unwrap();
        assert_eq!(paired["all_matched"], true);
        assert_eq!(paired["handoff"]["research"].as_array().unwrap().len(), 2);
        let mut weighted = strategy_view::resolve(&subject, &pinned, publications).unwrap();
        let matched = check_view(&weighted, &body, fingerprint, studies).unwrap();
        crate::http::assert_blend_response(&matched, true);
        assert_eq!(matched["all_matched"], true);
        assert_eq!(matched["handoff"]["research"].as_array().unwrap().len(), 2);
        weighted.blend.as_mut().unwrap()["configuration_fingerprint"] = json!("4".repeat(64));
        let changed = check_view(&weighted, &body, fingerprint, studies).unwrap();
        assert_eq!(changed["differences"], json!(["configuration"]));
        assert!(changed["handoff"].is_null());
        let response = compare(&body, fingerprint, studies).unwrap();
        crate::http::assert_blend_response(&response, true);
        assert_eq!(response["all_matched"], !perpetual);
        assert_eq!(response["handoff"].is_null(), perpetual);
        // 永续改用现货名不能跨市场，现货换成另一个合法标的也不能沿用同一策略。
        let original = studies[0].info["instrument_id"].clone();
        for study in studies.iter_mut() {
            study.info["instrument_id"] = json!(if perpetual {
                "BTCUSDT.BINANCE"
            } else {
                "ETHUSDT.BINANCE"
            });
        }
        let renamed = summarize(&body, studies).unwrap();
        let mismatch = compare(&body, &renamed["configuration_fingerprint"], studies).unwrap();
        assert_eq!(mismatch["differences"], json!(["market"]));
        assert_eq!(mismatch["all_matched"], false);
        assert!(mismatch["handoff"].is_null());
        for study in studies.iter_mut() {
            study.info["instrument_id"] = original.clone();
        }
        if perpetual {
            assert_eq!(response["differences"], json!(["market"]));
        } else {
            for (i, study) in studies.iter().enumerate() {
                let reference = &response["handoff"]["research"][i];
                assert_eq!(reference["run_id"], study.info["run_id"]);
                assert_eq!(
                    reference["publication_fingerprint"],
                    study.info["publication_fingerprint"]
                );
            }

            let mut opposite = body.clone();
            opposite["components"][0]["weight"] = json!("-0.5");
            opposite["components"][1]["weight"] = json!("0.5");
            assert_eq!(
                compare(&opposite, fingerprint, studies),
                Err(Error::Conflict)
            );
            let check = |q: &Value, inputs: &[Signals], cause: &str| {
                let other = summarize(q, inputs).unwrap();
                assert_ne!(other["configuration_fingerprint"], *fingerprint);
                let result = compare(q, &other["configuration_fingerprint"], inputs).unwrap();
                assert_eq!(result["differences"], json!([cause]));
                assert!(result["handoff"].is_null());
                result
            };
            check(&opposite, studies, "weights");
            let mut other = body.clone();
            other["components"][0]["alias"] = json!("quick");
            check(&other, studies, "aliases");
            studies.swap(0, 1);
            let mismatched = check(&query(studies), studies, "bindings");
            assert_eq!(mismatched["comparisons"][0]["same_factor"], true);
            assert_eq!(mismatched["comparisons"][0]["same_parameters"], false);
            assert_eq!(mismatched["comparisons"][0]["same_graph"], false);
            studies.swap(0, 1);
        }
        paired["handoff"].clone()
    }
}
