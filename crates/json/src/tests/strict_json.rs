use super::*;

#[test]
fn compact_record_reader_matches_strict_validation_and_original_bytes() {
    let equivalent = |raw: &[u8]| {
        let original = parse_record(raw, raw.len())
            .ok()
            .filter(|v| compact_matches(v, raw));
        let actual = parse_compact_record(raw, raw.len());
        assert_eq!(actual.ok(), original);
        if !raw.is_empty() {
            assert_eq!(
                parse_compact_record(raw, raw.len() - 1),
                Err(JsonError::ResourceLimit)
            );
        }
    };
    for raw in [
        r#"[{"a":1,"b":"中文"},{"n":90071992547409931234567890}]"#,
        r#"{"a":1,"a":1}"#,
        r#"{"b":2,"a":1}"#,
        r#"{"a":{"x":1,"x":2}}"#,
        r#"{"\u0061":1,"a":1}"#,
        r#"{"$serde_json::private::Number":"42"}"#,
        r#"{"\u0024serde_json::private::RawValue":"0"}"#,
        r#"{"!":1,"$serde_json::private::RawValue":"0"}"#,
        r#"{"msg":"a\nb\\c"}"#,
        "[1, 2]",
        "[1]0",
        "-0",
        "0.000000000000000001",
        "1e-4096",
        "1.0e+8",
        "false",
        "null",
        "{}",
        "",
        "[",
        "true ",
    ] {
        equivalent(raw.as_bytes());
    }
    equivalent(b"[\xff]");
    for depth in [126, 127, 128] {
        equivalent(format!("{}0{}", "[".repeat(depth), "]".repeat(depth)).as_bytes());
    }
}

#[test]
fn compact_semantic_bytes_exclude_only_the_requested_root_key() {
    let command = json!({"payload":[{"z":1,"command_id":"nested","a":[]}],"command_id":"original","account":"x"});
    assert_eq!(
        compact_without_root_member(&command, "command_id").unwrap(),
        br#"{"account":"x","payload":[{"a":[],"command_id":"nested","z":1}]}"#
    );
    assert_eq!(
        compact_without_root_member(&json!({"command_id":3}), "command_id").unwrap(),
        b"{}"
    );
}

