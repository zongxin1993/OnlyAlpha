use super::*;
use crate::http::routes;
use reqwest::{Client, StatusCode};
use std::collections::BTreeSet;

const READ: &str = "observe-only-protocol-test-credential";
const WRITE: &str = "operate-only-protocol-test-credential";
const ID: &str = "cba193dd-caf1-4132-b358-fe19a36c659a";
const PREP: &str = "27571d59-290f-41c1-ad0f-f9944b553e21";

fn config() -> Value {
    json!([
        {"subject":"reader","token_sha256":sha256_hex(READ.as_bytes()),"access":"observe"},
        {"subject":"writer","token_sha256":sha256_hex(WRITE.as_bytes()),"access":"operate"}
    ])
}

#[test]
fn strict_grants_and_exact_protocol_values() {
    let mut duplicate = config();
    duplicate[1]["token_sha256"] = duplicate[0]["token_sha256"].clone();
    assert!(grants(&duplicate.to_string()).is_err());
    for raw in [r#"[]"#, r#"[{"subject":"a","subject":"b"}]"#] {
        assert!(grants(raw).is_err());
    }
    assert!(
        grants(&json!([["reader", "observe", sha256_hex(READ.as_bytes())]]).to_string()).is_err()
    );
    let mut scoped = config();
    scoped[0]["subject"] = "writer".into();
    scoped[0]["research_sources"] = json!(["a".repeat(64)]);
    let access = grants(&scoped.to_string()).unwrap();
    let pin = "a".repeat(64);
    assert!(
        access[&sha256_hex(READ.as_bytes())]
            .subject
            .allows_research(Some(&pin))
    );
    assert!(
        !access[&sha256_hex(WRITE.as_bytes())]
            .subject
            .allows_research(Some(&pin))
    );
    scoped[0]["research_sources"] = json!([pin, pin]);
    assert!(grants(&scoped.to_string()).is_err());
    for (field, value) in [
        ("access", "admin"),
        ("token_sha256", "x"),
        ("subject", ""),
        ("owner", "x"),
    ] {
        let mut v = config();
        v[0][field] = value.into();
        assert!(grants(&v.to_string()).is_err());
    }
    for denied in [
        "0.0.0.0:20",
        "[::]:80",
        "127.0.0.1:80/path",
        "localhost:80",
        "127.0.0.1:99@10.0.0.1:99",
    ] {
        assert!(local(denied).is_none());
    }
    assert!(local("[::1]:0").is_some());
    let input = json!({
        "factor_confirmation_command_id":ID,"factor_publication_command_id":PREP,
        "parameters":{"integer":{"integer":"9007199254740993"},"decimal":{"decimal":"1.0000000000000001"}}
    });
    let r = Factor::deserialize(&input).unwrap().record().unwrap();
    assert_eq!(r["parameters"]["integer"].as_u64(), Some(9007199254740993));
    assert_eq!(r["parameters"]["decimal"], "1.0000000000000001");
    let mut float = input;
    float["parameters"]["integer"] = json!(9007199254740993u64);
    assert!(Factor::deserialize(float).is_err());
    let (_, doc) = routes::router();
    let doc = parse_record(doc.to_json().unwrap().as_bytes(), 2 << 20).unwrap();
    let schemas = doc["components"]["schemas"].as_object().unwrap();
    fn refs(v: &Value, names: &BTreeSet<&str>) {
        match v {
            Value::Object(m) => {
                if let Some(reference) = m.get("$ref").and_then(Value::as_str) {
                    assert!(
                        names.contains(reference.strip_prefix("#/components/schemas/").unwrap()),
                        "{reference}"
                    );
                }
                for member in m.values() {
                    refs(member, names)
                }
            }
            Value::Array(a) => {
                for member in a {
                    refs(member, names)
                }
            }
            _ => (),
        }
    }
    refs(&doc, &schemas.keys().map(String::as_str).collect());
    assert_eq!(
        schemas["Statistics"]["properties"]["final_equity"]["type"],
        "string"
    );
    let choices = schemas["RecordedSource"]["oneOf"].as_array().unwrap();
    assert_eq!(choices.len(), 2);
    for single in [true, false] {
        let choice = choices
            .iter()
            .find(|item| item["properties"].get("integration_id").is_some() == single)
            .unwrap();
        let required = choice["required"].as_array().unwrap();
        for field in [
            "integration_id",
            "integration_revision_fingerprint",
            "market_data_revision_fingerprint",
            "parts",
        ] {
            let expected = single != (field == "parts");
            assert_eq!(choice["properties"].get(field).is_some(), expected);
            assert_eq!(required.iter().any(|v| v == field), expected);
        }
        if !single {
            assert_eq!(choice["properties"]["parts"]["minItems"], 2);
        }
        assert_eq!(choice["additionalProperties"], false);
    }
    assert_eq!(schemas["Confirmation"]["additionalProperties"], false);
    assert_eq!(
        schemas["Certificate"]["properties"]["expression_sha256"]["type"],
        "string"
    );
    assert!(
        schemas["Certificate"]["required"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "expression_sha256")
    );
    for (name, field, ty) in [
        ("Confirmation", "profile", "string"),
        ("Manual", "profile", "string"),
        ("Manual", "initial_cash", "string"),
        ("Statistics", "profile", "string"),
        ("Statistics", "closed_cycles", "string"),
        ("Statistics", "peak_margin", "string"),
        ("Statistics", "maintenance_required", "string"),
        ("Statistics", "benchmark", "object"),
    ] {
        assert_eq!(
            schemas[name]["properties"][field]["type"], ty,
            "{name}.{field}"
        );
        assert!(
            !schemas[name]["required"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v == field)
        );
    }
}

