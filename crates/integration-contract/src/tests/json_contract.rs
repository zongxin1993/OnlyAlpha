use super::{
    Category, Descriptor, Error,
    authoring::{PluginProjection, Registration},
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
    "fingerprint": "59525da7966fde0da4492f926c7e972d1410b62b98329bedcc9edb8dabf65f28",
    "schema_version": 1
  },
  "description": "Sample descriptor",
  "display_name": "Sample",
  "implementation_id": "sample-feed",
  "implementation_version": "1",
  "probe_contract": {
    "default_probe_instrument": "BTCUSDT",
    "fingerprint": "5486b39092f110b7988b4c74e5a9893c083917f2d38cfe109475ec4defc43aab",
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
    // 独立按排序紧凑 JSON 和 SHA-256 计算。本夹具只含整数、字符串和布尔值。
    assert_eq!(
        descriptor.fingerprint(),
        "41ddcc72e132b768be55fcb823f0f1a62a23ee775c1165c0274376a8963c18ae"
    );
    assert_eq!(
        descriptor.configuration_fingerprint(),
        "59525da7966fde0da4492f926c7e972d1410b62b98329bedcc9edb8dabf65f28"
    );
    let probe = descriptor.probe().unwrap();
    assert_eq!(
        probe.fingerprint(),
        "5486b39092f110b7988b4c74e5a9893c083917f2d38cfe109475ec4defc43aab"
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
        "fingerprint": "b9523db99b5eeaf788bd30530894208a0f0445275cf51a963f6ccaa7273efeaa"
    });
    manifest["probe_contract"] = serde_json::json!({
        "probe_version": 2, "probe_mode": "DEFAULT_INSTRUMENT",
        "default_probe_instrument": "600000.XSHG", "user_selectable_probe_instrument": true,
        "probe_checks": ["CONNECTIVITY"],
        "configured_instruments": {
            "field_id": "venue", "instruments": {"XSHE": "000001.XSHE", "XSHG": "600000.XSHG"}
        },
        "fingerprint": "26dcdbdbb18026e57b74b5242094a91b73c4c73f23672e8bd5cbb81a20de690a"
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
