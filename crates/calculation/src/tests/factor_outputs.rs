use crate::{Definition, Graph, TypeDefinition, product};
use serde_json::{Value, json};

const WORK: usize = 32_768;

fn type_record(kind: &str, factor_kind: Option<&str>, names: &[&str]) -> Value {
    let outputs = names
        .iter()
        .map(|name| {
            json!({
                "name": name,
                "data_type": "DECIMAL",
                "nullable": true,
                "dimensions": ["TIME"],
                "semantic_type": "NUMERIC_SERIES",
                "unit": null
            })
        })
        .collect::<Vec<_>>();
    json!({
        "schema_version": 1,
        "kind": kind,
        "type_id": "onlyalpha.calculation.signal",
        "semantic_version": "1",
        "parameters": [],
        "inputs": [],
        "outputs": outputs,
        "missing_values": "PROPAGATE",
        "timestamp": "EVENT_TIME",
        "numeric": {
            "representation": "DECIMAL",
            "precision": 28,
            "output_quantum": null,
            "rounding": "ROUND_HALF_EVEN"
        },
        "factor_kind": factor_kind,
        "execution_shape": factor_kind.unwrap_or("TIME_SERIES")
    })
}

fn definition_record(type_record: &Value, version: u8) -> Value {
    let mut record = type_record.as_object().unwrap().clone();
    record.remove("execution_shape");
    record.insert("schema_version".into(), json!(version));
    record.insert("parameters".into(), json!({}));
    record.insert("input_bindings".into(), json!({}));
    record.insert("extensions".into(), json!({}));
    record.insert(
        "warmup".into(),
        json!({
            "minimum_observations": 1,
            "ready_condition": "first valid observation",
            "pre_ready_output": "NULL",
            "initialization": "first valid observation"
        }),
    );
    Value::Object(record)
}

fn declaration_record(type_record: &Value, names: &[&str]) -> Value {
    let mut descriptor = type_record.as_object().unwrap().clone();
    descriptor.remove("schema_version");
    let bounds = names
        .iter()
        .map(|name| ((*name).into(), Value::Null))
        .collect();
    descriptor.insert("semantic_bounds".into(), Value::Object(bounds));
    json!({"schema_version": 1, "descriptor": descriptor, "parameter_values": []})
}

fn graph_record(definition: &Value) -> Value {
    json!({"schema_version": 1, "nodes": [{"definition": definition, "alias": null}]})
}

#[test]
fn calculation_readers_require_one_factor_output_and_preserve_other_kinds() {
    for (kind, shape) in [
        ("FACTOR", Some("TIME_SERIES")),
        ("FACTOR", Some("CROSS_SECTION")),
        ("INDICATOR", None),
        ("TARGET", None),
    ] {
        for names in [&[][..], &["value"][..], &["value", "secondary"][..]] {
            let accepted = !names.is_empty() && (kind != "FACTOR" || names.len() == 1);
            let type_record = type_record(kind, shape, names);
            let internal = definition_record(&type_record, 3);
            let product = definition_record(&type_record, 2);
            let declaration = declaration_record(&type_record, names);
            assert_eq!(
                TypeDefinition::from_record(&type_record).is_ok(),
                accepted,
                "{kind} {shape:?} {names:?} type"
            );
            assert_eq!(
                Definition::from_record(&internal).is_ok(),
                accepted,
                "{kind} {shape:?} {names:?} definition"
            );
            assert_eq!(
                Graph::from_record(&graph_record(&internal)).is_ok(),
                accepted,
                "{kind} {shape:?} {names:?} graph"
            );
            assert_eq!(
                product::TypeDeclaration::from_record(&declaration, WORK).is_ok(),
                accepted,
                "{kind} {shape:?} {names:?} product type"
            );
            assert_eq!(
                product::Definition::from_record(&product, WORK).is_ok(),
                accepted,
                "{kind} {shape:?} {names:?} product definition"
            );
            assert_eq!(
                product::Graph::from_record(&graph_record(&product), WORK).is_ok(),
                accepted,
                "{kind} {shape:?} {names:?} product graph"
            );
        }
    }
}

#[test]
fn a_valid_product_factor_declaration_rejects_a_resolved_second_output() {
    let names = &["value"];
    let record = type_record("FACTOR", Some("TIME_SERIES"), names);
    let declaration =
        product::TypeDeclaration::from_record(&declaration_record(&record, names), WORK).unwrap();
    let definition = definition_record(&record, 2);
    assert_eq!(
        declaration
            .validate_candidate(&definition, WORK)
            .unwrap()
            .to_record(),
        definition
    );
    let second = type_record("FACTOR", Some("TIME_SERIES"), &["value", "secondary"]);
    assert_eq!(
        declaration.validate_candidate(&definition_record(&second, 2), WORK),
        Err(product::Error::Invalid)
    );
}
