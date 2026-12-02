use super::*;

#[test]
fn official_hmac_vector_and_archived_client_vector() {
    // Binance 官方公开测试向量，未绑定任何账户。
    let payload = b"symbol=LTCBTC&side=BUY&type=LIMIT&timeInForce=GTC&quantity=1&price=0.1&recvWindow=5000&timestamp=1499827319559";
    assert_eq!(
        signature(
            b"NhqPtmdSJYdKjVHjA7PZj4Mge3R5YNiP1e3UZjInClVN65XAbvqqM6A7H5fATj0j",
            payload
        )
        .unwrap(),
        "c8db56825ae71d6d79447849e617115f4a920fa2acdcab2b053c4b2838bd6b71"
    );
    assert_eq!(
        signature(
            b"secret-value",
            b"recvWindow=5000&symbol=BTCUSDT&timestamp=1000"
        )
        .unwrap(),
        "3669540deb37f37c237d516b9124b86e2220f007228afb67198cf7b629c4766c"
    );
}

#[test]
fn ambiguous_side_effect_is_unknown_and_definitive_parameter_rejection_is_known() {
    for (status, code) in [
        (500, -1102),
        (503, -1000),
        (409, -2010),
        (400, -1006),
        (400, -1007),
        (400, -99999),
    ] {
        assert_eq!(error_outcome(status, Some(code)), DispatchResult::Unknown);
    }
    assert_eq!(error_outcome(400, None), DispatchResult::Unknown);
    assert_eq!(error_outcome(400, Some(-1102)), DispatchResult::Rejected);

    let response = wire_json(br#"{"code":-1021,"extension":1.5}"#).unwrap();
    assert_eq!(
        error_outcome(400, response["code"].as_i64()),
        DispatchResult::Rejected
    );
    let finite_underflow = wire_json(br#"{"code":-1021,"extension":1e-4097}"#).unwrap();
    assert_eq!(
        error_outcome(400, finite_underflow["code"].as_i64()),
        DispatchResult::Rejected
    );
    let large_integer = "9".repeat(400);
    let exact = format!(r#"{{"code":-1021,"extension":[{large_integer},-0.0,-1e-4097]}}"#);
    let exact = wire_json(exact.as_bytes()).unwrap();
    assert_eq!(
        exact["extension"][0].as_number().unwrap().as_str(),
        large_integer
    );
    assert_eq!(exact["extension"][1].as_number().unwrap().as_str(), "-0.0");
    assert_eq!(
        exact["extension"][2].as_number().unwrap().as_str(),
        "-1e-4097"
    );
    let overflowing_mantissa = format!(r#"{{"code":-1021,"extension":{}.1}}"#, "9".repeat(309));
    for raw in [
        r#"{"code":-1021,"extension":1e999}"#,
        &overflowing_mantissa,
        r#"{"code":-1021,"co\u0064e":-1022}"#,
        r#"{"code":{"$serde_json::private::Number":"-1021"}}"#,
    ] {
        assert!(wire_json(raw.as_bytes()).is_err());
    }
    let exhausted_work = format!(
        r#"{{"code":-1021,"extension":{}{}}}"#,
        "[".repeat(40),
        "]".repeat(40)
    );
    assert!(wire_json(exhausted_work.as_bytes()).is_err());
}
