// 用产品客户端核对协议边界，不在这里模拟正式受理与发布。
use onlyalpha_json::{Value, parse_record};
use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    process::{Command, Output},
    time::Duration,
};

const ID: &str = "34686ecf-57df-4735-9c63-78c061831fc5";
const PREP: &str = "b39246b7-c6cd-4d66-a987-ae8484a6c8a4";
const TOKEN: &str = "a-valid-local-only-test-token-for-protocol";

fn binary() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_OnlyAlpha"));
    c.env_clear();
    c
}

fn export() -> Vec<u8> {
    let out = binary().arg("openapi").output().unwrap();
    assert!(out.status.success(), "{:?}", out.stderr);
    assert!(out.stderr.is_empty());
    out.stdout
}

#[test]
fn exported_contract_is_canonical_and_contains_only_public_operations() {
    let bytes = export();
    assert_eq!(export(), bytes);
    assert_eq!(
        bytes.as_slice(),
        include_bytes!("../../contracts/http/openapi.json")
    );
    assert_eq!(
        binary()
            .args(["openapi", "unused"])
            .status()
            .unwrap()
            .code(),
        Some(2)
    );
    let doc = parse_record(&bytes, 2 << 20).unwrap();
    assert_eq!(bytes, format!("{doc:#}\n").as_bytes());
    assert!(doc["openapi"].as_str().unwrap().starts_with("3.1."));
    assert_eq!(
        doc["components"]["securitySchemes"]["bearer"]["scheme"],
        "bearer"
    );
    let schemas = &doc["components"]["schemas"];
    assert_eq!(
        doc["info"],
        onlyalpha_json::json!({"title":"OnlyAlpha","version":"1.0.0"})
    );
    assert!(
        schemas["Run"]["required"]
            .as_array()
            .unwrap()
            .contains(&Value::from("attempt_id"))
    );
    for key in ["Parameter", "Observation"] {
        for choice in schemas[key]["oneOf"].as_array().unwrap() {
            assert_eq!(choice["additionalProperties"], false);
        }
    }
    let paths = doc["paths"].as_object().unwrap();
    assert_eq!(paths.len(), 19);
    for (path, item) in paths {
        assert!(path.starts_with("/v1/"));
        assert!(!path.contains("operator") && !path.contains("deploy"));
        for (method, operation) in item.as_object().unwrap() {
            assert!(matches!(method.as_str(), "get" | "post"));
            assert!(operation["security"][0]["bearer"].is_array());
            for status in [
                "200", "400", "401", "403", "408", "409", "413", "415", "422", "503",
            ] {
                assert!(
                    operation["responses"][status]["content"]["application/json"]["schema"]
                        .is_object(),
                    "{path} {status}"
                );
            }
            assert_eq!(operation["requestBody"].is_object(), method == "post");
        }
    }
    for path in [
        "/v1/factors/validate",
        "/v1/research",
        "/v1/research/preparations/{preparation_command_id}",
        "/v1/backtests",
        "/v1/backtests/submissions/{command_id}",
        "/v1/backtests/{run_id}",
        "/v1/backtests/{run_id}/publications/{fingerprint}/statistics",
    ] {
        assert!(paths.contains_key(path), "{path}");
    }
}

fn read_request(stream: &mut TcpStream) -> (String, Value) {
    stream
        .set_read_timeout(Some(Duration::from_secs(6)))
        .unwrap();
    let mut buf = Vec::new();
    while !buf.ends_with(b"\r\n\r\n") {
        assert!(buf.len() < 8192);
        let mut b = [0];
        stream.read_exact(&mut b).unwrap();
        buf.push(b[0]);
    }
    let header = String::from_utf8(buf).unwrap();
    let headers = header.to_lowercase();
    assert!(headers.contains(&format!("authorization: bearer {TOKEN}")));
    let n = headers
        .lines()
        .find_map(|s| s.strip_prefix("content-length: "))
        .map(|s| s.parse::<usize>().unwrap())
        .unwrap_or(0);
    let mut raw = vec![0; n];
    stream.read_exact(&mut raw).unwrap();
    (
        header.lines().next().unwrap().to_owned(),
        if n == 0 {
            Value::Null
        } else {
            parse_record(&raw, 4096).unwrap()
        },
    )
}

fn process(listener: &TcpListener, args: &[&str]) -> Command {
    let mut cmd = binary();
    cmd.env(
        "ONLYALPHA_API_URL",
        format!("http://{}", listener.local_addr().unwrap()),
    )
    .env("ONLYALPHA_API_TOKEN", TOKEN)
    .arg("backtest")
    .args(args);
    cmd
}

