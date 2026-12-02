use crate::factor_expr::FactorBindingRequest;
use crate::factor_expr::FactorParameter::{Decimal as ExactDecimal, Integer};
use crate::factor_expr::{DagState, FactorAsset, FactorExpr, PanelDagState, TargetExpr};
use bigdecimal::BigDecimal as Decimal;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[path = "support/talib_assets.rs"]
mod assets;
use assets::{
    asset, asset_request, bbands, bbands_dependencies, bbands_request, bind_bbands,
    bind_standalone, ma_dependencies,
};

type Inputs = BTreeMap<String, Vec<Option<Decimal>>>;

fn prices(values: &[&str]) -> Inputs {
    BTreeMap::from([(
        "close".to_owned(),
        values
            .iter()
            .map(|value| (*value != "_").then(|| value.parse().unwrap()))
            .collect(),
    )])
}

fn assert_series(expr: &FactorExpr, price: Inputs, expected: &[Option<Decimal>]) {
    assert_eq!(expr.evaluate_vector(&price).unwrap(), expected);
    let mut events = expr.event_executor().unwrap();
    for (value, expected) in price["close"].iter().zip(expected) {
        assert_eq!(
            events
                .step(&BTreeMap::from([("close".into(), value.clone())]))
                .unwrap(),
            *expected
        );
    }
}

#[test]
fn period_one_retains_each_existing_decimal_schedule() {
    let sample = "1.0000000000005000000000000000001";
    let lower = Some("1.000000000000".parse().unwrap());
    let upper = Some("1.000000000001".parse().unwrap());
    for name in ["sma", "ema"] {
        let bound = bind_standalone(name, [("period".into(), Integer(1))].into()).unwrap();
        assert_series(
            bound.expr(),
            prices(&[sample, sample]),
            &[lower.clone(), lower.clone()],
        );
    }
    for name in ["wma", "trima", "dema", "tema", "hma", "zlema", "rma"] {
        let bound = bind_standalone(name, [("period".into(), Integer(1))].into()).unwrap();
        assert_eq!(bound.expr().node_count(), 1, "{name} passthrough");
        assert_series(
            bound.expr(),
            prices(&[sample]),
            std::slice::from_ref(&upper),
        );
    }
    for selector in 0..=15 {
        let bound = bind_standalone(
            "ma",
            [
                ("period".into(), Integer(1)),
                ("ma_type".into(), Integer(selector)),
            ]
            .into(),
        )
        .unwrap();
        assert_eq!(
            bound.expr().node_count(),
            1,
            "selector {selector} passthrough"
        );
        assert_series(
            bound.expr(),
            prices(&[sample]),
            std::slice::from_ref(&upper),
        );
    }
    let band = bind_bbands(
        [
            ("period".into(), Integer(2)),
            ("ma_type".into(), Integer(10)),
        ]
        .into(),
    )
    .unwrap();
    for member in band.members() {
        assert_series(
            member.expr(),
            prices(&[sample, sample]),
            &[None, lower.clone()],
        );
    }
}

