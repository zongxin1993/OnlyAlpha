//! Bind Reference inputs to the requested scope and to the actual HTTP observations.
use super::{
    Configuration, OperationRequest, ReferenceInput, ReferenceRole, Result, SourceInstallation,
    instant, market_facts, sha256_hex, source_failure, usdm_history, wit,
};
use crate::io::{HttpRequest, Method, Response, RouteProtocol, RouteUse, TransportRequest};
use crate::source_verifier::ReadObservation;

const SPOT_ROLES: [ReferenceRole; 2] = [
    ReferenceRole::SpotExchangeInfo,
    ReferenceRole::SpotExecutionRules,
];
const USDM_ROLES: [ReferenceRole; 4] = [
    ReferenceRole::UsdmExchangeInfo,
    ReferenceRole::UsdmFundingInfo,
    ReferenceRole::UsdmLeverageBrackets,
    ReferenceRole::UsdmAccount,
];

fn source_ref(role: ReferenceRole) -> &'static str {
    match role {
        ReferenceRole::SpotExchangeInfo => "/api/v3/exchangeInfo",
        ReferenceRole::SpotExecutionRules => "/api/v3/executionRules",
        ReferenceRole::UsdmExchangeInfo => "/fapi/v1/exchangeInfo",
        ReferenceRole::UsdmFundingInfo => "/fapi/v1/fundingInfo",
        ReferenceRole::UsdmLeverageBrackets => "/fapi/v1/leverageBracket",
        ReferenceRole::UsdmAccount => "ONLYALPHA_BINANCE_USDM_ACCOUNT_PROFILE@1",
    }
}

fn scope_error() -> crate::Error {
    source_failure("WASM_SOURCE_REFERENCE_SCOPE")
}

fn evidence_error() -> crate::Error {
    source_failure("WASM_SOURCE_REFERENCE_EVIDENCE")
}

fn check_spot_installation(installation: &SourceInstallation) -> Result<&str> {
    let Configuration::Spot(config) = &installation.configuration else {
        return Err(scope_error());
    };
    let identity = &installation.profile.identity;
    if identity.venue != "BINANCE"
        || identity.market != "SPOT"
        || identity.environment != config.environment
        || !(market_facts::supports_spot_facts(config, false)
            || (config.environment == "SPOT_TESTNET"
                && matches!(config.endpoint_profile.as_str(), "DEFAULT" | "GCP")))
    {
        return Err(scope_error());
    }
    Ok(&identity.environment)
}

fn usdm_config(installation: &SourceInstallation) -> Result<&wit::BinanceUsdmConfig> {
    match &installation.configuration {
        Configuration::Usdm(config)
            if installation.profile.identity.source_id == "BINANCE_USDM" =>
        {
            Ok(config)
        }
        _ => Err(scope_error()),
    }
}

fn freeze_spot_request(input: &mut wit::SpotCaptureRequest) -> Result<()> {
    instant(&input.captured_at)?;
    if input.symbols.is_empty()
        || input
            .symbols
            .iter()
            .any(|symbol| !market_facts::valid_binance_symbol(symbol))
    {
        return Err(scope_error());
    }
    input.symbols.sort_unstable();
    input.symbols.dedup();
    Ok(())
}

fn spot_parameters(input: &wit::SpotCaptureRequest, limit: usize) -> Result<Vec<(String, String)>> {
    if input.symbols.iter().map(String::len).sum::<usize>() > limit {
        return Err(scope_error());
    }
    let symbols = serde_json::to_string(&input.symbols).map_err(|_| scope_error())?;
    if symbols.len() > limit {
        return Err(scope_error());
    }
    Ok(vec![("symbols".into(), symbols)])
}

pub(super) fn freeze_input(
    input: &ReferenceInput,
    installation: &SourceInstallation,
) -> Result<ReferenceInput> {
    let mut frozen = input.scope.clone();
    let (roles, parameters, capability): (&[ReferenceRole], _, _) = match &mut frozen {
        wit::ReferenceScope::Spot(scope) => {
            if scope.environment != check_spot_installation(installation)? {
                return Err(scope_error());
            }
            freeze_spot_request(&mut scope.request)?;
            (
                &SPOT_ROLES,
                spot_parameters(&scope.request, installation.io_budget.request_bytes)?,
                wit::Capability::ReferenceCapture,
            )
        }
        wit::ReferenceScope::Usdm(scope) => {
            usdm_config(installation)?;
            instant(&scope.captured_at)?;
            let start = instant(&scope.coverage_start)?;
            if let Some(end) = &scope.coverage_end
                && instant(end)? <= start
            {
                return Err(scope_error());
            }
            (&USDM_ROLES, vec![], wit::Capability::UsdmReference)
        }
    };
    if !installation.profile.capabilities.contains(&capability) || input.inputs.len() != roles.len()
    {
        return Err(scope_error());
    }
    let mut total = 0usize;
    for (part, role) in input.inputs.iter().zip(roles) {
        total = total
            .checked_add(part.bytes.len())
            .ok_or_else(evidence_error)?;
        if part.role != *role
            || part.source_ref != source_ref(*role)
            || part.request_parameters != parameters
            || part.bytes.len() > installation.io_budget.response_bytes
            || total > installation.io_budget.output_bytes
            || part.original_sha256 != sha256_hex(&part.bytes)
        {
            return Err(evidence_error());
        }
    }
    Ok(ReferenceInput {
        scope: frozen,
        inputs: input.inputs.clone(),
    })
}

pub(super) struct ReferenceRead {
    spot: Option<wit::SpotReferenceScope>,
    routes: [(ReferenceRole, String); 2],
    parameters: Vec<(String, String)>,
    observed: Vec<wit::ReferencePart>,
    wire_observations: Vec<ReadObservation>,
    pub(super) output_limit: usize,
}

