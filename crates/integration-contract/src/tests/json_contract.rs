use super::{
    Category, Descriptor, Error,
    authoring::{PluginProjection, Registration},
    configuration_identity, probe_identity,
};
use serde_json::{Value, value::RawValue};

const WORK: usize = 64 * 1024;
const MANIFEST: &str = r#"{
  "capabilities": [
    "HISTORICAL_BARS"
  ],
  "category": "DATA_SOURCE",
  "configuration_contract": {
    "fields": [
      {
        "advanced": false,
        "default": null,
        "description": "",
        "display_name": "Key",
        "enum_values": [],
        "exclusive_minimum": false,
        "field_id": "api_key",
        "maximum": null,
        "minimum": null,
        "required": true,
        "secret": true,
        "value_kind": "STRING"
      },
      {
        "advanced": false,
        "default": 1,
        "description": "",
        "display_name": "Count",
        "enum_values": [],
        "exclusive_minimum": false,
        "field_id": "count",
        "maximum": 5,
        "minimum": 1,
        "required": false,
        "secret": false,
        "value_kind": "INTEGER"
      }
    ],
    "fingerprint": "a099a9b1fb0eb1f6bacce377b36e8c12df948af58b4a0e43bd61240b1390260d",
    "schema_version": 1
  },
  "description": "Sample descriptor",
  "display_name": "Sample",
  "implementation_id": "sample-feed",
  "implementation_version": "1",
  "probe_contract": {
    "default_probe_instrument": "BTCUSDT",
    "fingerprint": "07e6e86d5bbc8b708673e06aa6c521613fe5e23da99527fffc2852547bed7358",
    "probe_checks": [
      "CONNECTIVITY"
    ],
    "probe_mode": "DEFAULT_INSTRUMENT",
    "probe_version": 1,
    "user_selectable_probe_instrument": true
  },
  "provider_id": "sample",
  "public_api_version": "1.1",
  "schema_version": 1,
  "type_id": "sample.spot"
}"#;

fn error(input: &str, work: usize) -> Error {
    match Descriptor::from_json(input, work) {
        Ok(_) => panic!("invalid descriptor was accepted"),
        Err(error) => error,
    }
}

#[test]
fn declared_schema_keeps_original_body_and_independent_identities() {
    let descriptor = Descriptor::from_json(MANIFEST, WORK).unwrap();
    assert_eq!(descriptor.document().get(), MANIFEST);
    // 独立按 v2 域和排序紧凑 JSON 计算。
    assert_eq!(
        descriptor.fingerprint(),
        "34ea0a0a8ed5acea688d5b017312041032cc5a4c1e2fd3c0e37421c106fbfed6"
    );
    assert_eq!(
        descriptor.configuration_fingerprint(),
        "a099a9b1fb0eb1f6bacce377b36e8c12df948af58b4a0e43bd61240b1390260d"
    );
    let probe = descriptor.probe().unwrap();
    assert_eq!(
        probe.fingerprint(),
        "07e6e86d5bbc8b708673e06aa6c521613fe5e23da99527fffc2852547bed7358"
    );
    assert_eq!(probe.default_instrument(), "BTCUSDT");
}

