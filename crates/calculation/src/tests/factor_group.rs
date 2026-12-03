use crate::factor_expr::FactorBindingRequest;
use crate::factor_expr::FactorParameter::{Decimal as ExactDecimal, Integer};
use std::collections::{BTreeMap, BTreeSet};

use onlyalpha_operators::{
    algebra::{Decimal, MAX_WINDOW},
    registry::{NUMERIC_POLICY, SEMANTIC_VERSION},
};
use serde_json::{Value, json};

use crate::factor_expr::{BoundFactorGroup, FactorGroup};

const MACD_GROUP: &str = include_str!("../../../../examples/tb-lib/indicator/macd.group.json");
const MACD_MEMBERS: [(&str, &str); 5] = [
    (
        "macd_dif.json",
        include_str!("../../../../examples/tb-lib/indicator/macd_dif.json"),
    ),
    (
        "macd_dea.json",
        include_str!("../../../../examples/tb-lib/indicator/macd_dea.json"),
    ),
    (
        "macd_bar.json",
        include_str!("../../../../examples/tb-lib/indicator/macd_bar.json"),
    ),
    (
        "macd_gold_cross.json",
        include_str!("../../../../examples/tb-lib/indicator/macd_gold_cross.json"),
    ),
    (
        "macd_dead_cross.json",
        include_str!("../../../../examples/tb-lib/indicator/macd_dead_cross.json"),
    ),
];

fn macd() -> FactorGroup {
    FactorGroup::from_json("macd.group.json", MACD_GROUP, &MACD_MEMBERS).unwrap()
}

fn request() -> FactorBindingRequest<'static> {
    FactorBindingRequest::group("onlyalpha.talib.indicators", "1", "macd")
}

fn with_periods(overrides: &[(&str, u64)]) -> FactorBindingRequest<'static> {
    request().with_parameters(
        overrides
            .iter()
            .map(|&(name, value)| (name.to_owned(), Integer(value)))
            .collect(),
    )
}

fn periods(group: &BoundFactorGroup) -> [u64; 3] {
    ["fast_period", "slow_period", "signal_period"].map(|name| group.parameters()[name])
}

fn member_fingerprints(group: &BoundFactorGroup) -> Vec<&str> {
    group
        .members()
        .iter()
        .map(|member| member.expr().fingerprint())
        .collect()
}

fn minimum_observations(group: &BoundFactorGroup) -> Vec<usize> {
    group
        .members()
        .iter()
        .map(|member| member.expr().minimum_observations())
        .collect()
}

#[test]
fn published_macd_members_load_in_manifest_order_with_chinese_descriptions() {
    let mut supplied = MACD_MEMBERS;
    supplied.reverse();
    let group = FactorGroup::from_json("macd.group.json", MACD_GROUP, &supplied)
        .unwrap()
        .bind(&request())
        .unwrap();
    assert_eq!(
        group
            .members()
            .iter()
            .map(|m| (m.name(), m.description(), m.expr().source()))
            .collect::<Vec<_>>(),
        [
            (
                "macd_dif",
                "MACD 主线，为快线与慢线指数移动平均之差，在信号线就绪后输出。",
                "RequireValid(#dif, #dea)"
            ),
            (
                "macd_dea",
                "MACD 信号线，为 DIF 按信号周期计算的指数移动平均。",
                "#dea"
            ),
            (
                "macd_bar",
                "MACD 柱值，为 DIF 减去 DEA，以小数点后 12 位半偶舍入输出。",
                "#bar"
            ),
            (
                "macd_gold_cross",
                "MACD 金叉。前一根柱值小于或等于零，当前柱值大于零时输出 1。两根柱值均有效且未触发时输出 0，缺值时输出空值。",
                "#bar > 0 && Ref(#bar, 1) <= 0"
            ),
            (
                "macd_dead_cross",
                "MACD 死叉。前一根柱值大于或等于零，当前柱值小于零时输出 1。两根柱值均有效且未触发时输出 0，缺值时输出空值。",
                "#bar < 0 && Ref(#bar, 1) >= 0"
            ),
        ],
    );
    let original = macd().bind(&request()).unwrap();
    assert_eq!(
        original.fingerprint(),
        "9b3941496d25701fe7aa570ee6f57d50311cb924a6e80763b81e0a9fcac45a0b"
    );
    assert_eq!(original.fingerprint(), group.fingerprint());

    let mut manifest: Value = serde_json::from_str(MACD_GROUP).unwrap();
    manifest["members"].as_array_mut().unwrap().swap(0, 1);
    let reordered = FactorGroup::from_json("macd.group.json", &manifest.to_string(), &MACD_MEMBERS)
        .unwrap()
        .bind(&request())
        .unwrap();
    assert_eq!(reordered.members()[0].name(), "macd_dea");
    assert_ne!(original.fingerprint(), reordered.fingerprint());
}

