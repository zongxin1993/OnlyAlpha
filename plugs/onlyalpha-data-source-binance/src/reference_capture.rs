//! 公开及显式提供的账户响应只作为离线输入；保留原字节与捕获身份。
use onlyalpha_domain::time::OnlyUtcDateTime;
use onlyalpha_json::{JsonError, JsonLimits, Value, json};
use onlyalpha_market_crypto::reference::{Reference, Result, iso, raw_sha256};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
pub(crate) const SPOT_ENDPOINTS: [&str; 2] = ["/api/v3/exchangeInfo", "/api/v3/executionRules"];
const USDM_ENDPOINTS: [&str; 4] = [
    "/fapi/v1/exchangeInfo",
    "/fapi/v1/fundingInfo",
    "/fapi/v1/leverageBracket",
    "ONLYALPHA_BINANCE_USDM_ACCOUNT_PROFILE@1",
];
pub(crate) const REFERENCE_FILE_LIMIT: usize = 16 * 1024 * 1024;
const JSON_LIMITS: JsonLimits = JsonLimits {
    max_input_bytes: REFERENCE_FILE_LIMIT,
    max_output_bytes: REFERENCE_FILE_LIMIT,
    max_depth: 64,
    max_nodes: REFERENCE_FILE_LIMIT,
    max_object_members: REFERENCE_FILE_LIMIT,
    max_errors: 1,
    max_number_bytes: REFERENCE_FILE_LIMIT,
    max_abs_exponent: Some(4096),
};
#[derive(Clone, Debug)]
pub struct ReferenceCapture {
    authorities: Vec<Reference>,
    fingerprint: String,
    pub(crate) manifest: Value,
    pub(crate) evidence: Vec<Vec<u8>>,
}
fn json_error(error: JsonError) -> &'static str {
    match error {
        JsonError::ResourceLimit => "BINANCE_REFERENCE_JSON_LIMIT",
        JsonError::Unavailable => "BINANCE_REFERENCE_JSON_UNAVAILABLE",
        _ => "BINANCE_REFERENCE_JSON_INVALID",
    }
}
pub fn read_json(bytes: &[u8]) -> Result<Value> {
    let limits = JsonLimits {
        max_nodes: bytes.len(),
        max_object_members: bytes.len(),
        max_number_bytes: bytes.len(),
        ..JSON_LIMITS
    };
    onlyalpha_json::parse_value(bytes, &limits).map_err(json_error)
}
pub(crate) fn encode_record(value: &Value) -> Result<Vec<u8>> {
    onlyalpha_json::encode(value, &JSON_LIMITS).map_err(json_error)
}
pub(crate) fn symbols_parameter(symbols: &[&str]) -> Result<String> {
    String::from_utf8(encode_record(&json!(symbols))?)
        .map_err(|_| "BINANCE_REFERENCE_JSON_UNAVAILABLE")
}
pub(crate) fn integer(value: &Value) -> Option<Value> {
    value
        .as_i64()
        .map(|n| json!(n))
        .or_else(|| value.as_u64().map(|n| json!(n)))
}
fn capture_digest(domain: &[u8], record: &Value) -> Result<String> {
    Ok(Sha256::new()
        .chain_update(domain)
        .chain_update(encode_record(record)?)
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}
pub(crate) fn text(v: &Value) -> Result<&str> {
    v.as_str()
        .filter(|s| !s.is_empty() && s.len() <= 1024)
        .ok_or("BINANCE_REFERENCE_TEXT")
}
pub(crate) fn rows(v: &Value) -> Result<&Vec<Value>> {
    v.as_array()
        .filter(|a| a.len() <= 65536)
        .ok_or("BINANCE_REFERENCE_ROWS")
}
pub(crate) fn keyed<'a>(v: &'a Value, field: &str) -> Result<BTreeMap<&'a str, &'a Value>> {
    let mut result = BTreeMap::new();
    for r in rows(v)? {
        if result.insert(text(&r[field])?, r).is_some() {
            return Err("BINANCE_REFERENCE_DUPLICATE");
        }
    }
    Ok(result)
}
impl ReferenceCapture {
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }
    pub fn authorities(&self) -> &[Reference] {
        &self.authorities
    }
    pub fn raw_evidence(&self) -> &[Vec<u8>] {
        &self.evidence
    }
    pub fn manifest(&self) -> &Value {
        &self.manifest
    }
    pub fn spot(
        exchange: &[u8],
        rules: &[u8],
        captured: OnlyUtcDateTime,
        environment: &str,
        requested: &[&str],
    ) -> Result<Self> {
        if !matches!(environment, "LIVE" | "SPOT_TESTNET") {
            return Err("BINANCE_ENVIRONMENT");
        }
        let e = read_json(exchange)?;
        let authority = crate::spot_reference::normalize(&e, &read_json(rules)?, captured)?;
        let actual: Vec<_> = rows(&authority.payload()["authority"]["references"])?
            .iter()
            .map(|r| text(&r["raw_symbol"]))
            .collect::<Result<_>>()?;
        let wanted: BTreeSet<_> = if requested.is_empty() {
            actual.iter().copied().collect()
        } else {
            requested.iter().copied().collect()
        };
        if wanted.iter().copied().ne(actual.iter().copied()) {
            return Err("BINANCE_REFERENCE_SYMBOL_SCOPE");
        }
        let wanted: Vec<_> = wanted.into_iter().collect();
        let params = json!([["symbols", symbols_parameter(&wanted)?]]);
        let server_time = if e["serverTime"].is_null() {
            Value::Null
        } else {
            integer(&e["serverTime"]).ok_or("BINANCE_REFERENCE_SERVER_TIME")?
        };
        let version = "BINANCE_SPOT_REFERENCE_NORMALIZER@3";
        let mut proof = Vec::new();
        let mut descriptions = Vec::new();
        for (i, bytes) in [exchange, rules].into_iter().enumerate() {
            let hash = raw_sha256(bytes);
            proof.push(json!([SPOT_ENDPOINTS[i], params, hash]));
            let filename = ["exchangeInfo.json", "executionRules.json"][i];
            descriptions.push(json!({"endpoint_id":SPOT_ENDPOINTS[i],"filename":filename,"request_parameters":params,"raw_sha256":hash}));
        }
        let id = capture_digest(
            b"onlyalpha.binance.spot-reference-capture.v3\0",
            &json!([
                2,
                "BINANCE",
                "SPOT",
                environment,
                captured.to_string(),
                version,
                wanted,
                proof
            ]),
        )?;
        let manifest = json!({"schema_version":2,"capture_fingerprint":id,"semantic_reference_fingerprint":authority.fingerprint(),"provenance":{"schema_version":2,"provider":"BINANCE","product":"SPOT","environment":environment,"captured_at_utc":iso(captured),"parser_contract_version":version,"requested_symbols":wanted,"server_time":server_time},"evidence":descriptions});
        Ok(Self {
            authorities: vec![authority],
            fingerprint: id,
            manifest,
            evidence: vec![exchange.to_vec(), rules.to_vec()],
        })
    }
    pub fn usdm(
        raw: [&[u8]; 4],
        captured: OnlyUtcDateTime,
        start: OnlyUtcDateTime,
        end: Option<OnlyUtcDateTime>,
    ) -> Result<Self> {
        if end.is_some_and(|e| e <= start) {
            return Err("BINANCE_USDM_REFERENCE_COVERAGE");
        }
        let [exchange, funding, brackets, account] = raw;
        let records = [
            read_json(exchange)?,
            read_json(funding)?,
            read_json(brackets)?,
            read_json(account)?,
        ];
        let hashes = raw.map(raw_sha256);
        let (public, account) =
            crate::usdm_reference::normalize(records.each_ref(), &hashes, captured, start, end)?;
        let evidence: Vec<_> = USDM_ENDPOINTS
            .iter()
            .zip(&hashes)
            .map(|(endpoint, hash)| json!([endpoint, [], hash]))
            .collect();
        let authority = |kind: &str, name: &str, r: &Reference| json!({"authority_kind":kind,"authority_id":name,"authority_version":"3","authority_fingerprint":r.fingerprint()});
        let id = capture_digest(
            b"onlyalpha.binance.usdm-reference-capture.v3\0",
            &json!([
                "BINANCE_USDM_REFERENCE_CAPTURE@3",
                captured.to_string(),
                start.to_string(),
                end.map(|t| t.to_string()),
                evidence,
                authority("REFERENCE", "BINANCE_USDM_PUBLIC", &public),
                authority("ACCOUNT_REFERENCE", "BINANCE_USDM", &account)
            ]),
        )?;
        let manifest = json!({"schema_version":2,"capture_fingerprint":id,"captured_at":iso(captured),"coverage_start":iso(start),"coverage_end":end.map(iso),"evidence":evidence,"public":public.fingerprint(),"account":account.fingerprint()});
        Ok(Self {
            authorities: vec![public, account],
            fingerprint: id,
            manifest,
            evidence: raw.iter().map(|v| v.to_vec()).collect(),
        })
    }
}

/// 可由消费方按 SHA-256 和资源身份重新加载的完整 Reference 文档。
pub fn resource_document(reference: &Reference) -> Result<(String, Vec<u8>)> {
    use onlyalpha_market_crypto::reference::Kind;
    let (id, provider) = match reference.kind() {
        Kind::Spot => ("BINANCE_SPOT", "onlyalpha-plugin-binance-spot/reference@2"),
        Kind::Public => (
            "BINANCE_USDM_PUBLIC",
            "onlyalpha-plugin-binance-usdm/reference@2",
        ),
        Kind::Account => ("BINANCE_USDM", "onlyalpha-plugin-binance-usdm/reference@2"),
    };
    let bytes = encode_record(&json!({
        "schema_version":2, "resource_id":id, "provider_id":provider, "payload":reference.payload()
    }))?;
    Ok((id.into(), bytes))
}

pub use onlyalpha_market_crypto::reference::raw_sha256 as original_sha256;

impl ReferenceCapture {
    pub fn manifest_bytes(&self) -> Result<Vec<u8>> {
        encode_record(&self.manifest)
    }
}
#[cfg(test)]
#[path = "tests/reference_capture_tests.rs"]
mod tests;