impl ReferenceRead {
    pub(super) fn open(
        request: &mut OperationRequest,
        installation: &SourceInstallation,
    ) -> Result<Option<Self>> {
        let (spot, authority, roles, parameters) = match request {
            OperationRequest::CaptureSpotReference(scope) => {
                let environment = check_spot_installation(installation)?.to_owned();
                freeze_spot_request(scope)?;
                (
                    Some(wit::SpotReferenceScope {
                        environment,
                        request: scope.clone(),
                    }),
                    None,
                    SPOT_ROLES,
                    spot_parameters(scope, installation.io_budget.request_bytes)?,
                )
            }
            OperationRequest::FetchUsdmPublicReference => {
                let config = usdm_config(installation)?;
                (
                    None,
                    Some(
                        usdm_history::rest_authority(&config.rest_base_url)
                            .map_err(|_| scope_error())?,
                    ),
                    [USDM_ROLES[0], USDM_ROLES[1]],
                    Vec::new(),
                )
            }
            _ => return Ok(None),
        };
        let route = |role| {
            installation
                .reference_routes
                .iter()
                .find(|(candidate, _)| *candidate == role)
                .cloned()
                .ok_or_else(scope_error)
        };
        let routes = [route(roles[0])?, route(roles[1])?];
        let mut origin: Option<(&str, u16)> = None;
        for (role, key) in &routes {
            let route = installation.routes.route(key, RouteUse::SourceRead)?;
            if route.path != source_ref(*role)
                || route.credential.is_some()
                || !matches!(
                    &route.protocol,
                    RouteProtocol::Https {
                        method: Method::Get,
                        ..
                    }
                )
                || authority.as_ref().is_some_and(|authority| {
                    !route.host.eq_ignore_ascii_case(authority.host())
                        || route.port != authority.port_u16().unwrap_or(443)
                })
                || origin.is_some_and(|(host, port)| {
                    !route.host.eq_ignore_ascii_case(host) || route.port != port
                })
            {
                return Err(scope_error());
            }
            origin = Some((&route.host, route.port));
        }
        Ok(Some(Self {
            spot,
            routes,
            parameters,
            observed: Vec::new(),
            wire_observations: Vec::new(),
            output_limit: installation.io_budget.output_bytes,
        }))
    }

    fn check_http(&self, request: &HttpRequest) -> Result<ReferenceRole> {
        let (role, key) = self
            .routes
            .get(self.observed.len())
            .ok_or_else(scope_error)?;
        let route = request.route();
        if route.key != *key
            || route.path != source_ref(*role)
            || route.credential.is_some()
            || request.method() != Method::Get
            || !request.body().is_empty()
            || request.parameters() != self.parameters
        {
            return Err(scope_error());
        }
        Ok(*role)
    }

    pub(super) fn verify_request(&self, effect: &TransportRequest) -> Result<()> {
        let TransportRequest::Http(request) = effect else {
            return Err(scope_error());
        };
        self.check_http(request).map(|_| ())
    }

    pub(super) fn observe(&mut self, request: &HttpRequest, response: &Response) -> Result<()> {
        let role = self.check_http(request)?;
        if response.status != 200 {
            return Err(source_failure("WASM_SOURCE_FAILED_RESPONSE"));
        }
        if self.spot.is_some() {
            self.wire_observations
                .push(ReadObservation::new(request, response.clone()));
        }
        self.observed.push(wit::ReferencePart {
            role,
            source_ref: source_ref(role).to_owned(),
            request_parameters: request.parameters().to_vec(),
            original_sha256: sha256_hex(&response.bytes),
            bytes: response.bytes.clone(),
        });
        Ok(())
    }

    pub(super) fn raw_parts(&self) -> Result<&[wit::ReferencePart]> {
        if self.observed.len() != self.routes.len() {
            return Err(evidence_error());
        }
        Ok(&self.observed)
    }

    pub(super) fn spot_input(&self) -> Result<ReferenceInput> {
        Ok(ReferenceInput {
            scope: wit::ReferenceScope::Spot(self.spot.clone().ok_or_else(scope_error)?),
            inputs: self.raw_parts()?.to_vec(),
        })
    }

    pub(super) fn wire_observations(&self) -> &[ReadObservation] {
        &self.wire_observations
    }
}

pub(super) fn verify_output(
    input: &ReferenceInput,
    expected: &wit::CapturedReference,
    proposed: &wit::CapturedReference,
    output_limit: usize,
) -> Result<()> {
    let kinds: &[_] = match &input.scope {
        wit::ReferenceScope::Spot(_) => &[wit::ReferenceKind::Spot],
        wit::ReferenceScope::Usdm(_) => &[
            wit::ReferenceKind::UsdmPublic,
            wit::ReferenceKind::UsdmAccount,
        ],
    };
    let encoded = proposed
        .documents
        .iter()
        .try_fold(proposed.manifest_bytes.len(), |total, document| {
            total.checked_add(document.bytes.len())
        });
    if encoded.is_none_or(|size| size > output_limit)
        || proposed != expected
        || proposed.scope != input.scope
        || proposed.sources != input.inputs
        || proposed.manifest_sha256 != sha256_hex(&proposed.manifest_bytes)
        || !crate::is_valid_sha256_hex(&proposed.capture_fingerprint)
        || proposed
            .documents
            .iter()
            .map(|document| &document.kind)
            .ne(kinds)
        || proposed.documents.iter().any(|document| {
            document.id.trim().is_empty()
                || document.document_sha256 != sha256_hex(&document.bytes)
                || !crate::is_valid_sha256_hex(&document.fingerprint)
        })
    {
        return Err(evidence_error());
    }
    Ok(())
}