#[test]
fn rejects_wrong_group_basename_and_mixed_document_roles() {
    use crate::factor_expr::FactorAsset;

    for file_name in [
        "macd.json",
        "other.group.json",
        "indicators/macd.group.json",
    ] {
        let error = FactorGroup::from_json(file_name, MACD_GROUP, &MACD_MEMBERS).unwrap_err();
        assert_eq!(error.to_string(), "FACTOR_GROUP_FILE_NAME_MISMATCH");
    }
    let (file, member) = MACD_MEMBERS[0];
    assert!(FactorAsset::from_json(file, member).is_err());
    assert!(FactorGroup::from_json("macd.group.json", member, &MACD_MEMBERS).is_err());

    let mut manifest: Value = serde_json::from_str(MACD_GROUP).unwrap();
    manifest["expression"] = json!("$close");
    assert!(
        FactorGroup::from_json("macd.group.json", &manifest.to_string(), &MACD_MEMBERS).is_err()
    );
    let mut member: Value = serde_json::from_str(member).unwrap();
    member["outputs"] = json!(["$close", "$open"]);
    let changed = member.to_string();
    let mut members = MACD_MEMBERS;
    members[0] = (file, &changed);
    assert!(FactorGroup::from_json("macd.group.json", MACD_GROUP, &members).is_err());
}

#[test]
fn rejects_incomplete_or_inconsistent_asset_sets() {
    let mut manifest: Value = serde_json::from_str(MACD_GROUP).unwrap();
    for count in [0, 1] {
        manifest["members"] = json!(&["macd_dif"][..count]);
        let error = FactorGroup::from_json(
            "macd.group.json",
            &manifest.to_string(),
            &MACD_MEMBERS[..count],
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "FACTOR_GROUP_MEMBER_SET_MISMATCH");
    }
    assert!(FactorGroup::from_json("macd.group.json", MACD_GROUP, &MACD_MEMBERS[..4]).is_err());
    let extra_asset = MACD_MEMBERS[0].1.replace("macd_dif", "extra");
    let mut extra = MACD_MEMBERS.to_vec();
    extra.push(("extra.json", &extra_asset));
    assert!(FactorGroup::from_json("macd.group.json", MACD_GROUP, &extra).is_err());
    let mut duplicate = MACD_MEMBERS;
    duplicate[4] = MACD_MEMBERS[0];
    assert!(FactorGroup::from_json("macd.group.json", MACD_GROUP, &duplicate).is_err());

    let mut manifest: Value = serde_json::from_str(MACD_GROUP).unwrap();
    manifest["members"][4] = json!("macd_dif");
    assert!(
        FactorGroup::from_json("macd.group.json", &manifest.to_string(), &MACD_MEMBERS).is_err()
    );

    let (file, asset) = MACD_MEMBERS[0];
    let mut members = MACD_MEMBERS;
    members[0] = ("different.json", asset);
    assert!(FactorGroup::from_json("macd.group.json", MACD_GROUP, &members).is_err());
    for (field, bad) in [
        ("factor_set", "other.set"),
        ("factor_set_version", "2"),
        ("group", "other_group"),
        ("description", " \n\t "),
    ] {
        let mut changed: Value = serde_json::from_str(asset).unwrap();
        changed[field] = json!(bad);
        let changed = changed.to_string();
        let mut members = MACD_MEMBERS;
        members[0] = (file, &changed);
        assert!(
            FactorGroup::from_json("macd.group.json", MACD_GROUP, &members).is_err(),
            "{field}"
        );
    }
}

