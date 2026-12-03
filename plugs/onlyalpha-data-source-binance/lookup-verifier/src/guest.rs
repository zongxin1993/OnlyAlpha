use onlyalpha_data_source_binance::wire::{encoded_query, lookup_parameters, spot_host};
use onlyalpha_wasm_guest::source_lookup::exports::onlyalpha::provider::source_lookup_verification::*;
#[path = "../../src/component_lookup.rs"]
mod lookup;
struct Verifier;
fn expected(config: &Configuration, input: &LookupRequest) -> Option<Request> {
    let Configuration::Spot(c) = config else {
        return None;
    };
    let (instruments, symbols, route, path) = match input {
        LookupRequest::Instruments(s) => (true, s, "exchange-info", "/api/v3/exchangeInfo"),
        LookupRequest::Quotes(s) => (false, s, "ticker", "/api/v3/ticker/24hr"),
        _ => return None,
    };
    Some(Request {
        method: Method::Get,
        route: route.into(),
        host: spot_host(&c.environment, &c.endpoint_profile)?.into(),
        port: 443,
        path: path.into(),
        query: encoded_query(&lookup_parameters(instruments, symbols)?),
        body: vec![],
    })
}
impl Guest for Verifier {
    fn lookup_next_v1(
        config: Configuration,
        _: Option<LookupEndpoint>,
        input: LookupRequest,
        observed: Vec<ReadObservation>,
    ) -> Option<Request> {
        if !observed.is_empty() {
            return None;
        }
        expected(&config, &input)
    }
    fn lookup_result_v1(
        config: Configuration,
        _: Option<LookupEndpoint>,
        input: LookupRequest,
        observed: Vec<ReadObservation>,
    ) -> Option<LookupResult> {
        let req = expected(&config, &input)?;
        let Configuration::Spot(c) = config else {
            return None;
        };
        let [o] = observed.as_slice() else {
            return None;
        };
        let r = &o.request;
        if !matches!(r.method, Method::Get)
            || r.route != req.route
            || r.host != req.host
            || r.port != req.port
            || r.path != req.path
            || r.query != req.query
            || r.body != req.body
            || o.response.status != 200
            || o.response.received_at_ns <= 0
            || o.response.bytes.len() > c.max_response_bytes as usize
        {
            return None;
        }
        match input {
            LookupRequest::Instruments(s) => Some(LookupResult::Instruments(lookup::instruments(
                &o.response.bytes,
                &s,
            )?)),
            LookupRequest::Quotes(s) => {
                Some(LookupResult::Quotes(lookup::quotes(&o.response.bytes, &s)?))
            }
            _ => None,
        }
    }
}
onlyalpha_wasm_guest::source_lookup::export!(Verifier with_types_in onlyalpha_wasm_guest::source_lookup);