#[test]
fn configured_probe_checks_the_declared_enum_and_api_version() {
    let mut manifest: Value = serde_json::from_str(MANIFEST).unwrap();
    manifest["public_api_version"] = "1.2".into();
    manifest["configuration_contract"] = serde_json::json!({
        "schema_version": 1,
        "fields": [{
            "field_id": "venue", "value_kind": "ENUM", "required": false, "default": "XSHG",
            "secret": false, "advanced": false, "display_name": "Venue", "description": "",
            "enum_values": ["XSHE", "XSHG"], "minimum": null, "maximum": null,
            "exclusive_minimum": false
        }],
        "fingerprint": "f66cbd66d277414f3c641815242eb965004602eebb643f1321a0e293e3776bfd"
    });
    manifest["probe_contract"] = serde_json::json!({
        "probe_version": 2, "probe_mode": "DEFAULT_INSTRUMENT",
        "default_probe_instrument": "600000.XSHG", "user_selectable_probe_instrument": true,
        "probe_checks": ["CONNECTIVITY"],
        "configured_instruments": {
            "field_id": "venue", "instruments": {"XSHE": "000001.XSHE", "XSHG": "600000.XSHG"}
        },
        "fingerprint": "47c25033ce33c452c64439f6e96ad26ae3e27042943f28b2b9a743fa35fa592d"
    });
    let descriptor = Descriptor::from_json(&manifest.to_string(), WORK).unwrap();
    let probe = descriptor.probe().unwrap();
    assert_eq!(probe.configuration_field(), Some("venue"));
    assert_eq!(
        probe.instrument_for(Some("XSHE"), None).unwrap(),
        "000001.XSHE"
    );
    assert!(matches!(
        probe.instrument_for(Some("XSHE"), Some("600000.XSHG")),
        Err(Error::Probe)
    ));
    manifest["public_api_version"] = "1.1".into();
    assert_eq!(error(&manifest.to_string(), WORK), Error::Probe);
}

#[test]
fn descriptor_distinguishes_structure_and_budget_failures() {
    let mut document: Value = serde_json::from_str(MANIFEST).unwrap();
    document["unexpected"] = Value::Null;
    assert_eq!(error(&document.to_string(), WORK), Error::Type);
    document.as_object_mut().unwrap().remove("unexpected");

    document["configuration_contract"]["fields"][0]
        .as_object_mut()
        .unwrap()
        .remove("required");
    assert_eq!(error(&document.to_string(), WORK), Error::Configuration);
    document["configuration_contract"]["fields"][0]["required"] = true.into();
    document["probe_contract"]["probe_version"] = 2.into();
    assert_eq!(error(&document.to_string(), WORK), Error::Probe);

    let duplicate = MANIFEST.replace(
        r#""field_id": "count""#,
        r#""field_id":"count","field_\u0069d":"count""#,
    );
    assert_ne!(duplicate, MANIFEST);
    assert_eq!(error(&duplicate, WORK), Error::Type);
    assert_eq!(error(MANIFEST, 0), Error::Unavailable);
    assert_eq!(error(MANIFEST, MANIFEST.len()), Error::Unavailable);

    for mismatched in [
        "59525da7966fde0da4492f926c7e972d1410b62b98329bedcc9edb8dabf65f28",
        "07e6e86d5bbc8b708673e06aa6c521613fe5e23da99527fffc2852547bed7358",
    ] {
        let wrong_component = MANIFEST.replace(
            "a099a9b1fb0eb1f6bacce377b36e8c12df948af58b4a0e43bd61240b1390260d",
            mismatched,
        );
        assert_eq!(error(&wrong_component, WORK), Error::Type);
    }
}