#[test]
fn changing_only_description_keeps_calculation_identity() {
    let (file, asset) = MACD_MEMBERS[0];
    let mut changed: Value = serde_json::from_str(asset).unwrap();
    changed["description"] = json!("用于展示的新版说明。");
    let changed = changed.to_string();
    let mut supplied = MACD_MEMBERS;
    supplied[0] = (file, &changed);
    let edit = FactorGroup::from_json("macd.group.json", MACD_GROUP, &supplied)
        .unwrap()
        .bind(&request())
        .unwrap();
    let original = macd().bind(&request()).unwrap();
    assert_eq!(edit.members()[0].description(), "用于展示的新版说明。");
    assert_eq!(edit.record(), original.record());
    assert_eq!(edit.fingerprint(), original.fingerprint());
}

#[test]
fn freezes_effective_parameters_and_ordered_compiled_members() {
    let group = macd();
    let default = group.bind(&request()).unwrap();
    assert_eq!(periods(&default), [12, 26, 9]);
    assert_eq!(minimum_observations(&default), [34, 34, 34, 35, 35]);
    let explicit = group
        .bind(&with_periods(&[
            ("signal_period", 9),
            ("slow_period", 26),
            ("fast_period", 12),
        ]))
        .unwrap();
    assert_eq!(explicit.record(), default.record());
    assert_eq!(explicit.fingerprint(), default.fingerprint());

    let partial = group
        .bind(&with_periods(&[("fast_period", 8), ("slow_period", 21)]))
        .unwrap();
    assert_eq!(periods(&partial), [8, 21, 9]);
    assert_eq!(minimum_observations(&partial), [29, 29, 29, 30, 30]);
    assert_ne!(partial.fingerprint(), default.fingerprint());
    for (a, b) in member_fingerprints(&partial)
        .into_iter()
        .zip(member_fingerprints(&default))
    {
        assert_ne!(a, b);
    }
    let swapped = group
        .bind(&with_periods(&[("fast_period", 21), ("slow_period", 8)]))
        .unwrap();
    assert_eq!(swapped.fingerprint(), partial.fingerprint());
    assert_eq!(member_fingerprints(&swapped), member_fingerprints(&partial));

    let full = group
        .bind(&with_periods(&[
            ("fast_period", 4),
            ("slow_period", 7),
            ("signal_period", 2),
        ]))
        .unwrap();
    assert_eq!(periods(&full), [4, 7, 2]);
    assert_eq!(minimum_observations(&full), [8, 8, 8, 9, 9]);
    let record: Value = serde_json::from_str(&full.record().to_string()).unwrap();
    assert_eq!(record["operator_semantic_version"], SEMANTIC_VERSION);
    assert_eq!(record["numeric_policy"], NUMERIC_POLICY);
    assert_eq!(record["precision"], "q28");
    let members = record["members"].as_array().unwrap();
    assert_eq!(members.len(), full.members().len());
    for (recorded, member) in members.iter().zip(full.members()) {
        assert_eq!(recorded["name"], member.name());
        assert_eq!(
            recorded["expression_fingerprint"],
            member.expr().fingerprint()
        );
    }

    let [fast, slow, signal] = periods(&full);
    let restored = group
        .bind(&with_periods(&[
            ("fast_period", fast),
            ("slow_period", slow),
            ("signal_period", signal),
        ]))
        .unwrap();
    assert_eq!(restored.record(), &record);
    assert_eq!(restored.fingerprint(), full.fingerprint());
}

