use crate::factor_expr::{FactorAsset, FactorExpr, MAX_EXPR_BYTES};
use serde_json::{Value, json};
use std::collections::BTreeSet;

const KMID: &str = include_str!("../../../../examples/factor/qlib/alpha158/KMID.json");
const ALPHA001: &str =
    include_str!("../../../../examples/factor/worldquant/alpha101/ALPHA001.json");

#[test]
fn published_single_factor_assets_compile_with_the_same_identity_as_their_formulas() {
    for (file, source, set, allowed) in [
        ("KMID.json", KMID, "onlyalpha.alpha158", ["close", "open"]),
        (
            "ALPHA001.json",
            ALPHA001,
            "onlyalpha.alpha101",
            ["close", "returns"],
        ),
    ] {
        let allowed = allowed.map(str::to_owned).into_iter().collect();
        let original: Value = serde_json::from_str(source).unwrap();
        let baseline = FactorExpr::compile(original["expression"].as_str().unwrap()).unwrap();
        let asset = FactorAsset::from_json(file, source).unwrap();
        assert_eq!(asset.name(), original["name"].as_str().unwrap());
        assert_eq!(asset.factor_set(), set);
        assert_eq!(asset.factor_set_version(), "1");
        assert_eq!(asset.description(), None);
        assert_eq!(
            asset
                .compile_with_allowed_fields(&allowed)
                .unwrap()
                .fingerprint(),
            baseline.fingerprint()
        );
        assert!(asset.compile_with_allowed_fields(&BTreeSet::new()).is_err());
    }
}

#[test]
fn standalone_asset_requires_exactly_one_nonblank_expression_string() {
    let original: Value = serde_json::from_str(KMID).unwrap();
    let mut missing = original.clone();
    missing.as_object_mut().unwrap().remove("expression");
    assert!(FactorAsset::from_json("KMID.json", &missing.to_string()).is_err());
    for expression in [
        json!(" \t\n"),
        json!(null),
        json!(["$close", "$open"]),
        json!({"first":"$close", "second":"$open"}),
        json!("x".repeat(MAX_EXPR_BYTES + 1)),
    ] {
        let mut changed = original.clone();
        changed["expression"] = expression;
        assert!(FactorAsset::from_json("KMID.json", &changed.to_string()).is_err());
    }
    let duplicate = KMID.replacen(
        r#""expression":"#,
        r#""expression":"$close","expression":"#,
        1,
    );
    assert_ne!(duplicate, KMID);
    assert!(FactorAsset::from_json("KMID.json", &duplicate).is_err());

    for field in ["outputs", "signals"] {
        let mut changed = original.clone();
        changed[field] = json!(["$close", "$open"]);
        assert!(FactorAsset::from_json("KMID.json", &changed.to_string()).is_err());
    }
    let mut changed = original;
    changed["expression"] = json!("$close, $open");
    let asset = FactorAsset::from_json("KMID.json", &changed.to_string()).unwrap();
    assert!(asset.compile().is_err());
}

#[test]
fn asset_schema_leaves_formula_authority_with_calculation() {
    for (formula, expected) in [
        ("Ref($close, -1)", "FACTOR_EXPR_LOOKAHEAD_FORBIDDEN"),
        ("$account", "FACTOR_EXPR_FORBIDDEN_INPUT"),
    ] {
        let source = json!({
            "factor_set": "test.factors",
            "factor_set_version": "1",
            "name": "sample",
            "expression": formula
        });
        let asset = FactorAsset::from_json("sample.json", &source.to_string()).unwrap();
        assert_eq!(asset.compile().unwrap_err().to_string(), expected);
    }
}

#[test]
fn standalone_asset_uses_its_own_basename_and_optional_description() {
    for file in ["other.json", "KMID.group.json", "alpha158/KMID.json"] {
        assert!(FactorAsset::from_json(file, KMID).is_err(), "{file}");
    }
    let mut changed: Value = serde_json::from_str(KMID).unwrap();
    changed["description"] = json!("实体长度相对开盘价的比例。");
    let asset = FactorAsset::from_json("KMID.json", &changed.to_string()).unwrap();
    assert_eq!(asset.description(), Some("实体长度相对开盘价的比例。"));
    assert_eq!(
        asset.compile().unwrap().fingerprint(),
        FactorAsset::from_json("KMID.json", KMID)
            .unwrap()
            .compile()
            .unwrap()
            .fingerprint()
    );
}