fn numeric_declaration(literal: &str) -> String {
    MANIFEST
        .replace(r#""value_kind": "INTEGER""#, r#""value_kind": "NUMBER""#)
        .replace(r#""minimum": 1"#, r#""minimum": null"#)
        .replace(r#""default": 1"#, &format!(r#""default": {literal}"#))
}

#[test]
fn declaration_v2_fingerprints_bind_exact_numeric_representations() {
    let mut preceding_exponent = None;
    for (literal, configuration_sha) in [
        (
            "1",
            "d4bfa357313f2d59178d837b529720dad5ef2627b531559c55f75b30590183fa",
        ),
        (
            "1.0",
            "ddf149f99942ff124e1726164a53b2cb1652bdaa72922053a09cf1c20138fa51",
        ),
        (
            "1e0",
            "eb4197b39e5959b7b45a1013be9c4f707a00d76ad88ada86f034327637dd0f3e",
        ),
        (
            "1e+0",
            "eb4197b39e5959b7b45a1013be9c4f707a00d76ad88ada86f034327637dd0f3e",
        ),
        (
            "-0",
            "1d9f3699309e9613dff347ff1df701d6385b1cb35956b4de9ffc48070eed3e74",
        ),
        (
            "0",
            "8bafb287d3484a5a318eadc91b40028d47dc2a47054c20a8717944eb8243118b",
        ),
        (
            "-0.0",
            "dbab3490db0c2fa50897520cdf9796f36996493e54d79d4035f3cff0a84c5141",
        ),
    ] {
        let document = numeric_declaration(literal).replace(
            "a099a9b1fb0eb1f6bacce377b36e8c12df948af58b4a0e43bd61240b1390260d",
            configuration_sha,
        );
        let descriptor = Descriptor::from_json(&document, WORK).unwrap();
        assert_eq!(
            descriptor.configuration_fingerprint(),
            configuration_sha,
            "{literal}"
        );
        if literal == "1e0" {
            preceding_exponent = Some(descriptor.fingerprint().to_owned());
        } else if literal == "1e+0" {
            assert_eq!(
                preceding_exponent.as_deref(),
                Some(descriptor.fingerprint())
            );
        }
        let repr = serde_json::from_str::<Value>(&document)
            .unwrap()
            .to_string();
        let compact = Descriptor::from_json(&repr, WORK).unwrap();
        assert_eq!(descriptor.fingerprint(), compact.fingerprint());
    }
}

#[test]
fn component_identities_skip_the_own_fingerprint_and_bound_the_retained_tree() {
    let content = serde_json::json!({"nested": {"fingerprint": 1}});
    let deep = (0..65).fold(Value::Null, |value, _| Value::Array(vec![value]));
    let mut with_fingerprint = content.clone();
    with_fingerprint["fingerprint"] = deep.clone();
    let mut deep_content = content.clone();
    deep_content["nested"] = deep;
    let other_content = serde_json::json!({"nested": {"fingerprint": 2}});

    for identity in [configuration_identity, probe_identity] {
        let expected = identity(&content, WORK).unwrap();
        assert_eq!(identity(&with_fingerprint, WORK).unwrap(), expected);
        assert_ne!(identity(&other_content, WORK).unwrap(), expected);
        assert_eq!(identity(&deep_content, WORK), Err(Error::Unavailable));
    }
}

#[test]
fn nonfinite_declared_numbers_are_type_errors_before_schema_checks() {
    assert_eq!(error(&numeric_declaration("1e309"), WORK), Error::Type);
    assert_eq!(error(&numeric_declaration("1e4097"), WORK), Error::Type);
    assert_eq!(
        error(&numeric_declaration("1e-4097"), WORK),
        Error::Unavailable
    );
}

fn registration(validator: fn(&RawValue, usize) -> Result<(), Error>) -> Registration {
    let projection = PluginProjection::new(
        Category::DataSource,
        "sample-feed",
        "1",
        "1.1",
        vec!["HISTORICAL_BARS".into()],
    )
    .unwrap();
    Registration::new(
        projection,
        Descriptor::from_json(MANIFEST, WORK).unwrap(),
        validator,
    )
    .unwrap()
}

fn raw(text: &str) -> Box<RawValue> {
    RawValue::from_string(text.into()).unwrap()
}

#[test]
fn public_configuration_validates_partial_input_before_provider_callback() {
    let registration = registration(|value, _| match value.get() {
        "{}" => Ok(()),
        r#"{"count":2}"# => Err(Error::Configuration),
        _ => Err(Error::Type),
    });
    assert_eq!(
        registration.validate_public_configuration(&raw("{}"), WORK),
        Ok(())
    );
    assert_eq!(
        registration.validate_public_configuration(&raw("{}"), 0),
        Err(Error::Unavailable)
    );
    for text in [
        r#"{"count":2}"#,
        r#"{"api_key":"sample-secret"}"#,
        r#"{"unknown":1}"#,
        r#"{"count":1,"co\u0075nt":2}"#,
        r#"{"count":1.0}"#,
        r#"{"count":6}"#,
        r#"{"count":{"$serde_json::private::Number":"3"}}"#,
    ] {
        assert_eq!(
            registration.validate_public_configuration(&raw(text), WORK),
            Err(Error::Configuration)
        );
    }
}
