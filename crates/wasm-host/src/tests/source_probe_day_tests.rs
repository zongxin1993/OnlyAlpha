use super::*;
use wit::ProbeCheckKind::{Authentication, Connectivity, HistoricalData};

fn shanghai_probe() -> DailyProbe {
    let start = event_nanos("2026-12-02T16:30:00Z").unwrap();
    DailyProbe::for_target("600000.XSHG", start).unwrap()
}

fn row() -> Value {
    json!(["600000.SH", "20261202", 10, "12.00", "8.50", 11, 0, null])
}

fn payload(rows: Value) -> Value {
    json!({"code":0, "data":{"fields":FIELDS, "items":rows}})
}

fn observation(status: u16, bytes: Vec<u8>) -> Response {
    Response {
        status,
        received_at_ns: 0,
        retry_after_ms: None,
        bytes,
    }
}

fn proof(kind: wit::ProbeCheckKind, payload: &Value) -> Option<CheckVerdict> {
    check_response(
        kind,
        &shanghai_probe(),
        &observation(200, serde_json::to_vec(payload).unwrap()),
    )
}

#[test]
fn daily_probe_query_binds_local_dates_venue_and_all_fields() {
    let response = shanghai_probe().request();
    assert_eq!(
        response,
        json!({
            "api_name":"daily","fields":"ts_code,trade_date,open,high,low,close,vol,amount",
            "params":{"ts_code":"600000.SH","start_date":"20261118","end_date":"20261202"}
        })
    );
    let start = event_nanos("2026-12-02T15:59:59Z").unwrap();
    for (target, code) in [("000001.XSHE", "000001.SZ"), ("830001.XBSE", "830001.BJ")] {
        let query = DailyProbe::for_target(target, start).unwrap().request();
        assert_eq!(query["params"]["ts_code"], code);
        assert_eq!(query["params"]["end_date"], "20261201");
    }
    for invalid in ["600000.SH", "abc000.XSHG", "60000.XSHG"] {
        assert!(DailyProbe::for_target(invalid, start).is_none());
    }
}

#[test]
fn a_verified_successful_table_can_prove_each_check_and_permission_only_connectivity() {
    let table = payload(json!([row(), row()]));
    for kind in [Authentication, Connectivity, HistoricalData] {
        assert!(matches!(proof(kind, &table), Some(CheckVerdict::Ready)));
    }
    let permission = json!({"code":2002});
    assert!(matches!(
        proof(Connectivity, &permission),
        Some(CheckVerdict::Ready)
    ));
    for kind in [Authentication, HistoricalData] {
        assert!(matches!(
            proof(kind, &permission),
            Some(CheckVerdict::Failed(PERMISSION))
        ));
    }
    for kind in [Authentication, Connectivity, HistoricalData] {
        assert!(matches!(
            proof(kind, &json!({"code":-1000})),
            Some(CheckVerdict::Failed("TUSHARE_PROVIDER_ERROR"))
        ));
        assert!(matches!(
            check_response(
                kind,
                &shanghai_probe(),
                &observation(403, br#"{"code":2002}"#.to_vec())
            ),
            Some(CheckVerdict::Failed("TUSHARE_HTTP_STATUS"))
        ));
        assert!(matches!(
            check_response(
                kind,
                &shanghai_probe(),
                &observation(200, br#"{"code":0,"code":2002}"#.to_vec())
            ),
            Some(CheckVerdict::Failed(INVALID))
        ));
    }
}

#[test]
fn malformed_tables_and_unusable_bars_produce_their_original_check_outcomes() {
    for table in [
        json!({"code":0}),
        json!({"code":0,"data":{"fields":["a","a"],"items":[]}}),
        payload(json!([[]])),
    ] {
        assert!(matches!(
            proof(Connectivity, &table),
            Some(CheckVerdict::Failed(INVALID))
        ));
    }
    let empty = payload(json!([]));
    assert!(matches!(
        proof(Authentication, &empty),
        Some(CheckVerdict::Ready)
    ));
    assert!(matches!(
        proof(HistoricalData, &empty),
        Some(CheckVerdict::Failed("TUSHARE_EMPTY_RESPONSE"))
    ));
    for (index, invalid) in [
        (0, json!("000001.SZ")),
        (1, json!("20261203")),
        (1, json!("20261131")),
        (2, json!(0)),
        (3, json!(9)),
        (4, json!(11)),
        (5, json!(-1)),
        (6, json!(-1)),
        (7, json!(-1)),
        (6, json!("1e129")),
    ] {
        let mut wrong = row();
        wrong[index] = invalid;
        assert!(matches!(
            proof(HistoricalData, &payload(json!([wrong]))),
            Some(CheckVerdict::Failed("TUSHARE_EMPTY_RESPONSE"))
        ));
    }
    let mut conflict = row();
    conflict[3] = json!(13);
    assert!(matches!(
        proof(HistoricalData, &payload(json!([row(), conflict]))),
        Some(CheckVerdict::Failed("TUSHARE_EMPTY_RESPONSE"))
    ));
}
