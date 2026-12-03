//! Binance configuration authoring and public Spot REST. Product owns admission,
//! persistence and publication; provider I/O remains inside this plugin.
#[cfg(not(target_arch = "wasm32"))]
use onlyalpha_integration_contract::{
    Category, Descriptor, Error,
    authoring::{PluginProjection, Registration, parse_configuration_object},
};
#[cfg(not(target_arch = "wasm32"))]
use serde_json::value::RawValue;

#[cfg(not(target_arch = "wasm32"))]
const SPOT_DESCRIPTOR: &str = r#"{"capabilities":["CALENDARS","HISTORICAL_BARS","INSTRUMENTS","LIVE_BARS","LIVE_RECONNECT","SUPPORTS_RUNTIME_CHECKPOINT:STATELESS"],"category":"DATA_SOURCE","configuration_contract":{"fields":[{"advanced":false,"default":"PUBLIC_MARKET_DATA","description":"","display_name":"Endpoint Profile","enum_values":["API1","API2","API3","API4","DEFAULT","GCP","PUBLIC_MARKET_DATA","STANDARD"],"exclusive_minimum":false,"field_id":"endpoint_profile","maximum":null,"minimum":null,"required":false,"secret":false,"value_kind":"ENUM"},{"advanced":false,"default":"GLOBAL","description":"","display_name":"Market Environment","enum_values":["GLOBAL","SPOT_TESTNET","US"],"exclusive_minimum":false,"field_id":"environment","maximum":null,"minimum":null,"required":false,"secret":false,"value_kind":"ENUM"},{"advanced":true,"default":8388608,"description":"","display_name":"Maximum response bytes","enum_values":[],"exclusive_minimum":false,"field_id":"max_response_bytes","maximum":null,"minimum":1,"required":false,"secret":false,"value_kind":"INTEGER"},{"advanced":true,"default":1048576,"description":"","display_name":"Maximum WebSocket message bytes","enum_values":[],"exclusive_minimum":false,"field_id":"max_ws_message_bytes","maximum":null,"minimum":1,"required":false,"secret":false,"value_kind":"INTEGER"},{"advanced":true,"default":120,"description":"","display_name":"Maximum realtime resume bars","enum_values":[],"exclusive_minimum":false,"field_id":"realtime_resume_max_bars","maximum":1000,"minimum":1,"required":false,"secret":false,"value_kind":"INTEGER"},{"advanced":true,"default":0.5,"description":"","display_name":"Initial reconnect delay","enum_values":[],"exclusive_minimum":true,"field_id":"reconnect_initial_seconds","maximum":300.0,"minimum":0.0,"required":false,"secret":false,"value_kind":"DURATION"},{"advanced":true,"default":30.0,"description":"","display_name":"Maximum reconnect delay","enum_values":[],"exclusive_minimum":true,"field_id":"reconnect_max_seconds","maximum":300.0,"minimum":0.0,"required":false,"secret":false,"value_kind":"DURATION"},{"advanced":true,"default":100000,"description":"","display_name":"Recovery buffer events","enum_values":[],"exclusive_minimum":false,"field_id":"recovery_buffer_max_events","maximum":null,"minimum":1,"required":false,"secret":false,"value_kind":"INTEGER"},{"advanced":true,"default":1000,"description":"","display_name":"REST page size","enum_values":[],"exclusive_minimum":false,"field_id":"rest_page_size","maximum":1000,"minimum":1,"required":false,"secret":false,"value_kind":"INTEGER"},{"advanced":true,"default":10.0,"description":"","display_name":"Request timeout","enum_values":[],"exclusive_minimum":true,"field_id":"timeout_seconds","maximum":30.0,"minimum":0.0,"required":false,"secret":false,"value_kind":"DURATION"}],"fingerprint":"bfcc4726c334c9d07b65b3dd9d9ba773243fc7610e67890f932f25cc8ab7f0e6","schema_version":1},"description":"Public historical, realtime, reference, and calendar data for Binance Spot.","display_name":"Binance Spot Market Data","implementation_id":"binance-native","implementation_version":"0.11.0","probe_contract":{"default_probe_instrument":"BTCUSDT","fingerprint":"b163b1a70ecd58903f751eb71796d3f9adcc8f58b59a062ee6c868213dd892c1","probe_checks":["CONNECTIVITY","HISTORICAL_DATA","REALTIME_DATA","REFERENCE_DATA"],"probe_mode":"DEFAULT_INSTRUMENT","probe_version":1,"user_selectable_probe_instrument":true},"provider_id":"binance","public_api_version":"1.1","schema_version":1,"type_id":"binance.spot.market_data"}"#;
/// Exact installed authoring declaration and real provider validation function.
#[cfg(not(target_arch = "wasm32"))]
pub fn spot_authoring(work: usize) -> Result<Registration, Error> {
    Registration::new(
        PluginProjection::new(
            Category::DataSource,
            "binance-native",
            "0.11.0",
            "1.1",
            vec![
                "CALENDARS".into(),
                "HISTORICAL_BARS".into(),
                "INSTRUMENTS".into(),
                "LIVE_BARS".into(),
                "LIVE_RECONNECT".into(),
                "SUPPORTS_RUNTIME_CHECKPOINT:STATELESS".into(),
            ],
        )?,
        Descriptor::from_json(SPOT_DESCRIPTOR, work)?,
        validate_spot,
    )
}

