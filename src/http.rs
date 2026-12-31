//! 本机 HTTP v1。凭据只在部署边界解析，业务主体不能由报文指定。
pub mod client;
mod dto;
mod mcp;
mod routes;
mod service;
use crate::{admission::CommandId, memory::MemoryReservation};
use axum::{
    body::{Body, Bytes},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use onlyalpha_json::{Value, encode_record, json, parse_record};
pub(crate) use service::{CancelCall, Endpoint, Progress};
use std::net::SocketAddr;

const MAX_INPUT: usize = 1 << 20;

pub fn openapi() -> Result<String, &'static str> {
    let (_, doc) = routes::router();
    let serialized = doc.to_json().map_err(|_| "接口规范编码失败。")?;
    let value =
        parse_record(serialized.as_bytes(), 2 << 20).map_err(|_| "接口规范不符合 JSON 契约。")?;
    Ok(format!("{value:#}\n"))
}

// Serde 对结构体也接受位置数组。对照完整 DTO 回编结果，同时约束嵌套对象与字段。
fn decode<T: serde::de::DeserializeOwned + serde::Serialize>(v: &Value) -> Result<T, Fault> {
    let decoded = T::deserialize(v).map_err(|_| Fault::INVALID)?;
    (v.is_object() && json!(&decoded) == *v)
        .then_some(decoded)
        .ok_or(Fault::INVALID)
}

#[cfg(test)]
pub(crate) fn assert_signal_row(value: &Value) {
    assert!(decode::<dto::BacktestSignalRow>(value).is_ok());
}
#[cfg(test)]
pub(crate) fn assert_blend_response(value: &Value, strategy: bool) {
    if strategy {
        assert!(decode::<dto::StrategyBlendComparison>(value).is_ok());
    } else {
        assert!(decode::<dto::ResearchBlend>(value).is_ok());
    }
}

#[cfg(test)]
pub(crate) fn assert_study_response(value: &Value) {
    match value["method"].as_str() {
        Some("TIME_SERIES_SIGNAL_ANALYSIS_V1") => {
            assert!(decode::<dto::ResearchAnalysis>(value).is_ok())
        }
        Some("TIME_SERIES_FACTOR_CORRELATIONS_V1") => {
            assert!(decode::<dto::ResearchCorrelations>(value).is_ok())
        }
        Some("TIME_SERIES_HORIZON_DECAY_V1") => {
            assert!(decode::<dto::ResearchDecay>(value).is_ok())
        }
        Some("TIME_SERIES_RESEARCH_COMPARISON_V1") => {
            assert!(decode::<dto::ResearchComparison>(value).is_ok())
        }
        _ => panic!("未知研究分析方法"),
    }
}

fn validate_id(s: &str) -> Result<(), Fault> {
    CommandId::parse(s).map(drop).map_err(|_| Fault::INVALID)
}
fn validate_pin(s: &str) -> Result<(), Fault> {
    onlyalpha_wasm_host::is_valid_sha256_hex(s)
        .then_some(())
        .ok_or(Fault::INVALID)
}
fn local(address: &str) -> Option<SocketAddr> {
    address
        .parse::<SocketAddr>()
        .ok()
        .filter(|a| a.ip().is_loopback() && a.to_string() == address)
}
fn token(s: &str) -> bool {
    (32..=256).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~+/".contains(&b))
}

#[derive(Debug, Clone, Copy)]
struct Fault(u16, &'static str);
impl Fault {
    const INVALID: Self = Self(400, "INVALID");
    const UNAUTHORIZED: Self = Self(401, "UNAUTHENTICATED");
    const DENIED: Self = Self(403, "DENIED");
    const LARGE: Self = Self(413, "INPUT_TOO_LARGE");
    const MEDIA: Self = Self(415, "UNSUPPORTED_MEDIA_TYPE");
    const UNSUPPORTED: Self = Self(422, "CAPABILITY_NOT_READY");
    const UNAVAILABLE: Self = Self(503, "UNAVAILABLE");
    const UNKNOWN: Self = Self(503, "OUTCOME_UNKNOWN");
    const INTEGRITY: Self = Self(409, "INTEGRITY");
    fn from_error(e: Value) -> Self {
        match e["code"].as_str() {
            Some("INVALID" | "INVALID_PARAMETERS") => Self::INVALID,
            Some("CONFLICT") => Self(409, "CONFLICT"),
            Some("CORRUPT" | "INTEGRITY") => Self::INTEGRITY,
            Some("MISMATCH") => Self(409, "MISMATCH"),
            Some("DENIED" | "MISSING_EVIDENCE") => Self::DENIED,
            Some("NOT_READY" | "UNSUPPORTED_CERTIFICATION" | "NOVELTY_EXTENSION_MISSING") => {
                Self::UNSUPPORTED
            }
            Some("OUTCOME_UNKNOWN") => Self::UNKNOWN,
            Some("BUDGET_EXCEEDED" | "RESEARCH_INPUT_BINDING_BUDGET_EXCEEDED") => {
                Self(503, "BUDGET_EXCEEDED")
            }
            _ => Self::UNAVAILABLE,
        }
    }
}

struct Payload(Vec<u8>, #[allow(dead_code)] Option<MemoryReservation>);
impl AsRef<[u8]> for Payload {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}
impl IntoResponse for Payload {
    fn into_response(self) -> Response {
        let mut r = Response::new(Body::from(Bytes::from_owner(self)));
        r.headers_mut().insert(
            header::CONTENT_TYPE,
            header::HeaderValue::from_static("application/json"),
        );
        r.headers_mut().insert(
            header::CACHE_CONTROL,
            header::HeaderValue::from_static("no-store"),
        );
        r
    }
}
impl IntoResponse for Fault {
    fn into_response(self) -> Response {
        let status = StatusCode::from_u16(self.0).expect("固定 HTTP 状态");
        let mut r = Payload(
            encode_record(
                &json!(dto::Failure {
                    code: self.1.into()
                }),
                256,
            )
            .expect("固定错误码"),
            None,
        )
        .into_response();
        *r.status_mut() = status;
        if status == StatusCode::UNAUTHORIZED {
            r.headers_mut().insert(
                header::WWW_AUTHENTICATE,
                header::HeaderValue::from_static("Bearer"),
            );
        }
        r
    }
}