#[test]
fn equal_periods_produce_zero_and_window_bounds_are_inclusive() {
    let group = macd();
    let equal = group
        .bind(&with_periods(&[
            ("fast_period", 2),
            ("slow_period", 2),
            ("signal_period", 1),
        ]))
        .unwrap();
    assert_eq!(periods(&equal), [2, 2, 1]);
    let close = BTreeMap::from([(
        "close".to_owned(),
        [5, 7, 1, 8].map(|n| Some(Decimal::from(n))).to_vec(),
    )]);
    for (index, member) in equal.members().iter().enumerate() {
        let mut expected = [None, Some(0.into()), Some(0.into()), Some(0.into())];
        if index >= 3 {
            expected[1] = None;
        }
        assert_eq!(
            member.expr().evaluate_vector(&close).unwrap(),
            expected,
            "{}",
            member.name()
        );
    }

    let boundary = with_periods(&[
        ("fast_period", MAX_WINDOW as u64),
        ("slow_period", MAX_WINDOW as u64),
        ("signal_period", MAX_WINDOW as u64),
    ]);
    assert_eq!(
        periods(&group.bind(&boundary).unwrap()),
        [MAX_WINDOW as u64; 3]
    );
}

#[test]
fn rejects_invalid_overrides_before_binding() {
    let group = macd();
    for (name, value, error) in [
        (
            "unknown_period",
            Integer(1),
            "FACTOR_GROUP_PARAMETER_UNKNOWN",
        ),
        (
            "fast_period",
            ExactDecimal("12.0".parse().unwrap()),
            "FACTOR_GROUP_PARAMETER_PERIOD_INVALID",
        ),
        (
            "fast_period",
            Integer(1),
            "FACTOR_GROUP_PARAMETER_PERIOD_INVALID",
        ),
        (
            "slow_period",
            Integer(1),
            "FACTOR_GROUP_PARAMETER_PERIOD_INVALID",
        ),
        (
            "signal_period",
            Integer(0),
            "FACTOR_GROUP_PARAMETER_PERIOD_INVALID",
        ),
        (
            "signal_period",
            Integer(MAX_WINDOW as u64 + 1),
            "FACTOR_GROUP_PARAMETER_PERIOD_INVALID",
        ),
    ] {
        let request = request().with_parameters([(name.into(), value)].into());
        assert_eq!(
            group.bind(&request).unwrap_err().to_string(),
            error,
            "{name}"
        );
    }
    for request in [
        FactorBindingRequest::group("onlyalpha.talib.indicators", "1", "another_group"),
        FactorBindingRequest::group("other.set", "1", "macd"),
        FactorBindingRequest::group("onlyalpha.talib.indicators", "2", "macd"),
        FactorBindingRequest::asset("onlyalpha.talib.indicators", "1", "macd"),
    ] {
        assert_eq!(
            group.bind(&request).unwrap_err().to_string(),
            "FACTOR_GROUP_IDENTITY_MISMATCH"
        );
    }
}

#[test]
fn all_group_definitions_are_checked_by_the_causal_compiler() {
    let request = request();
    let allowed = BTreeSet::from(["close".to_owned()]);
    let group = macd();
    assert_eq!(
        group
            .bind_with_allowed_fields(&request, &allowed)
            .unwrap()
            .fingerprint(),
        group.bind(&request).unwrap().fingerprint()
    );
    assert!(
        group
            .bind_with_allowed_fields(&request, &BTreeSet::new())
            .is_err()
    );
    for expression in [
        "$open",
        "$cash",
        "#unused",
        "#undefined",
        ":undefined",
        "Ref($close, -1)",
    ] {
        let mut manifest: Value = serde_json::from_str(MACD_GROUP).unwrap();
        manifest["definitions"]["unused"] = json!(expression);
        let group = FactorGroup::from_json("macd.group.json", &manifest.to_string(), &MACD_MEMBERS)
            .unwrap();
        assert!(
            group.bind_with_allowed_fields(&request, &allowed).is_err(),
            "{expression}"
        );
    }
}

