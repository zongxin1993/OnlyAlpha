//! 两个独立 Store 分别按照当前原件重建规范 Reference。
use super::*;
use onlyalpha_data_source_binance::reference_capture::{
    ReferenceCapture, original_sha256, resource_document,
};
pub(super) fn normalize(input: ReferenceInput) -> Option<CapturedReference> {
    let parts = &input.inputs;
    if parts
        .iter()
        .any(|p| p.original_sha256 != original_sha256(&p.bytes))
    {
        return None;
    }
    let capture = match &input.scope {
        ReferenceScope::Spot(s) => {
            let [exchange, rules] = parts.as_slice() else {
                return None;
            };
            let symbols: Vec<_> = s.request.symbols.iter().map(String::as_str).collect();
            if symbols.is_empty() || symbols.windows(2).any(|p| p[0] >= p[1]) {
                return None;
            }
            let params = vec![("symbols".to_owned(), serde_json::to_string(&symbols).ok()?)];
            if !matches!(exchange.role, ReferenceRole::SpotExchangeInfo)
                || exchange.source_ref != "/api/v3/exchangeInfo"
                || !matches!(rules.role, ReferenceRole::SpotExecutionRules)
                || rules.source_ref != "/api/v3/executionRules"
                || parts.iter().any(|p| p.request_parameters != params)
            {
                return None;
            }
            let environment = match s.environment.as_str() {
                "GLOBAL" => "LIVE",
                "SPOT_TESTNET" => "SPOT_TESTNET",
                _ => return None,
            };
            ReferenceCapture::spot(
                &exchange.bytes,
                &rules.bytes,
                s.request.captured_at.parse().ok()?,
                environment,
                &symbols,
            )
            .ok()?
        }
        ReferenceScope::Usdm(s) => {
            let [exchange, funding, brackets, account] = parts.as_slice() else {
                return None;
            };
            if !matches!(exchange.role, ReferenceRole::UsdmExchangeInfo)
                || exchange.source_ref != "/fapi/v1/exchangeInfo"
                || !matches!(funding.role, ReferenceRole::UsdmFundingInfo)
                || funding.source_ref != "/fapi/v1/fundingInfo"
                || !matches!(brackets.role, ReferenceRole::UsdmLeverageBrackets)
                || brackets.source_ref != "/fapi/v1/leverageBracket"
                || !matches!(account.role, ReferenceRole::UsdmAccount)
                || account.source_ref != "ONLYALPHA_BINANCE_USDM_ACCOUNT_PROFILE@1"
                || parts.iter().any(|p| !p.request_parameters.is_empty())
            {
                return None;
            }
            ReferenceCapture::usdm(
                [
                    &exchange.bytes,
                    &funding.bytes,
                    &brackets.bytes,
                    &account.bytes,
                ],
                s.captured_at.parse().ok()?,
                s.coverage_start.parse().ok()?,
                s.coverage_end.as_deref().map(str::parse).transpose().ok()?,
            )
            .ok()?
        }
    };
    let manifest_bytes = capture.manifest_bytes().ok()?;
    let documents = capture
        .authorities()
        .iter()
        .map(|r| {
            let (id, bytes) = resource_document(r).ok()?;
            let kind = match id.as_str() {
                "BINANCE_SPOT" => ReferenceKind::Spot,
                "BINANCE_USDM_PUBLIC" => ReferenceKind::UsdmPublic,
                "BINANCE_USDM" => ReferenceKind::UsdmAccount,
                _ => return None,
            };
            Some(ReferenceDocument {
                kind,
                id,
                fingerprint: r.fingerprint().into(),
                document_sha256: original_sha256(&bytes),
                bytes,
            })
        })
        .collect::<Option<_>>()?;
    Some(CapturedReference {
        scope: input.scope,
        sources: input.inputs,
        capture_fingerprint: capture.fingerprint().into(),
        documents,
        manifest_sha256: original_sha256(&manifest_bytes),
        manifest_bytes,
    })
}