#[tokio::test]
async fn listens_once_and_rejects_invalid_wire_requests() {
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut host = Endpoint::listen(
        socket,
        grants(&config().to_string()).unwrap(),
        BTreeMap::new(),
    )
    .unwrap();
    let base = format!("http://{}", host.address);
    let client = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .retry(reqwest::retry::never())
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let url = format!("{base}/v1/backtests");
    let post = || {
        client
            .post(&url)
            .bearer_auth(WRITE)
            .header("content-type", "application/json")
    };
    async fn reject(req: reqwest::RequestBuilder, expected: u16, code: &str) {
        let r = req.send().await.unwrap();
        assert_eq!(r.status().as_u16(), expected);
        assert_eq!(r.headers()["content-type"], "application/json");
        assert_eq!(
            parse_record(&r.bytes().await.unwrap(), 1024).unwrap(),
            json!({"code":code})
        );
    }
    reject(client.post(&url), 401, "UNAUTHENTICATED").await;
    assert!(TcpListener::bind(host.address).await.is_err());
    reject(
        post().header("authorization", format!("Bearer {READ}")),
        401,
        "UNAUTHENTICATED",
    )
    .await;
    reject(
        client.get(&url).bearer_auth(WRITE),
        405,
        "METHOD_NOT_ALLOWED",
    )
    .await;
    reject(
        client.get(format!("{base}/v0/backtests")).bearer_auth(READ),
        404,
        "NOT_FOUND",
    )
    .await;
    reject(client.post(&url).bearer_auth(READ), 403, "DENIED").await;
    reject(
        client.post(&url).bearer_auth(WRITE),
        415,
        "UNSUPPORTED_MEDIA_TYPE",
    )
    .await;
    reject(
        post().header("content-type", "text/plain"),
        415,
        "UNSUPPORTED_MEDIA_TYPE",
    )
    .await;
    reject(
        post().header("content-encoding", "gzip"),
        415,
        "UNSUPPORTED_MEDIA_TYPE",
    )
    .await;
    reject(
        post().body(vec![b' '; MAX_INPUT + 1]),
        413,
        "INPUT_TOO_LARGE",
    )
    .await;
    let body = json!({"command_id":ID,"market":"BINANCE_SPOT","preparation_command_id":PREP,"preparation_fingerprint":"b".repeat(64)});
    let prefix = body.to_string();
    for raw in [
        String::new(),
        "null".into(),
        "[]".into(),
        format!(r#"["BINANCE_SPOT","{PREP}","{ID}","{}"]"#, "b".repeat(64)),
        format!("{{\"subject\":\"other\",{}", &prefix[1..]),
        format!(r#"{{"\u0063ommand_id":"{ID}",{}"#, &prefix[1..]),
        format!(r#"{{"profile":null,{}"#, &prefix[1..]),
        format!("{body}null"),
    ] {
        reject(post().body(raw), 400, "INVALID").await;
    }
    reject(
        post().body(prefix.replace("BINANCE_SPOT", "BINANCE_USDM")),
        422,
        "CAPABILITY_NOT_READY",
    )
    .await;
    let run = format!("{url}/{ID}");
    reject(client.get(&run).bearer_auth(READ).body("x"), 400, "INVALID").await;
    reject(
        client
            .get(format!("{run}?subject=another"))
            .bearer_auth(READ),
        400,
        "INVALID",
    )
    .await;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut slow = tokio::net::TcpStream::connect(host.address).await.unwrap();
    slow.write_all(format!("POST /v1/backtests HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {WRITE}\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{",host.address).as_bytes()).await.unwrap();
    let mut response = String::new();
    tokio::time::timeout(Duration::from_secs(10), slow.read_to_string(&mut response))
        .await
        .unwrap()
        .unwrap();
    assert!(response.starts_with("HTTP/1.1 408 "));
    assert!(response.ends_with(r#"{"code":"REQUEST_TIMEOUT"}"#));
    assert!(host.calls.is_empty());
    // 真实 TCP 请求穿过路由和部署认证后，检查送到应用边界的精确原身份。
    let (response, ()) = tokio::join!(post().body(prefix).send(), async {
        let call = tokio::time::timeout(Duration::from_secs(5), host.calls.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(call.access.subject.id(), "writer");
        assert_eq!(call.op, "admit_backtest");
        assert_eq!(call.body["command_id"], ID);
        assert_eq!(call.body["preparation_command_id"], PREP);
        assert_eq!(call.body.as_object().unwrap().len(), 5);
        assert_eq!(call.body["market"], "BINANCE_SPOT");
        assert_eq!(call.body["profile"], "BTC_SPOT_NEXT_OPEN_BACKTEST_V1");
        let _ = call.reply.send(Err(Fault::UNAVAILABLE));
    });
    assert_eq!(response.unwrap().status(), StatusCode::SERVICE_UNAVAILABLE);
    let cursor = format!("{}.{}", "a".repeat(64), "b".repeat(64));
    let page = json!({"items":[],"next_cursor":null});
    for (path, op, query) in [
        (
            "market-data",
            "list_market_data",
            json!({"purpose":"RESEARCH","limit":1,"cursor":null}),
        ),
        (
            "factors",
            "list_factors",
            json!({"limit":32,"cursor":cursor}),
        ),
        (
            "strategies",
            "list_strategies",
            json!({"limit":1,"cursor":null}),
        ),
    ] {
        let request = |body: &Value| {
            client
                .post(format!("{base}/v1/catalog/{path}"))
                .bearer_auth(READ)
                .header("content-type", "application/json")
                .body(body.to_string())
        };
        for (key, value) in [
            ("owner", json!("writer")),
            ("limit", json!(0)),
            ("limit", json!(33)),
            ("cursor", json!("a".repeat(64))),
        ] {
            let mut invalid = query.clone();
            invalid[key] = value;
            reject(request(&invalid), 400, "INVALID").await;
        }
        for key in query.as_object().unwrap().keys() {
            let mut missing = query.clone();
            missing.as_object_mut().unwrap().remove(key);
            reject(request(&missing), 400, "INVALID").await;
        }
        assert!(host.calls.is_empty());
        let (response, ()) = tokio::join!(request(&query).send(), async {
            let call = tokio::time::timeout(Duration::from_secs(5), host.calls.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(call.access.subject.id(), "reader");
            assert!(!call.access.writable);
            assert_eq!(call.op, op);
            assert_eq!(call.body, query);
            assert!(call.reply.send(payload(page.clone(), None)).is_ok());
        });
        let response = response.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["cache-control"], "no-store");
        assert_eq!(
            parse_record(&response.bytes().await.unwrap(), 1024).unwrap(),
            page
        );
    }
    assert!(host.calls.is_empty());
    host.close().await.unwrap();
}
