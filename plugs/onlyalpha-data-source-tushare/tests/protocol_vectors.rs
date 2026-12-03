use onlyalpha_data_source_tushare::{
    daily::{adjusted_price, date},
    mapping,
    protocol::{Error, MAX_RESPONSE, Table},
};
use serde_json::json;
#[test]
fn response_protocol_rejects_non_table_permissions_duplicates_and_wrong_width() {
    for raw in [
        br#"null"#.as_slice(),
        br#"{"code":0,"data":{"fields":["a","a"],"items":[]}}"#,
        br#"{"code":0,"code":0,"data":{"fields":["a"],"items":[]}}"#,
        br#"{"code":0,"data":{"fields":["a"],"items":[[1,2]]}}"#,
    ] {
        assert!(Table::decode(raw).is_err())
    }
    assert_eq!(
        Table::decode(br#"{"code":2002,"msg":"SECRET token echo"}"#).unwrap_err(),
        Error::Permission
    );
    assert_eq!(
        Table::decode(br#"{"code":-2001,"msg":"SECRET"}"#).unwrap_err(),
        Error::Provider
    );
    assert!(!Error::Provider.to_string().contains("SECRET"));
    assert_eq!(
        Table::decode(&vec![b' '; MAX_RESPONSE + 1]).unwrap_err(),
        Error::TooLarge
    );
}
#[test]
fn exact_rational_adjustment_independent_fixed_vectors() {
    for (p, f, a, want) in [
        ("10.35", "2", "4", "5.18"),
        ("10.35", "2", "1", "20.70"),
        ("1.005", "1", "1", "1.00"),
        ("1.015", "1", "1", "1.02"),
        (
            "100000000000000000000.005",
            "1",
            "1",
            "100000000000000000000.00",
        ),
        ("1", "1", "3", "0.33"),
    ] {
        assert_eq!(adjusted_price(p, f, a).unwrap(), want)
    }
    for (p, f, a) in [
        ("1", "0", "1"),
        ("NaN", "1", "1"),
        ("1", "1", "0"),
        ("-1", "1", "1"),
    ] {
        assert!(adjusted_price(p, f, a).is_err())
    }
}
#[test]
fn symbols_and_historical_reference_require_explicit_joined_facts() {
    assert!(date("00000101").is_err());
    assert!(date("20250230").is_err());
    assert_eq!(mapping::symbol("600000.XSHG").unwrap(), "600000.SH");
    assert_eq!(mapping::symbol("000001.XSHE").unwrap(), "000001.SZ");
    assert_eq!(mapping::symbol("430047.XBSE").unwrap(), "430047.BJ");
    for id in ["60000.XSHG", "600000.XHKG", "６０００００.XSHG"] {
        assert!(mapping::symbol(id).is_err())
    }
    let raw = json!({"ts_code":"600000.SH","exchange":"SSE","market":"主板","security_type":"COMMON_STOCK","lot_size":"100","price_tick":"0.01","st_status":false,"suspended":false,"pre_close":"10.00","trade_date":"2025-01-02","effective_to":"2025-01-03","source_version":"tushare-fixture-v1","data_version":"reference-v1"});
    let r = mapping::ashare_reference(&raw).unwrap();
    assert_eq!(r.instrument().to_string(), "600000.XSHG");
    assert_eq!(r.record()["previous_close"], "10");
    assert_eq!(r.record()["source"], "TUSHARE");
    for field in [
        "st_status",
        "suspended",
        "security_type",
        "source_version",
        "data_version",
        "trade_date",
    ] {
        let mut v = raw.clone();
        v.as_object_mut().unwrap().remove(field);
        assert!(mapping::ashare_reference(&v).is_err(), "{field}")
    }
    let mut mismatch = raw.clone();
    mismatch["exchange"] = json!("SZSE");
    assert!(mapping::ashare_reference(&mismatch).is_err());
}

use onlyalpha_data_source_tushare::{
    daily::{Asset, Evidence, SecuritiesResult, SecurityScope, frozen_securities},
    protocol::{Result, securities_query},
};
fn table(fields: &[&str], items: Vec<serde_json::Value>) -> Vec<u8> {
    serde_json::to_vec(&json!({"code":0,"data":{"fields":fields,"items":items}})).unwrap()
}
fn securities(exchange: &str, asset: Asset, response: Vec<u8>) -> Result<SecuritiesResult> {
    frozen_securities(
        exchange,
        asset,
        Evidence {
            query: securities_query(exchange, asset)?,
            response,
        },
        std::time::Instant::now() + std::time::Duration::from_secs(5),
    )
}
#[test]
fn securities_are_not_fabricated_historical_references() {
    let raw = table(
        &[
            "ts_code",
            "name",
            "market",
            "exchange",
            "list_date",
            "delist_date",
        ],
        vec![json!([
            "600000.SH",
            "浦发银行",
            "主板",
            "SSE",
            "19991110",
            null
        ])],
    );
    let result = securities("SSE", Asset::Equity, raw).unwrap();
    assert_eq!(result.evidence.query.api, "stock_basic");
    assert_eq!(result.scope, SecurityScope::ListedEquities);
    assert_eq!(result.exchange, "SSE");
    assert_eq!(result.rows.len(), 1);
    let table = Table::decode(&result.evidence.response).unwrap();
    let value = serde_json::to_value(&table.rows[0]).unwrap();
    assert!(mapping::ashare_reference(&value).is_err());
}
#[test]
fn listed_fund_candidates_filter_exchange_without_rewriting_original_evidence() {
    let raw = table(
        &["ts_code", "name", "market", "list_date", "delist_date"],
        vec![
            json!(["510300.SH", "沪深300ETF", "E", "20120528", null]),
            json!(["159919.SZ", "沪深300ETF", "E", "20120528", null]),
            json!(["501001.SH", "示例LOF", "E", "20150101", null]),
        ],
    );
    for (exchange, expected) in [
        ("SSE", vec!["501001.SH", "510300.SH"]),
        ("SZSE", vec!["159919.SZ"]),
        ("BSE", vec![]),
    ] {
        let result = securities(exchange, Asset::Etf, raw.clone()).unwrap();
        assert_eq!(result.scope, SecurityScope::ListedFundCandidates);
        assert_eq!(result.exchange, exchange);
        assert_eq!(
            result
                .rows
                .iter()
                .map(|row| row["ts_code"].as_str().unwrap())
                .collect::<Vec<_>>(),
            expected
        );
        assert_eq!(result.evidence.response, raw);
        assert_eq!(
            Table::decode(&result.evidence.response).unwrap().rows.len(),
            3
        );
        assert_eq!(result.evidence.query.parameters["market"], "E");
    }
    let wrong_market = table(
        &["ts_code", "name", "market", "list_date", "delist_date"],
        vec![json!(["510300.SH", "错误市场", "O", "20120528", null])],
    );
    assert!(matches!(
        securities("SSE", Asset::Etf, wrong_market),
        Err(Error::Shape)
    ));
}
