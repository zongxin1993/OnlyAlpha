use onlyalpha_wasm_guest::source_reference::exports::onlyalpha::provider::source_reference_verification::*;
use onlyalpha_data_source_binance::wire::{encoded_query,spot_host};
#[path = "../../src/component_reference.rs"]
mod reference;
struct Verifier;
impl Guest for Verifier {
    fn reference_v1(
        config: Configuration,
        input: ReferenceInput,
        observed: Vec<ReadObservation>,
    ) -> Option<CapturedReference> {
        match (&config, &input.scope) {
            (Configuration::Spot(c), ReferenceScope::Spot(scope))
                if c.environment == scope.environment =>
            {
                let host = spot_host(&c.environment, &c.endpoint_profile)?;
                if !observed.is_empty() {
                    if observed.len() != 2 || input.inputs.len() != 2 {
                        return None;
                    }
                    for ((o, p), route) in observed
                        .iter()
                        .zip(&input.inputs)
                        .zip(["exchange-info", "spot-execution-rules"])
                    {
                        let r = &o.request;
                        if !matches!(r.method, Method::Get)
                            || r.host != host
                            || r.port != 443
                            || r.route != route
                            || r.path != p.source_ref
                            || !r.body.is_empty()
                            || r.query != encoded_query(&p.request_parameters)
                            || o.response.status != 200
                            || o.response.received_at_ns <= 0
                            || o.response.bytes != p.bytes
                            || p.bytes.len() > c.max_response_bytes as usize
                        {
                            return None;
                        }
                    }
                }
            }
            (Configuration::Usdm(_), ReferenceScope::Usdm(_)) if observed.is_empty() => {}
            _ => return None,
        }
        reference::normalize(input)
    }
}
onlyalpha_wasm_guest::source_reference::export!(Verifier with_types_in onlyalpha_wasm_guest::source_reference);