#[cfg(not(target_arch = "wasm32"))]
const USDM_DESCRIPTOR: &str = r#"{"capabilities":["CALENDARS","HISTORICAL_BARS","HISTORICAL_FUNDING_RATES","HISTORICAL_REFERENCE_PRICES","INSTRUMENTS","SUPPORTS_RUNTIME_CHECKPOINT:STATELESS"],"category":"DATA_SOURCE","configuration_contract":{"fields":[{"advanced":true,"default":8388608,"description":"","display_name":"Maximum response bytes","enum_values":[],"exclusive_minimum":false,"field_id":"max_response_bytes","maximum":null,"minimum":1,"required":false,"secret":false,"value_kind":"INTEGER"},{"advanced":true,"default":"https://fapi.binance.com","description":"","display_name":"REST base URL","enum_values":[],"exclusive_minimum":false,"field_id":"rest_base_url","maximum":null,"minimum":null,"required":false,"secret":false,"value_kind":"STRING"},{"advanced":true,"default":1000,"description":"","display_name":"REST page size","enum_values":[],"exclusive_minimum":false,"field_id":"rest_page_size","maximum":1500,"minimum":1,"required":false,"secret":false,"value_kind":"INTEGER"},{"advanced":true,"default":10.0,"description":"","display_name":"Request timeout","enum_values":[],"exclusive_minimum":true,"field_id":"timeout_seconds","maximum":30.0,"minimum":0.0,"required":false,"secret":false,"value_kind":"DURATION"}],"fingerprint":"22eb0f441ea5d7ea0eace5da10ab0749a3f2309ebae996b898466bddb247f25e","schema_version":1},"description":"Public historical market and reference data for Binance USD-M Futures.","display_name":"Binance USD-M Market Data","implementation_id":"binance-usdm","implementation_version":"0.9.8","probe_contract":null,"provider_id":"binance","public_api_version":"1.1","schema_version":1,"type_id":"binance.usdm.market_data"}"#;
/// Exact installed authoring declaration and real provider validation function.
#[cfg(not(target_arch = "wasm32"))]
pub fn usdm_authoring(work: usize) -> Result<Registration, Error> {
    Registration::new(
        PluginProjection::new(
            Category::DataSource,
            "binance-usdm",
            "0.9.8",
            "1.1",
            vec![
                "CALENDARS".into(),
                "HISTORICAL_BARS".into(),
                "HISTORICAL_FUNDING_RATES".into(),
                "HISTORICAL_REFERENCE_PRICES".into(),
                "INSTRUMENTS".into(),
                "SUPPORTS_RUNTIME_CHECKPOINT:STATELESS".into(),
            ],
        )?,
        Descriptor::from_json(USDM_DESCRIPTOR, work)?,
        validate_usdm,
    )
}

#[cfg(not(target_arch = "wasm32"))]
fn validate_spot(input: &RawValue, work: usize) -> Result<(), Error> {
    let document = parse_configuration_object(input, work)?;
    let values = document.value();
    let environment = values
        .get("environment")
        .map(|value| value.as_str().ok_or(Error::Configuration))
        .transpose()?
        .unwrap_or("GLOBAL");
    let default_profile = if environment == "GLOBAL" {
        "PUBLIC_MARKET_DATA"
    } else {
        "DEFAULT"
    };
    let profile = values
        .get("endpoint_profile")
        .map(|value| value.as_str().ok_or(Error::Configuration))
        .transpose()?
        .unwrap_or(default_profile);
    let supported = match environment {
        "GLOBAL" => matches!(
            profile,
            "PUBLIC_MARKET_DATA" | "STANDARD" | "GCP" | "API1" | "API2" | "API3" | "API4"
        ),
        "US" => profile == "DEFAULT",
        "SPOT_TESTNET" => matches!(profile, "DEFAULT" | "GCP"),
        _ => false,
    };
    let initial = values
        .get("reconnect_initial_seconds")
        .map(|v| v.as_f64().ok_or(Error::Configuration))
        .transpose()?
        .unwrap_or(0.5);
    let maximum = values
        .get("reconnect_max_seconds")
        .map(|v| v.as_f64().ok_or(Error::Configuration))
        .transpose()?
        .unwrap_or(30.0);
    if !supported || !(0.0 < initial && initial <= maximum && maximum <= 300.0) {
        return Err(Error::Configuration);
    }
    Ok(())
}
#[cfg(not(target_arch = "wasm32"))]
fn validate_usdm(input: &RawValue, work: usize) -> Result<(), Error> {
    let document = parse_configuration_object(input, work)?;
    let values = document.value();
    let base = values
        .get("rest_base_url")
        .map(|v| v.as_str().ok_or(Error::Configuration))
        .transpose()?
        .unwrap_or("https://fapi.binance.com");
    // http 1.5.0 limits an owned URI to u16::MAX-1 bytes. This is a parser
    // resource limit, not evidence that a larger configuration is malformed.
    if base.len() > usize::from(u16::MAX) - 1 {
        return Err(Error::Unavailable);
    }
    let uri = base
        .parse::<http::Uri>()
        .map_err(|_| Error::Configuration)?;
    let authority = uri.authority().ok_or(Error::Configuration)?;
    if uri.scheme_str() != Some("https")
        || authority.host().is_empty()
        || authority.as_str().contains(['@', '%'])
        || uri.query().is_some()
        || base.contains('#')
        || (authority.as_str() != authority.host() && !authority.port_u16().is_some_and(|p| p > 0))
    {
        return Err(Error::Configuration);
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
pub mod spot_archive;
#[cfg(not(target_arch = "wasm32"))]
pub mod spot_rest;

pub mod spot_normalize;
pub mod wire;

/// Canonical Spot Trade / venue Reference 转换，不隐含已安装事实采集流。
pub mod spot_facts;
/// Canonical USD-M 历史参考价、资金费事实转换。
pub mod usdm_facts;

pub mod reference_capture;
#[cfg(not(target_arch = "wasm32"))]
pub mod reference_store;

pub mod spot_reference;
mod usdm_reference;

#[cfg(not(target_arch = "wasm32"))]
pub mod component_installation;
