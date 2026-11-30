use super::*;
use crate::TypeReference;

#[test]
fn calculation_type_rejects_retired_strategy_predicates() {
    assert!(
        TypeReference::new("PREDICATE", "onlyalpha.predicate.internal.boolean.and", "1").is_err()
    );
    for kind in ["INDICATOR", "FACTOR", "TARGET"] {
        assert!(TypeReference::new(kind, "onlyalpha.calculation.value", "1").is_ok());
    }
}

#[test]
fn graph_edges_require_exact_semantics_and_units() {
    let output = json!({"data_type":"DECIMAL", "nullable":false, "dimensions":["TIME"], "semantic_type":"PRICE", "unit":"CNY"});
    assert!(compatible(&output, &output));
    let mut input = output.clone();
    input["semantic_type"] = json!("PREDICATE_OPERAND");
    assert!(!compatible(&output, &input));
    input["unit"] = json!("EUR");
    assert!(!compatible(&output, &input));
    input["semantic_type"] = json!("PRICE");
    assert!(!compatible(&output, &input));
}