#[test]
fn compact_comparison_rejects_changed_prefix_and_suffix() {
    let value = json!({"example":["西",true,37]});
    let raw = r#"{"example":["西",true,37]}"#.as_bytes();
    assert_eq!(compact_bytes(&value), raw);
    assert!(compact_matches(&value, raw));
    assert!(!compact_matches(&value, &raw[..raw.len() - 1]));
    assert!(!compact_matches(&value, br#"{"example": [0]}"#));
    assert!(!compact_matches(&value, &[raw, b" "].concat()));
}

fn limits() -> JsonLimits {
    JsonLimits {
        max_input_bytes: 4096,
        max_output_bytes: 4096,
        max_depth: 16,
        max_nodes: 128,
        max_object_members: 128,
        max_errors: 4,
        max_number_bytes: 64,
        max_abs_exponent: Some(64),
    }
}

#[test]
fn rejects_decoded_duplicate_keys_at_every_depth() {
    for input in [
        r#"{"a":1,"a":2}"#,
        r#"{"a":1,"\u0061":2}"#,
        r#"[{"a":{"x":1,"x":2}}]"#,
    ] {
        assert!(matches!(
            parse(input.as_bytes(), &limits()),
            Err(JsonError::DuplicateKey)
        ));
    }
}

#[test]
fn nested_object_member_budget_applies_to_raw_and_constructed_values() {
    let cap = JsonLimits {
        max_object_members: 1,
        ..limits()
    };
    assert!(parse(br#"{"a":{"b":1}}"#, &cap).is_ok());
    // 第二个不同的键已超预算，不应收集整个尾部才报告后面的重复键。
    for raw in [br#"{"a":1,"b":2,"a":3}"#, br#"{"b":1,"a":2,"b":3}"#] {
        assert_eq!(parse_value(raw, &cap), Err(JsonError::ResourceLimit));
    }
    assert!(matches!(
        parse(br#"{"a":{"b":1,"c":2}}"#, &cap),
        Err(JsonError::ResourceLimit)
    ));
    assert_eq!(
        encode(&json!({"a":{"b":1,"c":2}}), &cap),
        Err(JsonError::ResourceLimit)
    );
}

#[test]
fn marker_objects_remain_objects_and_numbers_remain_exact() {
    let input = r#"{"marker":{"$serde_json::private::Number":"12"},"raw":{"$serde_json::private::RawValue":"[1]"},"n":9007199254740993,"decimal":1.0000000000000001}"#;
    let document = parse(input.as_bytes(), &limits()).unwrap();
    assert_eq!(document.raw(), input);
    assert_eq!(
        parse_value(input.as_bytes(), &limits()).unwrap(),
        *document.value()
    );
    assert!(document.value()["marker"].is_object());
    assert!(document.value()["raw"].is_object());
    assert_eq!(document.value()["n"].as_u64(), Some(9007199254740993));
    assert_eq!(
        document.value()["decimal"].to_string(),
        "1.0000000000000001"
    );
}

#[test]
fn document_members_preserve_raw_tokens_without_reinterpreting_reserved_objects() {
    let raw = r#" { "values" : [ 1e+3 , {"$serde_json::private::RawValue":"[1]"} ] , "z" : -0 } "#;
    let document = parse(raw.as_bytes(), &limits()).unwrap();
    let fields = document.object_fields().unwrap();
    assert_eq!(fields["z"], "-0");
    assert_eq!(
        fields["values"],
        r#"[ 1e+3 , {"$serde_json::private::RawValue":"[1]"} ]"#
    );
    assert_eq!(
        document.value()["values"][1]["$serde_json::private::RawValue"],
        "[1]"
    );
    assert_eq!(
        parse_record(raw.as_bytes(), raw.len()),
        Err(JsonError::Syntax)
    );
    for malformed in [r#"{"x":1 "y":2}"#, "[0,]", "[0 1]", r#"{"x":1} []"#] {
        assert_eq!(
            parse_value(malformed.as_bytes(), &limits()),
            Err(JsonError::Syntax)
        );
    }
}

#[test]
fn malformed_input_is_distinct_from_resource_limits() {
    for raw in ["NaN", "[", "{} {}", "{\"x\":01}"] {
        assert!(matches!(
            parse(raw.as_bytes(), &limits()),
            Err(JsonError::Syntax)
        ));
    }
    let mut cap = limits();
    cap.max_input_bytes = 2;
    assert!(parse(b"{}", &cap).is_ok());
    assert!(matches!(parse(b" {}", &cap), Err(JsonError::ResourceLimit)));
}

#[test]
fn reader_work_counts_whole_input_and_each_raw_value() {
    // 正文通常已经按键排序。非规范顺序仍按解码后的键检查，不改变首个失败的归属。
    for raw in [
        r#"{"a":[0],"b":{"x":1,"x":2}}"#,
        r#"{"b":{"x":1,"x":2},"\u0061":[0]}"#,
    ] {
        let cap = JsonLimits {
            max_nodes: 2,
            ..limits()
        };
        assert_eq!(
            parse_value_with_work_limit(raw.as_bytes(), &cap, 4096),
            Err(JsonError::ResourceLimit),
        );
        assert_eq!(
            parse_value_with_work_limit(raw.as_bytes(), &limits(), 4096),
            Err(JsonError::DuplicateKey),
        );
    }
    let count = 33_000;
    let long = format!("[{}0]", "0,".repeat(count - 1));
    let mut cap = JsonLimits {
        max_input_bytes: long.len(),
        max_nodes: count + 1,
        ..limits()
    };
    let work = long.len() * 2 + count;
    let values = parse_value_with_work_limit(long.as_bytes(), &cap, work).unwrap();
    assert_eq!(values.as_array().unwrap().len(), count);
    assert_eq!(compact_bytes(&values), long.as_bytes());
    assert_eq!(
        parse_value_with_work_limit(long.as_bytes(), &cap, work - 1),
        Err(JsonError::ResourceLimit)
    );
    cap.max_nodes -= 2;
    assert_eq!(
        parse_value(long.as_bytes(), &cap),
        Err(JsonError::ResourceLimit)
    );
    let duplicate = format!(r#"[{{"a":1,"\u0061":2}},{}0]"#, "0,".repeat(count - 10));
    assert_eq!(duplicate.len(), cap.max_input_bytes + 1);
    assert_eq!(
        parse_value(duplicate.as_bytes(), &cap),
        Err(JsonError::ResourceLimit)
    );
    cap.max_input_bytes = duplicate.len();
    assert_eq!(
        parse_value(duplicate.as_bytes(), &cap),
        Err(JsonError::DuplicateKey)
    );
    let deep = format!(
        "{}\"{}\"{}",
        "[".repeat(127),
        "x".repeat(65_536),
        "]".repeat(127)
    );
    let mut depth_cap = JsonLimits {
        max_depth: 127,
        max_input_bytes: deep.len(),
        ..limits()
    };
    assert!(parse_value(deep.as_bytes(), &depth_cap).is_ok());
    depth_cap.max_depth -= 1;
    assert_eq!(
        parse_value(deep.as_bytes(), &depth_cap),
        Err(JsonError::ResourceLimit)
    );
    let many = (0..31)
        .map(|i| (format!("field-{i:02}"), json!([i])))
        .collect::<Map<_, _>>();
    let bytes = compact_bytes(&Value::Object(many.clone()));
    let decoded = parse_value_with_work_limit(&bytes, &limits(), 4096).unwrap();
    assert_eq!(decoded, Value::Object(many));
    assert_eq!(compact_bytes(&decoded), bytes);
    for value in decoded.as_object().unwrap().values() {
        let items = value.as_array().unwrap();
        assert_eq!(items.capacity(), items.len());
    }
    for (raw, work) in [
        (" {} ", 6),
        ("[ [],[] ]", 22),
        (r#"  {"a":[1,{"b":"币"}],"c":true}  "#, 100),
    ] {
        let regular = parse_value(raw.as_bytes(), &limits()).unwrap();
        let document = parse_with_work_limit(raw.as_bytes(), &limits(), work).unwrap();
        assert_eq!(document.raw(), raw);
        assert_eq!(document.value(), &regular);
        assert_eq!(
            parse_value_with_work_limit(raw.as_bytes(), &limits(), work),
            Ok(regular),
        );
        for insufficient in [0, work - 1] {
            assert!(matches!(
                parse_with_work_limit(raw.as_bytes(), &limits(), insufficient),
                Err(JsonError::ResourceLimit),
            ));
        }
    }
    let cap = JsonLimits {
        max_depth: 0,
        ..limits()
    };
    assert_eq!(
        parse_value_with_work_limit(b"[0]", &cap, 100),
        Err(JsonError::ResourceLimit),
    );
    assert_eq!(
        parse_value_with_work_limit(br#"{"a":1,"\u0061":2}"#, &limits(), 100),
        Err(JsonError::DuplicateKey),
    );
}

#[test]
fn borrowed_record_fields_preserve_raw_child_and_reject_ambiguous_envelope() {
    let line = r#"{"a":[1,{"b":"\"}"}],"nested":{},"z":-0}"#;
    let parts = record_fields(line, 3).unwrap();
    assert_eq!(parts["a"], r#"[1,{"b":"\"}"}]"#);
    assert_eq!(parts["z"], "-0");
    assert_eq!(record_fields(line, 2), Err(JsonError::ResourceLimit));
    for invalid in [
        r#"{"b":[],"a":1}"#,
        r#"{"a":1,"a":2}"#,
        r#"{"a": 1}"#,
        r#"{"a":[]}x"#,
    ] {
        assert!(record_fields(invalid, 3).is_err());
    }
}

#[test]
fn borrowed_raw_fields_are_lossless_direct_members() {
    use serde_json::value::RawValue;
    let raw: &RawValue =
        serde_json::from_str(r#"{"$serde_json::private::Number": -0, "nested": {"value":1e0}}"#)
            .unwrap();
    let fields = raw_object_fields(raw).unwrap();
    assert_eq!(fields["$serde_json::private::Number"].get(), "-0");
    assert_eq!(fields["nested"].get(), r#"{"value":1e0}"#);
    let duplicate: &RawValue = serde_json::from_str(r#"{"a":0,"\u0061":1}"#).unwrap();
    assert!(matches!(
        raw_object_fields(duplicate),
        Err(JsonError::DuplicateKey)
    ));
    let array: &RawValue = serde_json::from_str("[]").unwrap();
    assert!(matches!(raw_object_fields(array), Err(JsonError::Syntax)));
}

#[test]
fn encoding_without_root_member_checks_only_the_retained_tree() {
    let expected = br#"{"nested":{"fingerprint":1}}"#;
    let value = json!({"fingerprint": [[0]], "nested": {"fingerprint": 1}});
    let mut cap = JsonLimits {
        max_depth: 2,
        max_nodes: 3,
        max_object_members: 1,
        max_output_bytes: expected.len(),
        ..limits()
    };
    assert_eq!(
        encode_without_root_member(&value, "fingerprint", &cap).unwrap(),
        expected.as_slice()
    );
    assert_eq!(encode(&value, &cap), Err(JsonError::ResourceLimit));
    assert_eq!(
        encode_without_root_member(&Value::Null, "fingerprint", &cap),
        Err(JsonError::Syntax)
    );
    cap.max_depth -= 1;
    assert_eq!(
        encode_without_root_member(&value, "fingerprint", &cap),
        Err(JsonError::ResourceLimit)
    );
}

#[test]
fn bounds_depth_nodes_and_numeric_expansion_before_schema_arithmetic() {
    let mut cap = limits();
    cap.max_depth = 1;
    assert!(parse(b"[0]", &cap).is_ok());
    assert!(matches!(
        parse(b"[[0]]", &cap),
        Err(JsonError::ResourceLimit)
    ));
    cap = limits();
    cap.max_nodes = 2;
    assert!(parse(b"[0]", &cap).is_ok());
    assert!(matches!(
        parse(b"[0,1]", &cap),
        Err(JsonError::ResourceLimit)
    ));
    cap = limits();
    cap.max_number_bytes = 2;
    assert!(parse(b"12", &cap).is_ok());
    assert!(matches!(parse(b"123", &cap), Err(JsonError::ResourceLimit)));
    cap = limits();
    cap.max_abs_exponent = Some(2);
    assert!(parse(b"1e2", &cap).is_ok());
    for input in ["1e3", "1e-3", "1e999999999999999999999"] {
        assert!(matches!(
            parse(input.as_bytes(), &cap),
            Err(JsonError::ResourceLimit)
        ));
    }
    cap.max_abs_exponent = None;
    let finite_underflow = "1e-999999999999999999999";
    let value = parse_value(finite_underflow.as_bytes(), &cap).unwrap();
    assert_eq!(value.to_string(), finite_underflow);
    assert_eq!(value.as_f64(), Some(0.0));
    cap.max_number_bytes = finite_underflow.len() - 1;
    assert_eq!(
        parse_value(finite_underflow.as_bytes(), &cap),
        Err(JsonError::ResourceLimit)
    );
}

#[test]
fn encoding_sorts_nested_keys_preserves_types_and_returns_no_partial_result() {
    let value = parse(
        "{\"中\":\"币安🌕\",\"a\":{\"z\":1.5,\"b\":\"1.5\"}}".as_bytes(),
        &limits(),
    )
    .unwrap();
    let expected = "{\"a\":{\"b\":\"1.5\",\"z\":1.5},\"中\":\"币安🌕\"}";
    assert_eq!(
        encode(value.value(), &limits()).unwrap(),
        expected.as_bytes()
    );
    let mut cap = limits();
    cap.max_output_bytes = expected.len();
    assert!(encode(value.value(), &cap).is_ok());
    assert_eq!(check_encoding_limits(value.value(), &cap), Ok(()));
    cap.max_output_bytes -= 1;
    assert_eq!(encode(value.value(), &cap), Err(JsonError::ResourceLimit));
    assert_eq!(
        check_encoding_limits(value.value(), &cap),
        Err(JsonError::ResourceLimit)
    );

    cap.max_output_bytes = expected.len();
    cap.max_depth = 1;
    assert_eq!(
        check_encoding_limits(value.value(), &cap),
        Err(JsonError::ResourceLimit)
    );
}

fn check_fragment_limits(
    record: &Value,
    nodes: usize,
    deepest: usize,
    encode_fragment: impl Fn(&JsonLimits) -> Result<(Vec<u8>, usize), JsonError>,
) {
    let bytes = encode(record, &limits()).unwrap();
    let exact = JsonLimits {
        max_depth: deepest,
        max_nodes: nodes,
        max_object_members: 2,
        max_output_bytes: bytes.len(),
        ..limits()
    };
    let spare = JsonLimits {
        max_depth: deepest + 1,
        max_nodes: nodes + 1,
        max_object_members: 3,
        max_output_bytes: bytes.len() + 1,
        ..limits()
    };
    for cap in [&exact, &spare] {
        assert_eq!(encode_fragment(cap), Ok((bytes.clone(), nodes)));
    }
    for cap in [
        JsonLimits {
            max_depth: deepest - 1,
            ..exact.clone()
        },
        JsonLimits {
            max_nodes: nodes - 1,
            ..exact.clone()
        },
        JsonLimits {
            max_object_members: 1,
            ..exact.clone()
        },
        JsonLimits {
            max_output_bytes: bytes.len() - 1,
            ..exact
        },
    ] {
        assert_eq!(encode_fragment(&cap), Err(JsonError::ResourceLimit));
    }
}

#[test]
fn nested_record_encoding_preserves_bytes_nodes_and_limits() {
    let record = parse_value(
        r#"{"b":["币🌕\n",null,{"x":1e+3}],"a":true}"#.as_bytes(),
        &limits(),
    )
    .unwrap();
    check_fragment_limits(&record, 7, 7, |cap| encode_record_at(&record, 4, cap));
    for (length, exponent, valid) in [(3, 3, false), (4, 2, false), (4, 3, true), (5, 4, true)] {
        let cap = JsonLimits {
            max_number_bytes: length,
            max_abs_exponent: Some(exponent),
            ..limits()
        };
        let result = encode_record_at(&record, 4, &cap);
        if valid {
            assert_eq!(result, Ok((encode(&record, &cap).unwrap(), 7)));
        } else {
            assert_eq!(result, Err(JsonError::ResourceLimit));
        }
    }
}

#[test]
fn borrowed_string_map_matches_record_encoding_and_limits() {
    let entries = std::collections::BTreeMap::from([
        ("甲🌕".to_owned(), "a\tb".to_owned()),
        ("a\n".to_owned(), "币\"\\\u{1}".to_owned()),
        (String::new(), "省略".to_owned()),
    ]);
    let record = json!({"甲🌕":"a\tb", "a\n":"币\"\\\u{1}"});
    check_fragment_limits(&record, 3, 5, |cap| {
        encode_string_map_at(entries.iter().filter(|(key, _)| !key.is_empty()), 4, cap)
    });
    let cap = JsonLimits {
        max_nodes: 1,
        max_object_members: 0,
        max_depth: 0,
        max_output_bytes: 2,
        ..limits()
    };
    assert_eq!(
        encode_string_map_at(std::iter::empty(), 0, &cap),
        Ok((b"{}".to_vec(), 1))
    );
    assert_eq!(
        encode_string_map_at(entries.iter(), 0, &cap),
        Err(JsonError::ResourceLimit)
    );
}

#[test]
fn record_fragments_enforce_absolute_container_depth() {
    let cap = JsonLimits {
        max_depth: usize::MAX,
        ..limits()
    };
    let entries = std::collections::BTreeMap::from([("a".to_owned(), "b".to_owned())]);
    assert_eq!(
        encode_record_at(&Value::Null, 127, &cap),
        Ok((b"null".to_vec(), 1))
    );
    assert_eq!(
        encode_record_at(&json!([[0]]), 125, &cap),
        Ok((b"[[0]]".to_vec(), 3))
    );
    assert_eq!(
        encode_record_at(&json!([[0]]), 126, &cap),
        Err(JsonError::ResourceLimit)
    );
    assert_eq!(
        encode_string_map_at(entries.iter(), 126, &cap),
        Ok((br#"{"a":"b"}"#.to_vec(), 2))
    );
    for depth in [127, 128, usize::MAX] {
        assert_eq!(
            encode_record_at(&json!({}), depth, &cap),
            Err(JsonError::ResourceLimit)
        );
        assert_eq!(
            encode_string_map_at(std::iter::empty(), depth, &cap),
            Err(JsonError::ResourceLimit)
        );
    }
    assert_eq!(
        encode_record_at(&Value::Null, 128, &cap),
        Err(JsonError::ResourceLimit)
    );
}

#[test]
fn record_fragments_reject_reserved_first_keys_and_nonincreasing_maps() {
    for marker in [
        "$serde_json::private::Number",
        "$serde_json::private::RawValue",
    ] {
        let mut entries = std::collections::BTreeMap::from([(marker.to_owned(), "12".to_owned())]);
        let record = json!({(marker):"12"});
        assert_eq!(
            encode_record_at(&record, 1, &limits()),
            Err(JsonError::Syntax)
        );
        assert_eq!(
            encode_string_map_at(entries.iter(), 1, &limits()),
            Err(JsonError::Syntax)
        );
        entries.insert("!".to_owned(), "ok".to_owned());
        let allowed = json!({"!":"ok", (marker):"12"});
        let expected = Ok((encode(&allowed, &limits()).unwrap(), 3));
        assert_eq!(encode_record_at(&allowed, 1, &limits()), expected);
        assert_eq!(encode_string_map_at(entries.iter(), 1, &limits()), expected);
    }
    let a = "a".to_owned();
    let b = "b".to_owned();
    assert_eq!(
        encode_string_map_at([(&b, &a), (&a, &b)].into_iter(), 0, &limits()),
        Err(JsonError::Syntax)
    );
    assert_eq!(
        encode_string_map_at([(&a, &a), (&a, &b)].into_iter(), 0, &limits()),
        Err(JsonError::DuplicateKey)
    );
}

#[test]
fn encoding_preserves_number_spelling_and_decodes_unicode_before_sorting() {
    for (raw, expected) in [
        ("1", "1"),
        ("1.0", "1.0"),
        ("1e0", "1e+0"),
        ("1e+0", "1e+0"),
        ("-0", "-0"),
        ("0", "0"),
        ("-0.0", "-0.0"),
        ("1e-7", "1e-7"),
        ("18446744073709551616", "18446744073709551616"),
    ] {
        let value = parse_value(raw.as_bytes(), &limits()).unwrap();
        assert!(value.is_number());
        assert_eq!(
            encode(&value, &limits()).unwrap(),
            expected.as_bytes(),
            "{raw}"
        );
    }
    let value = parse_value(
        br#" { "\u5907\u6ce8":"\u5e01\u5b89\ud83c\udf15", "x":1.0, "n":-0.0, "e":1e-7 } "#,
        &limits(),
    )
    .unwrap();
    assert_eq!(
        encode(&value, &limits()).unwrap(),
        r#"{"e":1e-7,"n":-0.0,"x":1.0,"备注":"币安🌕"}"#.as_bytes(),
    );
}

#[cfg(feature = "schema")]
fn catalog(raw: &str) -> Result<SchemaCatalog, JsonError> {
    SchemaCatalog::compile(
        &[SchemaResource {
            id: "urn:test:record:1",
            json: raw,
        }],
        &schema_limits(),
    )
}

#[cfg(feature = "schema")]
fn schema_limits() -> SchemaLimits {
    SchemaLimits {
        document: limits(),
        max_resources: 4,
        max_total_bytes: 4096,
        max_regex_bytes: 1024 * 1024,
        max_regex_backtracks: 100_000,
    }
}

#[test]
#[cfg(feature = "schema")]
fn schema_arithmetic_requires_an_exponent_bound() {
    let cap = JsonLimits {
        max_abs_exponent: None,
        ..limits()
    };
    let resource = SchemaResource {
        id: "urn:test:record:1",
        json: "true",
    };
    assert!(matches!(
        SchemaCatalog::compile(
            &[resource],
            &SchemaLimits {
                document: cap.clone(),
                ..schema_limits()
            }
        ),
        Err(JsonError::ResourceLimit)
    ));
    let validator = catalog("true").unwrap();
    assert_eq!(
        validator.validate(resource.id, &json!(1), &cap),
        Err(JsonError::ResourceLimit)
    );
    assert!(matches!(
        validator.parse_and_validate(resource.id, b"1", &cap),
        Err(JsonError::ResourceLimit)
    ));
}

#[test]
#[cfg(feature = "schema")]
fn standard_validation_is_exact_and_does_not_fill_defaults() {
    let validator = catalog(r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","$id":"urn:test:record:1","type":"object","properties":{"n":{"type":"integer","maximum":9007199254740992},"label":{"type":"string","default":"x"}},"required":["n"],"additionalProperties":false}"#).unwrap();
    for input in [r#"{"n":1}"#, r#"{"n":1.0}"#, r#"{"n":9007199254740992}"#] {
        let doc = validator
            .parse_and_validate("urn:test:record:1", input.as_bytes(), &limits())
            .unwrap();
        assert!(doc.value().get("label").is_none());
    }
    for input in [
        r#"{"n":9007199254740993}"#,
        r#"{"n":"1"}"#,
        r#"{"n":1,"unknown":2}"#,
    ] {
        assert!(matches!(
            validator.parse_and_validate("urn:test:record:1", input.as_bytes(), &limits()),
            Err(JsonError::SchemaViolation { .. })
        ));
    }
    let validator = catalog(r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","$id":"urn:test:record:1","type":"number","maximum":1.0000000000000001}"#).unwrap();
    assert!(
        validator
            .parse_and_validate("urn:test:record:1", b"1.0000000000000001", &limits())
            .is_ok()
    );
    assert!(matches!(
        validator.parse_and_validate("urn:test:record:1", b"1.0000000000000002", &limits()),
        Err(JsonError::SchemaViolation { .. })
    ));
}

#[test]
#[cfg(feature = "schema")]
fn schema_catalog_rejects_missing_references_and_unknown_formats() {
    for body in [
        r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","$id":"urn:test:record:1","$ref":"https://example.invalid/missing"}"#,
        r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","$id":"urn:test:record:1","$ref":"file:///etc/passwd"}"#,
        r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","$id":"urn:test:record:1","$ref":"https://json-schema.invalid/onlyalpha/bundled-meta-schemas#/allOf/0"}"#,
        r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","$id":"urn:test:record:1","format":"not-a-format"}"#,
        r#"{"$schema":"http://json-schema.org/draft-07/schema#","$id":"urn:test:record:1","type":"string"}"#,
        r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","$id":"urn:test:record:1","type":"unknown"}"#,
    ] {
        assert!(matches!(catalog(body), Err(JsonError::SchemaInvalid)));
    }
    let validator = catalog(r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","$id":"urn:test:record:1","type":"string","format":"date"}"#).unwrap();
    assert!(
        validator
            .parse_and_validate("urn:test:record:1", br#""2026-12-02""#, &limits())
            .is_ok()
    );
    assert!(matches!(
        validator.parse_and_validate("urn:test:record:1", br#""2026-99-99""#, &limits()),
        Err(JsonError::SchemaViolation { .. })
    ));
    assert!(matches!(
        validator.validate("urn:missing", &Value::Null, &limits()),
        Err(JsonError::SchemaMissing)
    ));
}

#[test]
#[cfg(feature = "schema")]
fn registered_references_work_and_identity_conflicts_fail_closed() {
    let first = r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","$id":"urn:test:a:1","$ref":"urn:test:b:1"}"#;
    let second = r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","$id":"urn:test:b:1","type":"integer"}"#;
    let cap = SchemaLimits {
        max_resources: 2,
        ..schema_limits()
    };
    let validator = SchemaCatalog::compile(
        &[
            SchemaResource {
                id: "urn:test:a:1",
                json: first,
            },
            SchemaResource {
                id: "urn:test:b:1",
                json: second,
            },
        ],
        &cap,
    )
    .unwrap();
    assert!(
        validator
            .parse_and_validate("urn:test:a:1", b"12", &limits())
            .is_ok()
    );
    assert!(matches!(
        SchemaCatalog::compile(
            &[
                SchemaResource {
                    id: "urn:test:a:1",
                    json: first
                },
                SchemaResource {
                    id: "urn:test:a:1",
                    json: second
                }
            ],
            &cap
        ),
        Err(JsonError::SchemaInvalid)
    ));
    let cap = SchemaLimits {
        max_resources: 1,
        ..cap
    };
    assert!(matches!(
        SchemaCatalog::compile(
            &[
                SchemaResource {
                    id: "urn:test:a:1",
                    json: first
                },
                SchemaResource {
                    id: "urn:test:b:1",
                    json: second
                }
            ],
            &cap
        ),
        Err(JsonError::ResourceLimit)
    ));
}

#[test]
#[cfg(feature = "schema")]
fn unused_schema_declarations_are_checked_but_literal_data_is_untouched() {
    for body in [
        r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","$id":"urn:test:record:1","$defs":{"unused":{"format":"not-a-format"}}}"#,
        r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","$id":"urn:test:record:1","$defs":{"unused":{"$schema":"http://json-schema.org/draft-07/schema#"}}}"#,
        r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","$id":"urn:test:record:1","$vocabulary":{"urn:unsupported":true}}"#,
        r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","$id":"urn:test:record:1","$defs":{"unused":{"$ref":"urn:missing"}}}"#,
        r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$id":"urn:test:record:1","$defs":{"unused":{"$ref":"#/$defs/missing"}}}"##,
        r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","$id":"urn:test:record:1","$defs":{"unused":{"$dynamicRef":"urn:missing"}}}"#,
        r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$id":"urn:test:record:1","$defs":{"unused":{"$dynamicRef":"#missing"}}}"##,
    ] {
        assert!(
            matches!(catalog(body), Err(JsonError::SchemaInvalid)),
            "{body}"
        );
    }
    let body = r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","$id":"urn:test:record:1","enum":[{"$id":"urn:literal","$schema":"data","format":"data"}],"$vocabulary":{"urn:optional":false}}"#;
    let validator = catalog(body).unwrap();
    assert!(
        validator
            .validate(
                "urn:test:record:1",
                &json!({"$id":"urn:literal","$schema":"data","format":"data"}),
                &limits()
            )
            .is_ok()
    );
}

#[test]
#[cfg(feature = "schema")]
fn references_resolve_in_the_nested_resource_scope() {
    let validator = catalog(
        r##"{
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": "urn:test:record:1",
        "$defs": {
            "inner": {
                "$id": "https://example.invalid/schemas/inner",
                "$defs": {
                    "rule": {"$dynamicAnchor": "integer", "type": "integer"},
                    "unused": {"$ref": "#/$defs/rule"}
                },
                "$dynamicRef": "#integer"
            }
        },
        "$ref": "https://example.invalid/schemas/inner"
    }"##,
    )
    .unwrap();
    assert!(
        validator
            .parse_and_validate("urn:test:record:1", b"1", &limits())
            .is_ok()
    );
    assert!(matches!(
        validator.parse_and_validate("urn:test:record:1", b"1.5", &limits()),
        Err(JsonError::SchemaViolation { .. })
    ));
}

#[test]
#[cfg(feature = "schema")]
fn bundled_meta_schema_references_resolve_without_other_resources() {
    for (id, keyword) in [
        ("urn:test:record:1", "$ref"),
        ("https://example.invalid/record", "$dynamicRef"),
    ] {
        let body = format!(
            r#"{{"$schema":"https://json-schema.org/draft/2020-12/schema","$id":"{id}","{keyword}":"https://json-schema.org/draft/2020-12/schema"}}"#
        );
        let validator =
            SchemaCatalog::compile(&[SchemaResource { id, json: &body }], &schema_limits())
                .unwrap();
        assert!(
            validator
                .parse_and_validate(id, br#"{"type":"string"}"#, &limits())
                .is_ok()
        );
        assert!(matches!(
            validator.parse_and_validate(id, br#"{"type":42}"#, &limits()),
            Err(JsonError::SchemaViolation { .. })
        ));
    }
}

#[test]
#[cfg(feature = "schema")]
fn caller_cannot_replace_a_bundled_meta_schema() {
    for id in [
        "https://JSON-SCHEMA.org/draft/2019-09/schema",
        "https://json-schema.org/draft/2019-09/meta/core",
        "http://json-schema.org/draft-07/schema",
        "https://json-schema.org/draft/2020-12/schema",
    ] {
        assert!(
            matches!(
                SchemaCatalog::compile(&[SchemaResource { id, json: "true" }], &schema_limits()),
                Err(JsonError::SchemaInvalid)
            ),
            "{id}"
        );
    }
}

#[test]
#[cfg(feature = "schema")]
fn nested_resource_and_anchor_identity_conflicts_are_rejected() {
    let a = r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","$id":"urn:test:a:1","$defs":{"x":{"$id":"urn:test:b:1","type":"string"}},"$ref":"urn:test:b:1"}"#;
    let b = r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","$id":"urn:test:b:1","type":"integer"}"#;
    assert!(matches!(
        SchemaCatalog::compile(
            &[
                SchemaResource {
                    id: "urn:test:a:1",
                    json: a
                },
                SchemaResource {
                    id: "urn:test:b:1",
                    json: b
                }
            ],
            &schema_limits()
        ),
        Err(JsonError::SchemaInvalid)
    ));
    let body = r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","$id":"urn:test:record:1","$defs":{"a":{"$anchor":"same","type":"string"},"b":{"$anchor":"same","type":"integer"}}}"#;
    assert!(matches!(catalog(body), Err(JsonError::SchemaInvalid)));
}

#[test]
#[cfg(feature = "schema")]
fn existing_values_and_catalog_bytes_obey_their_own_budgets() {
    let validator = catalog("true").unwrap();
    let mut cap = limits();
    cap.max_input_bytes = 4;
    assert!(
        validator
            .validate("urn:test:record:1", &json!("aa"), &cap)
            .is_ok()
    );
    assert!(matches!(
        validator.validate("urn:test:record:1", &json!("aaa"), &cap),
        Err(JsonError::ResourceLimit)
    ));
    let resource = SchemaResource {
        id: "urn:test:record:1",
        json: "true",
    };
    let mut cap = schema_limits();
    cap.max_total_bytes = resource.id.len() + resource.json.len();
    assert!(SchemaCatalog::compile(&[resource], &cap).is_ok());
    cap.max_total_bytes -= 1;
    assert!(matches!(
        SchemaCatalog::compile(&[resource], &cap),
        Err(JsonError::ResourceLimit)
    ));
}

#[test]
#[cfg(feature = "schema")]
fn raw_input_is_charged_only_for_its_original_bytes_and_lexeme() {
    let validator = catalog("true").unwrap();
    let input = b"1e1";
    for cap in [
        JsonLimits {
            max_input_bytes: input.len(),
            ..limits()
        },
        JsonLimits {
            max_number_bytes: input.len(),
            ..limits()
        },
    ] {
        let document = validator
            .parse_and_validate("urn:test:record:1", input, &cap)
            .unwrap();
        assert_eq!(document.raw().as_bytes(), input);
        assert!(matches!(
            validator.validate("urn:test:record:1", document.value(), &cap),
            Err(JsonError::ResourceLimit)
        ));
    }
}

#[test]
#[cfg(feature = "schema")]
fn bounded_diagnostics_do_not_expose_instance_values() {
    let validator = catalog(r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","$id":"urn:test:record:1","type":"object","properties":{"a":{"type":"integer"},"b":{"type":"integer"}}}"#).unwrap();
    let mut cap = limits();
    cap.max_errors = 1;
    let error = validator
        .validate(
            "urn:test:record:1",
            &json!({"a":"SECRET_A","b":"SECRET_B"}),
            &cap,
        )
        .unwrap_err();
    let JsonError::SchemaViolation {
        ref issues,
        truncated,
    } = error
    else {
        panic!("{error:?}")
    };
    assert_eq!(issues.len(), 1);
    assert!(truncated);
    assert_eq!(issues[0].instance_path, "/a");
    assert_eq!(issues[0].schema_path, "/properties/a/type");
    assert!(!format!("{error:?} {error}").contains("SECRET"));
    cap.max_errors = 0;
    assert!(matches!(
        validator.validate("urn:test:record:1", &Value::Null, &cap),
        Err(JsonError::ResourceLimit)
    ));
}

#[test]
#[cfg(feature = "schema")]
fn regex_budget_exhaustion_is_unavailable_instead_of_invalid() {
    let body = r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","$id":"urn:test:record:1","type":"string","pattern":"(?<=ab)c"}"#;
    let cap = SchemaLimits {
        max_regex_backtracks: 1,
        ..schema_limits()
    };
    let validator = SchemaCatalog::compile(
        &[SchemaResource {
            id: "urn:test:record:1",
            json: body,
        }],
        &cap,
    )
    .unwrap();
    assert!(matches!(
        validator.validate("urn:test:record:1", &json!("abc"), &limits()),
        Err(JsonError::ResourceLimit)
    ));
}