#[test]
fn defaults_and_exact_decimal_overrides_have_canonical_binding_identity() {
    let defaults = bind_bbands(BTreeMap::new()).unwrap();
    let explicit = bind_bbands(
        [
            ("period".into(), Integer(20)),
            ("ma_type".into(), Integer(0)),
            (
                "upper_multiplier".into(),
                ExactDecimal("2.00".parse().unwrap()),
            ),
            (
                "lower_multiplier".into(),
                ExactDecimal("2e0".parse().unwrap()),
            ),
        ]
        .into(),
    )
    .unwrap();
    assert_eq!(defaults.record(), explicit.record());
    assert_eq!(defaults.fingerprint(), explicit.fingerprint());
    assert_eq!(
        defaults.parameters(),
        &BTreeMap::from([("period".into(), 20), ("ma_type".into(), 0)])
    );
    let overridden = bind_bbands(
        [
            (
                "upper_multiplier".into(),
                ExactDecimal("1.250".parse().unwrap()),
            ),
            (
                "lower_multiplier".into(),
                ExactDecimal("-2.75".parse().unwrap()),
            ),
        ]
        .into(),
    )
    .unwrap();
    assert_eq!(
        overridden.record()["parameters"],
        json!({
            "period": 20, "ma_type": 0, "upper_multiplier": "1.25", "lower_multiplier": "-2.75"
        })
    );
    assert_ne!(overridden.fingerprint(), defaults.fingerprint());
    let negative_zero = bind_bbands(
        [(
            "upper_multiplier".into(),
            ExactDecimal("-0.00".parse().unwrap()),
        )]
        .into(),
    )
    .unwrap();
    let zero = bind_bbands(
        [(
            "upper_multiplier".into(),
            ExactDecimal("0".parse().unwrap()),
        )]
        .into(),
    )
    .unwrap();
    assert_eq!(negative_zero.fingerprint(), zero.fingerprint());

    let sma = bind_standalone("sma", BTreeMap::new()).unwrap();
    assert_eq!(sma.record()["parameters"]["period"], 30);
    assert_eq!(
        asset("sma").compile().unwrap().fingerprint(),
        sma.fingerprint()
    );
    assert_eq!(
        bind_standalone("sma", [("period".into(), Integer(30))].into())
            .unwrap()
            .record(),
        sma.record()
    );
    assert_ne!(
        bind_standalone("sma", [("period".into(), Integer(5))].into())
            .unwrap()
            .fingerprint(),
        sma.fingerprint()
    );
}

