//! Exercise the standalone Rust lookup verifier against independent protocol vectors.
use std::{env, fs, path::PathBuf};
use wasmtime::{
    Config, Engine, Store,
    component::{Component, Linker},
};
use wit_component::ComponentEncoder;

wasmtime::component::bindgen!({
    path: "../../contracts/wasm/v3",
    world: "source-lookup-verifier",
});
use exports::onlyalpha::provider::source_lookup_verification::*;

#[test]
fn lookup_verifier_accepts_only_the_exact_tushare_query_and_observed_rows() {
    let dir = PathBuf::from(
        env::var_os("ONLYALPHA_WASM_CORE_DIR").expect("provide the built core Wasm directory"),
    );
    let bytes = fs::read(dir.join("onlyalpha_data_source_tushare_lookup_verifier.wasm")).unwrap();
    let bytes = ComponentEncoder::default()
        .module(&bytes)
        .unwrap()
        .validate(true)
        .encode()
        .unwrap();
    let engine = Engine::new(Config::new().consume_fuel(true)).unwrap();
    let component = Component::new(&engine, &bytes).unwrap();
    assert_eq!(component.component_type().imports(&engine).len(), 0);
    let mut store = Store::new(&engine, ());
    store.set_max_component_handles(0);
    store.set_fuel(10_000_000).unwrap();
    let world =
        SourceLookupVerifier::instantiate(&mut store, &component, &Linker::new(&engine)).unwrap();
    let lookup = world.onlyalpha_provider_source_lookup_verification();
    let configuration = Configuration::HistoricalDay(TushareDayConfig {
        venue: "XSHG".into(),
        adjustment: Adjustment::Raw,
        history_policy: HistoryPolicy::PreferCache,
    });
    let endpoint = LookupEndpoint {
        route: "tushare-daily".into(),
        host: "api.tushare.pro".into(),
        port: 443,
        path: "/".into(),
    };
    let operation = LookupRequest::HistoricalSecurities(SecurityScope::ListedEquities);
    let request = lookup
        .call_lookup_next_v1(&mut store, &configuration, Some(&endpoint), &operation, &[])
        .unwrap()
        .unwrap();
    assert!(matches!(request.method, Method::Post));
    assert_eq!(request.host, "api.tushare.pro");
    assert_eq!(request.path, "/");
    assert_eq!(request.port, 443);
    assert_eq!(request.route, "tushare-daily");
    assert_eq!(request.query, "");
    assert_eq!(request.body, br#"{"api_name":"stock_basic","fields":"ts_code,symbol,name,market,exchange,list_date,delist_date","params":{"exchange":"SSE","list_status":"L"}}"#);
    const RAW: &str = r#"{"code":0,"data":{"fields":["ts_code","symbol","name","market","exchange","list_date","delist_date"],"items":[["600001.SH","600001","甲","主板","SSE","20000101",null],["600000.SH","600000","乙","主板","SSE","19991110",null]]}}"#;
    let mut observation = ReadObservation {
        request,
        response: Response {
            status: 200,
            received_at_ns: 1_735_900_000_000_000_000,
            retry_after_ms: None,
            bytes: RAW.as_bytes().to_vec(),
        },
    };
    let result = |store: &mut Store<()>, observed: &[ReadObservation]| {
        store.set_fuel(10_000_000).unwrap();
        lookup
            .call_lookup_result_v1(store, &configuration, Some(&endpoint), &operation, observed)
            .unwrap()
    };
    assert!(result(&mut store, &[]).is_none());
    let Some(LookupResult::HistoricalSecurities(list)) =
        result(&mut store, std::slice::from_ref(&observation))
    else {
        panic!("expected exact SSE securities");
    };
    assert!(matches!(list.scope, SecurityScope::ListedEquities));
    let rows = list.rows;
    let mut empty = observation.clone();
    let mut original: serde_json::Value = serde_json::from_slice(&empty.response.bytes).unwrap();
    original["data"]["items"] = serde_json::json!([]);
    empty.response.bytes = serde_json::to_vec(&original).unwrap();
    let Some(LookupResult::HistoricalSecurities(empty)) = result(&mut store, &[empty]) else {
        panic!("missing empty equity scope")
    };
    assert!(matches!(empty.scope, SecurityScope::ListedEquities));
    assert!(empty.rows.is_empty());
    assert_eq!(
        rows.iter()
            .map(|row| row.instrument.as_str())
            .collect::<Vec<_>>(),
        ["600000.XSHG".to_string(), format!("{}.XSHG", 600001)]
    );
    assert_eq!(rows[0].name, "乙");
    assert_eq!(rows[0].market, "主板");
    assert_eq!(rows[0].listed_on, "1999-11-10");
    assert_eq!(rows[0].delisted_on, None);
    observation.request.path = "/different".into();
    assert!(result(&mut store, std::slice::from_ref(&observation)).is_none());
    observation.request.path = "/".into();
    observation.response.bytes = RAW.replace(r#""600001.SH""#, r#""600001.SZ""#).into_bytes();
    assert!(result(&mut store, std::slice::from_ref(&observation)).is_none());
    observation.response.bytes = RAW
        .replace(r#""symbol","name""#, r#""symbol","symbol""#)
        .into_bytes();
    assert!(result(&mut store, &[observation]).is_none());
    let session = Session {
        name: "regular".into(),
        opens_at: "09:30:00".into(),
        closes_at: "15:00:00".into(),
        kind: "REGULAR".into(),
        trading_day_offset: 0,
        orders: true,
        market_data: true,
    };
    let template = Calendar {
        id: "CN_XBSE".into(),
        venue: "XBSE".into(),
        timezone: "Asia/Shanghai".into(),
        profile: None,
        sessions: vec![session.clone()],
        holidays: vec![],
        weekend: vec![5, 6],
        special: vec![Schedule {
            day: "2025-01-03".into(),
            closed: false,
            sessions: vec![Session {
                closes_at: "11:30:00".into(),
                ..session
            }],
        }],
        version: "18446744073709551616".into(),
        effective_from: None,
        effective_to: None,
    };
    let config = Configuration::HistoricalDay(TushareDayConfig {
        venue: "XBSE".into(),
        adjustment: Adjustment::Raw,
        history_policy: HistoryPolicy::PreferCache,
    });
    let input = LookupRequest::HistoricalCalendar(HistoricalCalendarRequest {
        template,
        start: "2025-01-02".into(),
        end: "2025-01-03".into(),
    });
    store.set_fuel(10_000_000).unwrap();
    let request = lookup
        .call_lookup_next_v1(&mut store, &config, Some(&endpoint), &input, &[])
        .unwrap()
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
    assert_eq!(body["params"]["exchange"], "SSE");
    let mut replay = |rows: serde_json::Value| {
        store.set_fuel(10_000_000).unwrap();
        let observed=ReadObservation{request:request.clone(),response:Response{status:200,received_at_ns:1,retry_after_ms:None,
            bytes:serde_json::to_vec(&serde_json::json!({"code":0,"data":{"fields":["exchange","cal_date","is_open","pretrade_date"],"items":rows}})).unwrap()}};
        lookup
            .call_lookup_result_v1(&mut store, &config, Some(&endpoint), &input, &[observed])
            .unwrap()
    };
    use serde_json::json;
    let Some(LookupResult::HistoricalCalendar(calendar)) = replay(json!([
        ["SSE", "20250103", 1, "20241231"],
        ["SSE", "20250102", 0, "20241231"],
        ["SSE", "20250103", 1, "20241231"]
    ])) else {
        panic!("missing calendar")
    };
    assert_eq!(calendar.venue, "XBSE");
    assert_eq!(calendar.version, "18446744073709551616");
    assert_eq!(calendar.holidays, ["2025-01-02"]);
    assert_eq!(calendar.special[0].sessions[0].closes_at, "11:30:00");
    assert_eq!(calendar.effective_to.as_deref(), Some("2025-01-04"));
    for rows in [
        json!([
            ["SSE", "20250102", 0, "20241231"],
            ["SSE", "20250103", 1, "20241231"],
            ["SSE", "20250103", 1, "20250101"]
        ]),
        json!([["SSE", "20250103", 1, "20241231"]]),
        json!([
            ["SZSE", "20250102", 0, "20241231"],
            ["SSE", "20250103", 1, "20241231"]
        ]),
        json!([
            ["SSE", "20250102", 0, "20241231"],
            ["SSE", "20250103", 2, "20241231"]
        ]),
        json!([
            ["SSE", "20250102", 0, "20241231"],
            ["SSE", "20250103", 0, "20241231"]
        ]),
        json!([
            ["SSE", "20250102", 0, "20241231"],
            ["SSE", "20250103", 1, "20241231"],
            ["SSE", "20250103", 0, "20241231"]
        ]),
        json!([
            ["SSE", "20250102", 0, "20241231"],
            ["SSE", "20250103", 1, "20241231"],
            ["SSE", "20250104", 0, "20241231"]
        ]),
    ] {
        assert!(replay(rows).is_none());
    }
}

#[path = "support/wasm_daily.rs"]
mod wasm_daily;

#[path = "support/daily_originals.rs"]
mod daily_originals;