#[test]
fn composition_checkpoint_preserves_the_coefficient_and_exponent_during_warmup() {
    use crate::factor_expr::DagState;
    use onlyalpha_operators::algebra::{Decimal, MAX_INPUT_DIGITS};

    let group = macd().bind(&request()).unwrap();
    let factor = group.members()[0].expr();
    let price: Decimal = format!("{}e64", "9".repeat(MAX_INPUT_DIGITS as usize))
        .parse()
        .unwrap();
    let mut executor = factor.event_executor().unwrap();
    let row = [("close".into(), Some(price))].into();
    assert_eq!(executor.step(&row).unwrap(), None);

    let before = executor.capture_state();
    let record = before.to_record();
    let mut resumed = factor.event_executor().unwrap();
    resumed
        .restore_state(DagState::from_record(&record).unwrap())
        .unwrap();
    assert_eq!(resumed.capture_state(), before);
}

#[test]
fn published_alpha9_keeps_its_existing_identity_and_event_results() {
    use crate::factor_expr::{DagState, FactorAsset};

    let asset = FactorAsset::from_json(
        "Alpha9.json",
        include_str!("../../../../examples/factor/gtja/alpha191/Alpha9.json"),
    )
    .unwrap();
    assert_eq!(asset.name(), "Alpha9");
    assert_eq!(asset.factor_set(), "onlyalpha.alpha191");
    assert_eq!(asset.factor_set_version(), "1");
    assert_eq!(asset.description(), None);
    let factor = asset.compile().unwrap();
    assert_eq!(
        factor.fingerprint(),
        "c65dc34e3c08b91889fda00fadf0bdb945c17e00841c1557261e8cc2bd705f2d"
    );
    let inputs = BTreeMap::from([
        (
            String::from("high"),
            [6, 8, 12, 12].map(|i| Some(Decimal::from(i))).to_vec(),
        ),
        (
            String::from("low"),
            [2, 4, 8, 8].map(|i| Some(Decimal::from(i))).to_vec(),
        ),
        (
            String::from("volume"),
            [2, 4, 4, 4].map(|i| Some(Decimal::from(i))).to_vec(),
        ),
    ]);
    let expected = [
        None,
        Some(2.into()),
        Some("2.571428571429".parse().unwrap()),
        Some("1.836734693878".parse().unwrap()),
    ];
    assert_eq!(factor.evaluate_vector(&inputs).unwrap(), expected);
    let mut event = factor.event_executor().unwrap();
    for (index, cell) in expected.into_iter().enumerate() {
        let row = inputs
            .iter()
            .map(|(name, column)| (name.clone(), column[index].clone()))
            .collect();
        assert_eq!(event.step(&row).unwrap(), cell);
        let record = event.capture_state().to_record();
        assert_eq!(record["schema_version"], 1);
        event
            .restore_state(DagState::from_record(&record).unwrap())
            .unwrap();
    }
}

#[test]
fn composed_factors_apply_executor_resource_limits() {
    use onlyalpha_operators::algebra::MAX_CELLS;

    let group = macd().bind(&request()).unwrap();
    let factor = group.members()[0].expr();
    // Two owned columns alone exceed the slot budget at this length.
    let rows = MAX_CELLS / 2 + 1;
    let input = [("close".into(), vec![None; rows])].into();
    assert_eq!(
        factor.evaluate_vector(&input).unwrap_err().to_string(),
        "FACTOR_EXPR_RESOURCE_BUDGET"
    );
    assert_eq!(
        factor
            .panel_event_executor(MAX_CELLS + 1)
            .unwrap_err()
            .to_string(),
        "FACTOR_EXPR_RESOURCE_BUDGET"
    );
}
