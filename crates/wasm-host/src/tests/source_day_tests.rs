//! FetchDay raw evidence through an installed Source component.
use super::*;

const RAW: &[u8] = br#"{ "code":0, "data":{"fields":["ts_code"],"items":[["600000.SH"]]}}"#;
const PUBLIC_REQUEST: &[u8] =
    br#"{"params":{"ts_code":"600000.SH"}, "fields":"ts_code", "api_name":"daily"}"#;

struct DayClock(i64);

impl crate::io::IoClock for DayClock {
    fn monotonic_ns(&self) -> u64 {
        0
    }

    fn received_at_ns(&self) -> i64 {
        self.0
    }

    fn until(&self, _: u64) -> impl std::future::Future<Output = ()> {
        std::future::pending()
    }
}

fn query() -> wit::DailyQuery {
    wit::DailyQuery {
        api: "daily".into(),
        parameters: vec![("ts_code".into(), "600000.SH".into())],
        fields: "ts_code".into(),
    }
}

fn assert_failure(outcome: Result<SourceOutput>, code: &str) {
    let error = outcome
        .err()
        .expect("a raw daily observation was published");
    assert!(error.to_string().contains(code), "{error}");
}

fn fetch(body: &[u8]) -> Value {
    json!({"transport":{"id":1, "effect":{"http":{
        "route":"daily","method":"post","query":[],"body":body
    }}}})
}

fn result(query: &wit::DailyQuery, raw: &[u8]) -> Value {
    json!({"done":{"raw-day":{
        "query":{"api":query.api,"parameters":query.parameters,"fields":query.fields},
        "producer-started":"2099-01-01T00:00:00Z","received-at":"1980-01-01T00:00:00Z",
        "original-sha256":crate::sha256_hex(raw),"bytes":raw
    }}})
}

fn collect(
    input: wit::DailyQuery,
    steps: &[Value],
    status: u16,
    received_ns: i64,
) -> (Result<SourceOutput>, usize) {
    let mut session = load_day_fixture(steps);
    let mut driver = Driver {
        calls: 0,
        replies: [TransportResponse::Http(Response {
            status,
            received_at_ns: received_ns,
            retry_after_ms: None,
            bytes: RAW.to_vec(),
        })]
        .into(),
    };
    let clock = DayClock(1_999);
    let output = session
        .start(
            wit::OperationRequest::FetchDay(input),
            &mut driver,
            &clock,
            None,
        )
        .and_then(|mut operation| super::super::super::immediately(operation.next()));
    (output, driver.calls)
}

#[test]
fn raw_day_carries_the_exact_query_response_and_host_sampled_times() {
    let input = query();
    let steps = [fetch(PUBLIC_REQUEST), result(&input, RAW)];
    let (outcome, calls) = collect(input.clone(), &steps, 200, 2_001);
    let SourceOutput::Finished(wit::OperationResult::RawDay(day)) = outcome.unwrap() else {
        panic!("expected raw daily observation")
    };
    assert_eq!(calls, 1);
    assert_eq!(day.query, input);
    assert_eq!(day.bytes, RAW);
    assert_eq!(day.original_sha256, crate::sha256_hex(RAW));
    assert_eq!(day.producer_started, "1970-01-01T00:00:00.000001Z");
    assert_eq!(day.received_at, "1970-01-01T00:00:00.000002Z");
}

#[test]
fn different_or_ambiguous_wire_queries_never_reach_the_daily_driver() {
    let input = query();
    for body in [
        &br#"{"api_name":"adj_factor","params":{"ts_code":"600000.SH"},"fields":"ts_code"}"#[..],
        br#"{"api_name":"daily","params":{"ts_code":"000001.SZ"},"fields":"ts_code"}"#,
        br#"{"api_name":"daily","params":{"ts_code":"600000.SH"},"fields":"close"}"#,
        br#"{"api_name":"daily","params":{"ts_code":"000001.SZ","ts_code":"600000.SH"},"fields":"ts_code"}"#,
        br#"{"api_name":"daily","params":{"ts_code":"600000.SH"},"fields":"ts_code","token":"guest"}"#,
    ] {
        let (outcome, calls) = collect(input.clone(), &[fetch(body), result(&input, RAW)], 200, 2_001);
        assert_failure(outcome, "WASM_SOURCE_DAY_QUERY");
        assert_eq!(calls, 0);
    }
    let mut ambiguous = input.clone();
    ambiguous.parameters.push(input.parameters[0].clone());
    let (outcome, calls) = collect(
        ambiguous,
        &[fetch(PUBLIC_REQUEST), result(&input, RAW)],
        200,
        2_001,
    );
    assert_failure(outcome, "WASM_SOURCE_DAY_QUERY");
    assert_eq!(calls, 0);
    let mut wrong_route = fetch(PUBLIC_REQUEST);
    wrong_route["transport"]["effect"]["http"]["route"] = json!("history");
    wrong_route["transport"]["effect"]["http"]["method"] = json!("get");
    let (outcome, calls) = collect(
        input.clone(),
        &[wrong_route, result(&input, RAW)],
        200,
        2_001,
    );
    assert_failure(outcome, "WASM_SOURCE_DAY_QUERY");
    assert_eq!(calls, 0);
}

#[test]
fn raw_day_rejects_unobserved_failed_mislabelled_and_reversed_evidence() {
    let input = query();
    let mut wrong_query = input.clone();
    wrong_query.fields = "close".into();
    let mut wrong_digest = result(&input, RAW);
    wrong_digest["done"]["raw-day"]["original-sha256"] = json!("f".repeat(64));
    for (status, received_ns, report) in [
        (503, 2_001, result(&input, RAW)),
        (200, 1_001, result(&input, RAW)),
        (200, 2_001, result(&wrong_query, RAW)),
        (200, 2_001, result(&input, b"re-encoded response")),
        (200, 2_001, wrong_digest),
    ] {
        let (outcome, calls) = collect(
            input.clone(),
            &[fetch(PUBLIC_REQUEST), report],
            status,
            received_ns,
        );
        assert_failure(outcome, "WASM_SOURCE_DAY_EVIDENCE");
        assert_eq!(calls, 1);
    }
    let (outcome, calls) = collect(input.clone(), &[result(&input, RAW)], 200, 2_001);
    assert_failure(outcome, "WASM_SOURCE_DAY_EVIDENCE");
    assert_eq!(calls, 0);
}
