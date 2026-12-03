use crate::{
    lookup_wire::{self, Lookup},
    wire::*,
};
struct Verifier;
fn expected(
    config: Configuration,
    endpoint: Option<LookupEndpoint>,
    input: LookupRequest,
) -> Option<(String, Lookup, Request)> {
    let Configuration::HistoricalDay(c) = config else {
        return None;
    };
    let lookup = match input {
        LookupRequest::HistoricalSecurities(scope) => Lookup::Securities(scope),
        LookupRequest::HistoricalCalendar(r) => Lookup::Calendar(r),
        _ => return None,
    };
    let endpoint = endpoint?;
    if endpoint.route != "tushare-daily"
        || endpoint.path != "/"
        || !(endpoint.host == "api.tushare.pro" && endpoint.port == 443
            || matches!(endpoint.host.as_str(), "localhost" | "127.0.0.1") && endpoint.port != 0)
    {
        return None;
    }
    let query = lookup.query(&c.venue)?;
    Some((
        c.venue,
        lookup,
        Request {
            method: Method::Post,
            route: endpoint.route,
            host: endpoint.host,
            port: endpoint.port,
            path: endpoint.path,
            query: String::new(),
            body: query.public_body(),
        },
    ))
}
impl Guest for Verifier {
    fn lookup_next_v1(
        config: Configuration,
        endpoint: Option<LookupEndpoint>,
        input: LookupRequest,
        observed: Vec<ReadObservation>,
    ) -> Option<Request> {
        if !observed.is_empty() {
            return None;
        }
        expected(config, endpoint, input).map(|v| v.2)
    }
    fn lookup_result_v1(
        config: Configuration,
        endpoint: Option<LookupEndpoint>,
        input: LookupRequest,
        observed: Vec<ReadObservation>,
    ) -> Option<LookupResult> {
        let (venue, input, request) = expected(config, endpoint, input)?;
        let [row]: [ReadObservation; 1] = observed.try_into().ok()?;
        let actual = row.request;
        if !matches!(actual.method, Method::Post)
            || actual.route != request.route
            || actual.host != request.host
            || actual.port != request.port
            || actual.path != request.path
            || actual.query != request.query
            || actual.body != request.body
            || row.response.status != 200
            || row.response.received_at_ns <= 0
        {
            return None;
        }
        match input {
            Lookup::Securities(scope) => Some(LookupResult::HistoricalSecurities(
                lookup_wire::securities(&venue, scope, &row.response.bytes)?,
            )),
            Lookup::Calendar(input) => Some(LookupResult::HistoricalCalendar(
                lookup_wire::calendar(&venue, &input, row.response.bytes)?,
            )),
        }
    }
}
onlyalpha_wasm_guest::source_lookup::export!(Verifier with_types_in onlyalpha_wasm_guest::source_lookup);