fn unsuccessful(out: Output, code: &str) {
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    let diagnostic = String::from_utf8(out.stderr).unwrap();
    assert!(
        diagnostic.contains(ID) && diagnostic.contains(code) && !diagnostic.contains(TOKEN),
        "{diagnostic}"
    );
}

#[test]
fn client_rejects_unrelated_receipts_and_inconsistent_terminal_snapshots() {
    use onlyalpha_json::json;
    let one_reply = |flag: &str, target: &str, body: Value, code: &str| {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut cmd = process(&listener, &[flag, ID]);
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let (line, request) = read_request(&mut stream);
            assert_eq!(request, Value::Null);
            let text = body.to_string();
            write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",text.len()).unwrap();
            line
        });
        let out = cmd.output().unwrap();
        assert_eq!(
            server.join().unwrap(),
            format!("GET /v1/backtests/{target} HTTP/1.1")
        );
        unsuccessful(out, code);
    };
    one_reply(
        "--lookup-submission-id",
        &format!("submissions/{ID}"),
        json!({"state":"ACCEPTED","receipt":{"command_id":ID,"run_id":PREP,"specification_fingerprint":"a".repeat(64),"accepted_at":"2026-12-25T00:00:00.000000Z"}}),
        "MISMATCH",
    );
    let status = json!({"state":"COMPLETED","run_id":ID,"kind":"BACKTEST","revision":"2",
        "terminal":true,"cancel_requested":false,"attempt_number":"1","attempt_id":PREP,
        "attempt_state":"SUCCEEDED","publication_fingerprint":"a".repeat(64)});
    for (key, value) in [
        ("attempt_state", json!("FAILED")),
        ("cancel_requested", json!(true)),
    ] {
        let mut invalid = status.clone();
        invalid[key] = value;
        one_reply("--run-id", ID, invalid, "MISMATCH");
    }
    one_reply(
        "--run-id",
        ID,
        json!({"state":"CANCEL_REQUESTED","run_id":ID,"kind":"BACKTEST",
        "revision":"2","terminal":false,"cancel_requested":true,"attempt_number":"1","attempt_id":PREP,
        "attempt_state":"ACTIVE","publication_fingerprint":null}),
        "CANCEL_REQUESTED",
    );
    one_reply(
        "--run-id",
        ID,
        json!([
            "BACKTEST",
            ID,
            "2",
            "COMPLETED",
            true,
            false,
            PREP,
            "1",
            "SUCCEEDED",
            "a".repeat(64)
        ]),
        "UNAVAILABLE",
    );
    mismatched_confirmation_statistics();
}

// 即使 Run、Attempt、发布和规格都对得上，返回另一种撮合模型的统计也不能报成功。
fn mismatched_confirmation_statistics() {
    use onlyalpha_json::{compact_bytes, json};
    let run = "da7855d6-40e4-4562-9d23-bf169c621801";
    let pin = "a".repeat(64);
    let spec = "b".repeat(64);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let path = std::env::temp_dir().join(format!("onlyalpha-model-{}.json", std::process::id()));
    let mut request = json!({"market":"BINANCE_SPOT","profile":"BTC_SPOT_MINUTE_BACKTEST_V1",
        "preparation_command_id":PREP,"preparation_fingerprint":"c".repeat(64)});
    std::fs::File::create_new(&path)
        .unwrap()
        .write_all(&compact_bytes(&request))
        .unwrap();
    let mut cmd = process(
        &listener,
        &["--request", path.to_str().unwrap(), "--submission-id", ID],
    );
    request["command_id"] = ID.into();
    let replies = [
        (
            "POST /v1/backtests HTTP/1.1".to_owned(),
            request,
            json!({"command_id":ID,"run_id":run,"specification_fingerprint":spec,"accepted_at":"2026-12-25T00:00:00.000000Z"}),
        ),
        (
            format!("GET /v1/backtests/{run} HTTP/1.1"),
            Value::Null,
            json!({"state":"COMPLETED","run_id":run,"kind":"BACKTEST","revision":"2","terminal":true,"cancel_requested":false,
                "attempt_number":"1","attempt_id":PREP,"attempt_state":"SUCCEEDED","publication_fingerprint":pin}),
        ),
        (
            format!("GET /v1/backtests/{run}/publications/{pin}/statistics HTTP/1.1"),
            Value::Null,
            json!({"schema_version":1,"run_id":run,"attempt_id":PREP,"publication_fingerprint":pin,"specification_fingerprint":spec,
                "strategy_revision_fingerprint":"d".repeat(64),"market_data_revision_fingerprint":"e".repeat(64),
                "release_manifest_fingerprint":"f".repeat(64),"market":"BINANCE_SPOT","instrument_id":"BTCUSDT.BINANCE",
                "start_ns":"1796083200000000000","end_ns":"1796169600000000000","bar_count":"1440","currency":"USDT",
                "trade_count":"0","initial_cash":"1000.00000000","initial_equity":"1000.00000000",
                "final_cash":"1000.00000000","final_equity":"1000.00000000","net_pnl":"0.00000000",
                "maximum_drawdown":"0.00000000","fees":{"USDT":"0.00000000"},"funding":"NOT_APPLICABLE","margin":"NOT_APPLICABLE"}),
        ),
    ];
    let out = std::thread::scope(|s| {
        let child = s.spawn(move || cmd.output().unwrap());
        listener.set_nonblocking(true).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let mut responses = replies.into_iter();
        while !child.is_finished() {
            assert!(std::time::Instant::now() < deadline);
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let (line, body, reply) = responses.next().expect("客户端多发了请求");
                    stream.set_nonblocking(false).unwrap();
                    assert_eq!(read_request(&mut stream), (line, body));
                    let text = reply.to_string();
                    write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",text.len()).unwrap();
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::yield_now(),
                Err(e) => panic!("{e}"),
            }
        }
        assert_eq!(responses.len(), 0);
        child.join().unwrap()
    });
    std::fs::remove_file(path).unwrap();
    unsuccessful(out, "MISMATCH");
}

