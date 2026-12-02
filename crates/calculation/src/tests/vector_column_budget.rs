use crate::factor_expr::FactorBindingRequest;
use std::collections::BTreeMap;

use onlyalpha_operators::algebra::{Decimal, MAX_CELLS};
use serde_json::json;

use super::VectorColumns;
use crate::factor_expr::{FactorAsset, FactorExpr, Instruction};

fn bind(source: &str) -> crate::Result<crate::factor_expr::BoundFactorAsset> {
    let identity = json!({"factor_set": "budget", "factor_set_version": "1", "name": "sample"});
    let mut asset = identity.clone();
    asset["description"] = json!("验证因子的向量执行资源预算。");
    asset["precision"] = json!("q28");
    asset["expression"] = json!(source);
    FactorAsset::from_json("sample.json", &asset.to_string())?
        .bind(&FactorBindingRequest::asset("budget", "1", "sample"), &[])
}

#[test]
fn vector_budget_counts_live_columns_and_each_repeated_argument() {
    let asset = bind("WilderFilter(Abs($close), Abs($close), 2) + $close").unwrap();
    let expr = asset.expr();
    let dag = &expr.dag;
    let columns = VectorColumns::new(dag);
    let [
        Instruction::Input(_),
        Instruction::Op { .. },
        Instruction::Op { kernel, inputs, .. },
        Instruction::Op { .. },
    ] = dag.instructions.as_slice()
    else {
        panic!("expected four deduplicated instructions");
    };
    assert_eq!(inputs, &[1, 1]);
    assert!(columns.released_at(0).is_empty());
    assert!(columns.released_at(1).is_empty());
    assert_eq!(columns.released_at(2), &[1]);
    assert_eq!(columns.released_at(3), &[0, 2]);
    assert_eq!(dag.output, 3);
    assert_eq!(columns.peak_cells(dag, 100, 1), 400 + kernel.state_cells());
    assert_eq!(columns.peak_cells(dag, 100, 2), 700 + kernel.state_cells());

    let mut allocated = [vec![1], vec![2], vec![3], vec![4]];
    assert_eq!(columns.argument(2, inputs, 0, &mut allocated[1]), vec![2]);
    assert_eq!(allocated[1], vec![2]);
    assert_eq!(columns.argument(2, inputs, 1, &mut allocated[1]), vec![2]);
    assert!(allocated[1].is_empty());
    columns.release(&mut allocated, 2);
    assert_eq!(allocated, [vec![1], vec![], vec![3], vec![4]]);
    columns.release(&mut allocated, 3);
    assert_eq!(allocated, [vec![], vec![], vec![], vec![4]]);

    let first = [2, -4, 6].map(|value| Some(Decimal::from(value))).to_vec();
    let second = [8, 2, -1].map(|value| Some(Decimal::from(value))).to_vec();
    let instruments = [
        BTreeMap::from([("close".into(), first)]),
        BTreeMap::from([("close".into(), second)]),
    ];
    let expected = [
        vec![None, Some((-1).into()), Some("10.5".parse().unwrap())],
        vec![None, Some(7.into()), Some(2.into())],
    ];
    assert_eq!(expr.evaluate_panel(&instruments).unwrap(), expected);
    for (inputs, expected) in instruments.iter().zip(expected) {
        assert_eq!(expr.evaluate_vector(inputs).unwrap(), expected);
    }
    let empty = BTreeMap::from([("close".to_owned(), Vec::new())]);
    assert!(expr.evaluate_vector(&empty).unwrap().is_empty());
    let empty_panel = expr.evaluate_panel(&[empty.clone(), empty]).unwrap();
    assert_eq!(empty_panel.len(), 2);
    assert!(empty_panel.iter().all(Vec::is_empty));
}

#[test]
fn single_q28_column_keeps_admission_through_final_quantization() {
    let asset = bind("$close").unwrap();
    let mut raw = vec![None; MAX_CELLS / 2 + 1];
    raw[0] = Some("1.0000000000015".parse().unwrap());
    let inputs = BTreeMap::from([("close".to_owned(), raw)]);
    let mut expected = inputs["close"].clone();
    expected[0] = Some("1.000000000002".parse().unwrap());
    assert_eq!(asset.expr().evaluate_vector(&inputs).unwrap(), expected);
    assert_eq!(asset.expr().evaluate_panel(&[inputs]).unwrap(), [expected]);
}

#[test]
fn cross_section_keeps_legacy_admission_and_cell_budget() {
    assert_eq!(
        bind("CSRank($close)").unwrap_err().to_string(),
        "FACTOR_EXPR_INVALID_PARAMETER"
    );
    let expr = FactorExpr::compile("CSDemean($close)").unwrap();
    let dag = &expr.dag;
    let columns = VectorColumns::new(dag);
    assert_eq!(columns.peak_cells(dag, MAX_CELLS / 2, 2), MAX_CELLS);
    assert_eq!(columns.peak_cells(dag, MAX_CELLS / 2 + 1, 2), MAX_CELLS + 2);
    let first = BTreeMap::from([("close".to_owned(), vec![Some(2.into())])]);
    let second = BTreeMap::from([("close".to_owned(), vec![Some(6.into())])]);
    assert_eq!(
        expr.evaluate_panel(&[first, second]).unwrap(),
        [vec![Some((-2).into())], vec![Some(2.into())]]
    );
    let large = BTreeMap::from([("close".to_owned(), vec![None; MAX_CELLS / 2 + 1])]);
    assert_eq!(
        expr.evaluate_panel(&[large.clone(), large])
            .unwrap_err()
            .to_string(),
        "FACTOR_EXPR_RESOURCE_BUDGET"
    );
}