#[test]
fn schema_import_keeps_parameter_literal_and_binding_rules() {
    const WMA: &str = include_str!("../../../../examples/tb-lib/indicator/wma.json");
    let factor = FactorAsset::from_json("wma.json", WMA).unwrap();
    let bind = |name: &str, value| {
        let request = asset_request("wma").with_parameters([(name.to_owned(), value)].into());
        factor.bind(&request, &[])
    };

    let named = bind("period", Integer(12)).unwrap();
    assert_eq!(named.record()["parameters"]["period"], 12);
    assert_eq!(
        bind("period", ExactDecimal("12.0".parse().unwrap()))
            .unwrap_err()
            .to_string(),
        "FACTOR_COMPOSITION_PARAMETER_TYPE"
    );
    for literal in ["12.0", "1.2e1", "12e0", r#""12""#] {
        let source = WMA.replace(r#""default": 30"#, &format!(r#""default": {literal}"#));
        assert_ne!(source, WMA);
        assert_eq!(
            FactorAsset::from_json("wma.json", &source)
                .unwrap_err()
                .to_string(),
            "FACTOR_COMPOSITION_PARAMETER_INTEGER",
            "{literal}"
        );
    }
    assert_eq!(
        bind("unknown", Integer(12)).unwrap_err().to_string(),
        "FACTOR_COMPOSITION_PARAMETER_UNKNOWN"
    );
}

#[test]
fn schema_import_keeps_structural_error_categories() {
    let source = declaration("sample", "$close");
    for (field, value, expected) in [
        (
            "parameters",
            json!({"period":[]}),
            "FACTOR_JSON_OBJECT_INVALID",
        ),
        (
            "definitions",
            json!({"choice":true}),
            "FACTOR_JSON_TEXT_REQUIRED",
        ),
        (
            "definitions",
            json!({"choice":{"parameter":"period","cases":[]}}),
            "FACTOR_JSON_OBJECT_INVALID",
        ),
        (
            "definitions",
            json!({"choice":{"parameter":"period"}}),
            "FACTOR_JSON_FIELDS_INVALID",
        ),
    ] {
        let mut changed = source.clone();
        changed[field] = value;
        let error = FactorAsset::from_json("sample.json", &changed.to_string()).unwrap_err();
        assert_eq!(error.to_string(), expected);
    }
    let mut missing = source;
    missing.as_object_mut().unwrap().remove("description");
    assert_eq!(
        FactorAsset::from_json("sample.json", &missing.to_string())
            .unwrap_err()
            .to_string(),
        "FACTOR_ASSET_DESCRIPTION_REQUIRED"
    );
}

#[test]
fn object_budget_precedes_parameter_structure_validation() {
    use crate::factor_expr::MAX_DAG_NODES;
    use serde_json::Map;

    let rule = json!({"type":"integer","default":1,"minimum":1,"maximum":2});
    let mut parameters: Map<String, Value> = (0..MAX_DAG_NODES)
        .map(|index| (format!("period_{index}"), rule.clone()))
        .collect();
    let mut source = declaration("sample", "$close");
    source["parameters"] = Value::Object(parameters.clone());
    assert!(FactorAsset::from_json("sample.json", &source.to_string()).is_ok());

    parameters.insert("malformed".into(), json!([]));
    source["parameters"] = Value::Object(parameters);
    let error = FactorAsset::from_json("sample.json", &source.to_string()).unwrap_err();
    assert_eq!(error.to_string(), "FACTOR_JSON_BUDGET");
}

#[test]
fn schemas_reject_parameter_values_outside_the_shared_scalar_shape() {
    for value in [json!([]), json!({}), json!(null), json!(false)] {
        let mut source = declaration("sample", "$close");
        source["parameters"] =
            json!({"period":{"type":"integer","default":value,"minimum":1,"maximum":2}});
        let error = FactorAsset::from_json("sample.json", &source.to_string()).unwrap_err();
        assert_eq!(error.to_string(), "FACTOR_JSON_FIELDS_INVALID");
    }
}

#[test]
fn invalid_parameter_shapes_ranges_and_roles_fail_closed() {
    for (name, value, error) in [
        ("period", Integer(1), "FACTOR_COMPOSITION_PARAMETER_BOUNDS"),
        (
            "period",
            ExactDecimal("2.0".parse().unwrap()),
            "FACTOR_COMPOSITION_PARAMETER_TYPE",
        ),
        (
            "ma_type",
            Integer(16),
            "FACTOR_COMPOSITION_PARAMETER_BOUNDS",
        ),
        (
            "upper_multiplier",
            Integer(2),
            "FACTOR_COMPOSITION_PARAMETER_TYPE",
        ),
        (
            "lower_multiplier",
            ExactDecimal("-4e37".parse().unwrap()),
            "FACTOR_COMPOSITION_PARAMETER_BOUNDS",
        ),
        (
            "upper_multiplier",
            ExactDecimal("1e-1025".parse().unwrap()),
            "FACTOR_EXPR_NUMERIC_BUDGET",
        ),
        (
            "upper_multiplier",
            ExactDecimal("0e-1025".parse().unwrap()),
            "FACTOR_EXPR_NUMERIC_BUDGET",
        ),
        (
            "upper_multiplier",
            ExactDecimal(format!("1.{}", "0".repeat(256)).parse().unwrap()),
            "FACTOR_EXPR_NUMERIC_BUDGET",
        ),
        (
            "unknown",
            Integer(20),
            "FACTOR_COMPOSITION_PARAMETER_UNKNOWN",
        ),
    ] {
        let params = [(name.to_owned(), value)].into();
        assert_eq!(
            bind_bbands(params).unwrap_err().to_string(),
            error,
            "{name}"
        );
    }
    let group = bbands();
    let sma = asset("sma");
    let wrong_role = FactorBindingRequest::group("onlyalpha.talib.indicators", "1", "sma");
    assert_eq!(
        sma.bind(&wrong_role, &[]).unwrap_err().to_string(),
        "FACTOR_ASSET_IDENTITY_MISMATCH"
    );
    assert!(group.bind(&bbands_request()).is_err());
    assert!(asset("ma").compile().is_err());
    assert!(asset("sma").bind(&asset_request("ema"), &[]).is_err());
    assert!(FactorExpr::compile("ExactRollingMean($close, 3)").is_err());
    assert!(TargetExpr::compile("ExactRollingMean($close, 3)").is_err());
}

fn declaration(name: &str, expression: &str) -> Value {
    json!({
        "factor_set": "onlyalpha.talib.indicators", "factor_set_version": "1",
        "name": name, "description": "根据收盘价计算。", "precision": "q28",
        "expression": expression
    })
}

#[test]
fn unreachable_source_still_rejects_future_or_unauthorized_inputs() {
    let allowed = BTreeSet::from(["close".to_owned()]);
    for bad in [
        "Ref($close, -1)",
        "$cash",
        "$open",
        "NoSuchOperator($close)",
        "#missing",
        "#choice",
    ] {
        let mut source = declaration("sample", "#choice");
        source["parameters"] =
            json!({"selector": {"type":"integer","default":0,"minimum":0,"maximum":1}});
        source["definitions"] =
            json!({"choice":{"parameter":"selector","cases":{"0":"$close","1":bad}}});
        let factor = FactorAsset::from_json("sample.json", &source.to_string()).unwrap();
        assert!(
            factor
                .bind_with_allowed_fields(&asset_request("sample"), &[], &allowed)
                .is_err(),
            "inactive choice {bad}"
        );
        source["expression"] = json!(format!("Where(1 == 1, $close, {bad})"));
        source.as_object_mut().unwrap().remove("definitions");
        let factor = FactorAsset::from_json("sample.json", &source.to_string()).unwrap();
        assert!(
            factor
                .bind_with_allowed_fields(&asset_request("sample"), &[], &allowed)
                .is_err(),
            "inactive Where {bad}"
        );
    }
    for window in [
        "FloorDiv(3, 0)",
        "IntSqrt(-1)",
        "FloorDiv($close, 2)",
        "9223372036854775807 + 1",
    ] {
        let source = declaration("sample", &format!("ExactRollingMean($close, {window})"));
        let asset = FactorAsset::from_json("sample.json", &source.to_string()).unwrap();
        assert!(asset.compile().is_err(), "{window}");
    }
    let mut typed = declaration("sample", "ExactRollingMean($close, :decimal_window)");
    typed["parameters"] =
        json!({"decimal_window":{"type":"decimal","default":"2","minimum":"1","maximum":"10"}});
    assert!(
        FactorAsset::from_json("sample.json", &typed.to_string())
            .unwrap()
            .compile()
            .is_err()
    );
}

#[test]
fn unused_and_shared_definitions_cannot_bypass_expanded_depth_limits() {
    let mut source = declaration("sample", "$close");
    let chain = |length| {
        (0..length)
            .map(|index| {
                let expression = if index == 0 {
                    "$close".into()
                } else {
                    format!("#d{:02}", index - 1)
                };
                (format!("d{index:02}"), json!(expression))
            })
            .collect::<serde_json::Map<_, _>>()
    };
    source["definitions"] = Value::Object(chain(crate::factor_expr::MAX_EXPR_DEPTH));
    FactorAsset::from_json("sample.json", &source.to_string())
        .unwrap()
        .compile()
        .unwrap();

    source["definitions"] = Value::Object(chain(crate::factor_expr::MAX_EXPR_DEPTH + 1));
    let err = FactorAsset::from_json("sample.json", &source.to_string())
        .unwrap()
        .compile()
        .unwrap_err();
    assert_eq!(err.to_string(), "FACTOR_EXPR_DEPTH_BUDGET");

    // The deepest definition first refers to a shorter path, then uses the
    // already-checked shared prefix again at a distinct reference depth.
    source["definitions"] = Value::Object(chain(60));
    source["definitions"]["shared"] = json!("#d59 + Abs(Abs(Abs(Abs(#d59))))");
    let err = FactorAsset::from_json("sample.json", &source.to_string())
        .unwrap()
        .compile()
        .unwrap_err();
    assert_eq!(err.to_string(), "FACTOR_EXPR_DEPTH_BUDGET");

    // The compiler evaluates Ref's offset without emitting runtime nodes for it.
    // A source depth check must still count that argument in the expanded path.
    for length in [61, 62, 63] {
        source["definitions"] = Value::Object(chain(length));
        source["definitions"]["d00"] = json!("Ref($close, 1 + (1 + 1))");
        let result = FactorAsset::from_json("sample.json", &source.to_string())
            .unwrap()
            .compile();
        if length == 61 {
            result.unwrap();
        } else {
            assert_eq!(result.unwrap_err().to_string(), "FACTOR_EXPR_DEPTH_BUDGET");
        }
    }

    let dependencies = (0..=crate::factor_expr::MAX_EXPR_DEPTH)
        .map(|index| {
            let name = format!("d{index:02}");
            let mut asset = declaration(&name, "$close");
            if index > 0 {
                asset["imports"] = json!([format!("d{:02}", index - 1)]);
            }
            (name, asset.to_string())
        })
        .collect::<Vec<_>>();
    source.as_object_mut().unwrap().remove("definitions");
    source["imports"] = json!(
        dependencies
            .iter()
            .map(|(name, _)| name)
            .collect::<Vec<_>>()
    );
    let names = dependencies
        .iter()
        .map(|(name, _)| format!("{name}.json"))
        .collect::<Vec<_>>();
    let deps = names
        .iter()
        .zip(&dependencies)
        .map(|(file, (_, text))| (file.as_str(), text.as_str()))
        .collect::<Vec<_>>();
    let error = FactorAsset::from_json("sample.json", &source.to_string())
        .unwrap()
        .bind(&asset_request("sample"), &deps)
        .unwrap_err();
    assert_eq!(error.to_string(), "FACTOR_EXPR_DEPTH_BUDGET");
}

#[test]
fn dependency_set_versions_cycles_and_parameter_scopes_are_checked() {
    let deps = ma_dependencies();
    let ma = asset("ma");
    let ma_request = asset_request("ma");
    assert!(ma.bind(&ma_request, &deps[..deps.len() - 1]).is_err());
    let mut duplicate = deps.clone();
    duplicate.push(deps[0]);
    assert!(ma.bind(&ma_request, &duplicate).is_err());
    let mut wrong_version = deps.clone();
    let mut changed: Value = serde_json::from_str(deps[0].1).unwrap();
    changed["factor_set_version"] = json!("2");
    let changed = changed.to_string();
    wrong_version[0].1 = &changed;
    assert!(ma.bind(&ma_request, &wrong_version).is_err());

    let mut root = declaration("sample", "#dependency");
    root["imports"] = json!(["dependency"]);
    let root = FactorAsset::from_json("sample.json", &root.to_string()).unwrap();
    let mut dependency = declaration("dependency", "#dependency");
    dependency["imports"] = json!(["dependency"]);
    let source = dependency.to_string();
    assert!(
        root.bind(&asset_request("sample"), &[("dependency.json", &source)])
            .is_err()
    );

    let mut dependency = declaration("dependency", "$close * :period");
    dependency["parameters"] =
        json!({"period": {"type":"integer","default":2,"minimum":1,"maximum":3}});
    let source = dependency.to_string();
    assert!(
        root.bind(&asset_request("sample"), &[("dependency.json", &source)])
            .is_err()
    );

    let mut repeats_self = declaration("sample", "#sample");
    repeats_self["imports"] = json!(["sample"]);
    let repeats_self = FactorAsset::from_json("sample.json", &repeats_self.to_string()).unwrap();
    let other_document = declaration("sample", "$close").to_string();
    assert!(
        repeats_self
            .bind(
                &asset_request("sample"),
                &[("sample.json", &other_document)]
            )
            .is_err()
    );
}

#[test]
fn market_comparisons_remain_runtime_formulas_and_selected_graphs_roundtrip() {
    let source = declaration("sample", "Where($close > 1e20, 3, 4)");
    let factor = FactorAsset::from_json("sample.json", &source.to_string())
        .unwrap()
        .compile()
        .unwrap();
    assert_series(
        &factor,
        prices(&["1", "100000000000000000001"]),
        &[Some(4.into()), Some(3.into())],
    );
    for selector in 0..=15 {
        let bound = bind_standalone(
            "ma",
            [
                ("period".into(), Integer(5)),
                ("ma_type".into(), Integer(selector)),
            ]
            .into(),
        )
        .unwrap();
        let source = declaration("sample", bound.expr().canonical());
        let replay = FactorAsset::from_json("sample.json", &source.to_string())
            .unwrap()
            .bind(&asset_request("sample"), &[])
            .unwrap();
        assert_eq!(
            bound.record()["expression_fingerprint"],
            replay.record()["expression_fingerprint"],
            "selector {selector}"
        );
    }
}

#[test]
fn unchanged_execution_graph_cannot_hide_source_or_parameter_changes() {
    let deps = ma_dependencies();
    let ma = asset("ma");
    let request_ma = asset_request("ma");
    let original = ma.bind(&request_ma, &deps).unwrap();
    let wma = deps
        .iter()
        .position(|(file, _)| *file == "wma.json")
        .unwrap();
    let mut altered: Value = serde_json::from_str(deps[wma].1).unwrap();
    altered["expression"] = json!("Where(:period == 1, $close, ExactRollingMean($close, :period))");
    let altered = altered.to_string();
    let mut altered_deps = deps.clone();
    altered_deps[wma].1 = &altered;
    let modified = ma.bind(&request_ma, &altered_deps).unwrap();
    assert_eq!(
        original.record()["expression_fingerprint"],
        modified.record()["expression_fingerprint"]
    );
    assert_ne!(
        original.record()["source_fingerprint"],
        modified.record()["source_fingerprint"]
    );
    reject_restore(original.expr(), modified.expr());

    let original_group = bind_bbands(BTreeMap::new()).unwrap();
    let mut dependencies = bbands_dependencies();
    dependencies[wma].1 = &altered;
    let changed_group = bbands()
        .bind_with_dependencies(&bbands_request(), &dependencies, None)
        .unwrap();
    assert_eq!(
        original_group.record()["members"][0]["expression_fingerprint"],
        changed_group.record()["members"][0]["expression_fingerprint"]
    );
    assert_ne!(
        original_group.record()["source_fingerprint"],
        changed_group.record()["source_fingerprint"]
    );
    reject_restore(
        original_group.members()[0].expr(),
        changed_group.members()[0].expr(),
    );

    let a = bind_standalone(
        "ma",
        [
            ("period".into(), Integer(1)),
            ("ma_type".into(), Integer(10)),
        ]
        .into(),
    )
    .unwrap();
    let b = bind_standalone(
        "ma",
        [
            ("period".into(), Integer(1)),
            ("ma_type".into(), Integer(15)),
        ]
        .into(),
    )
    .unwrap();
    assert_eq!(
        a.record()["source_fingerprint"],
        b.record()["source_fingerprint"]
    );
    assert_eq!(
        a.record()["expression_fingerprint"],
        b.record()["expression_fingerprint"]
    );
    reject_restore(a.expr(), b.expr());

    let mut display: Value = serde_json::from_str(deps[wma].1).unwrap();
    let original_expression = display["expression"].as_str().unwrap();
    display["expression"] = json!(format!(" ( {original_expression} ) "));
    display["description"] = json!("仅修改中文说明。");
    let display = display.to_string();
    let mut renamed_deps = deps;
    renamed_deps[wma].1 = &display;
    let display_only = ma.bind(&request_ma, &renamed_deps).unwrap();
    assert_eq!(display_only.fingerprint(), original.fingerprint());
}

fn reject_restore(original: &FactorExpr, replacement: &FactorExpr) {
    assert_ne!(original.fingerprint(), replacement.fingerprint());
    let mut event = original.event_executor().unwrap();
    event
        .step(&BTreeMap::from([("close".to_owned(), Some(4.into()))]))
        .unwrap();
    let other = event.capture_state().to_record();
    let mut replacement = replacement.event_executor().unwrap();
    let before = replacement.capture_state().to_record();
    assert!(
        replacement
            .restore_state(DagState::from_record(&other).unwrap())
            .is_err()
    );
    assert_eq!(replacement.capture_state().to_record(), before);
    assert_eq!(replacement.step_count(), 0);
}

#[test]
fn selected_operator_alone_controls_runtime_work() {
    let unselected = bind_standalone(
        "ma",
        [
            ("period".into(), Integer(100000)),
            ("ma_type".into(), Integer(10)),
        ]
        .into(),
    )
    .unwrap();
    assert_eq!(unselected.expr().node_count(), 1);
    assert_eq!(unselected.expr().minimum_observations(), 1);
    let selected = bind_standalone(
        "ma",
        [
            ("period".into(), Integer(100000)),
            ("ma_type".into(), Integer(15)),
        ]
        .into(),
    )
    .unwrap();
    let inputs = BTreeMap::from([("close".to_owned(), vec![Some(1.into()); 101_000])]);
    assert_eq!(
        selected
            .expr()
            .evaluate_vector(&inputs)
            .unwrap_err()
            .to_string(),
        "FACTOR_EXPR_RESOURCE_BUDGET"
    );
}

#[test]
fn three_band_members_match_the_scalar_and_restored_panel_paths() {
    let group = bind_bbands(
        [
            ("period".into(), Integer(3)),
            ("ma_type".into(), Integer(1)),
            (
                "upper_multiplier".into(),
                ExactDecimal("1.25".parse().unwrap()),
            ),
            (
                "lower_multiplier".into(),
                ExactDecimal("2.75".parse().unwrap()),
            ),
        ]
        .into(),
    )
    .unwrap();
    let inputs = [
        prices(&["1", "2", "4", "7", "_", "3", "2", "8", "9"]),
        prices(&["8", "_", "6", "3", "7", "8", "2", "4", "2"]),
    ];
    for member in group.members() {
        let expr = member.expr();
        let expected = expr.evaluate_panel(&inputs).unwrap();
        for (i, input) in inputs.iter().enumerate() {
            assert_eq!(expr.evaluate_vector(input).unwrap(), expected[i]);
        }
        let mut stream = expr.panel_event_executor(inputs.len()).unwrap();
        let mut restored = None;
        for index in 0..expected[0].len() {
            if index == 4 {
                let checkpoint =
                    serde_json::from_str(&stream.capture_state().to_record().to_string()).unwrap();
                let mut resumed = expr.panel_event_executor(inputs.len()).unwrap();
                resumed
                    .restore_state(PanelDagState::from_record(&checkpoint).unwrap())
                    .unwrap();
                restored = Some(resumed);
            }
            let event = inputs.clone().map(|mut input| {
                BTreeMap::from([(
                    "close".to_owned(),
                    input.get_mut("close").unwrap()[index].take(),
                )])
            });
            let output = stream.step(&event).unwrap();
            assert!(
                output
                    .iter()
                    .zip(&expected)
                    .all(|(value, prices)| *value == prices[index])
            );
            if let Some(resumed) = restored.as_mut() {
                assert_eq!(resumed.step(&event).unwrap(), output);
            }
        }
    }
}