#[test]
fn client_does_not_redirect_or_replay_an_uncertain_confirmation() {
    use onlyalpha_json::{compact_bytes, json};
    let error = |status: &str, code: &str| {
        let body = json!({"code":code}).to_string();
        format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    };
    let redirect = "HTTP/1.1 307 Temporary Redirect\r\nLocation: /v1/backtests\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
    let timeout = error("408 Request Timeout", "REQUEST_TIMEOUT");
    let unknown = "OUTCOME_UNKNOWN";
    for (market, profile, reply, expected) in [
        ("BINANCE_SPOT", None, "", unknown),
        ("BINANCE_SPOT", None, redirect, unknown),
        (
            "BINANCE_SPOT",
            None,
            &error("408 Request Timeout", "INVALID"),
            unknown,
        ),
        (
            "BINANCE_SPOT",
            None,
            &error("503 Service Unavailable", "REQUEST_TIMEOUT"),
            unknown,
        ),
        // 只有完整且与协议错误码匹配的 408，才能确定本次请求在分派前被拒绝。
        ("BINANCE_SPOT", None, &timeout[..timeout.len() - 1], unknown),
        ("BINANCE_SPOT", None, &timeout, "REQUEST_TIMEOUT"),
        (
            "BINANCE_SPOT",
            Some(json!("BTC_SPOT_MINUTE_BACKTEST_V1")),
            "",
            unknown,
        ),
        (
            "BINANCE_USDM",
            Some(json!("BTC_USDM_MINUTE_BACKTEST_V1")),
            "",
            unknown,
        ),
        ("BINANCE_SPOT", Some(Value::Null), "", "INVALID"),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let path =
            std::env::temp_dir().join(format!("onlyalpha-confirm-{}.json", std::process::id()));
        let mut data = json!({"market":market,"preparation_command_id":PREP,
            "preparation_fingerprint":"a".repeat(64)});
        if let Some(value) = profile {
            data["profile"] = value;
        }
        std::fs::File::create_new(&path)
            .unwrap()
            .write_all(&compact_bytes(&data))
            .unwrap();
        let mut cmd = process(
            &listener,
            &["--request", path.to_str().unwrap(), "--submission-id", ID],
        );
        data["command_id"] = ID.into();
        let (out, attempts) = std::thread::scope(|s| {
            let handle = s.spawn(move || cmd.output().unwrap());
            listener.set_nonblocking(true).unwrap();
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            let mut attempts = 0;
            while !handle.is_finished() {
                assert!(
                    std::time::Instant::now() < deadline,
                    "client did not finish"
                );
                if let Ok((mut stream, _)) = listener.accept() {
                    attempts += 1;
                    stream.set_nonblocking(false).unwrap();
                    let (request, body) = read_request(&mut stream);
                    assert_eq!(request, "POST /v1/backtests HTTP/1.1");
                    assert_eq!(body, data);
                    stream.write_all(reply.as_bytes()).unwrap();
                } else {
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
            (handle.join().unwrap(), attempts)
        });
        std::fs::remove_file(path).unwrap();
        if expected == "INVALID" {
            assert_eq!(attempts, 0, "{out:?}");
            assert_eq!(out.status.code(), Some(2));
            assert!(out.stdout.is_empty());
            assert_eq!(
                listener.accept().unwrap_err().kind(),
                std::io::ErrorKind::WouldBlock
            );
        } else {
            assert_eq!(attempts, 1, "{out:?}");
            unsuccessful(out, expected);
        }
    }
}
