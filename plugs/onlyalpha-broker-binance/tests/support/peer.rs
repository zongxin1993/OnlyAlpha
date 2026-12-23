use super::{CERT, KEY};
use hmac::{Hmac, KeyInit, Mac};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io::{Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::Duration,
};
use tokio_tungstenite::tungstenite::{Message, accept};

fn tls(tcp: TcpStream) -> rustls::StreamOwned<rustls::ServerConnection, TcpStream> {
    tcp.set_read_timeout(Some(Duration::from_secs(15))).unwrap();
    tcp.set_write_timeout(Some(Duration::from_secs(15)))
        .unwrap();
    let conf = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(
        vec![CertificateDer::from_pem_slice(CERT).unwrap()],
        PrivateKeyDer::from_pem_slice(KEY).unwrap(),
    )
    .unwrap();
    rustls::StreamOwned::new(rustls::ServerConnection::new(Arc::new(conf)).unwrap(), tcp)
}
pub(super) fn signature(data: &str) -> String {
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(b"offline-test-secret").unwrap();
    mac.update(data.as_bytes());
    mac.finalize()
        .into_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
pub(super) struct UserStream {
    pub addr: SocketAddr,
    pub frames: mpsc::Sender<Option<Value>>,
    thread: thread::JoinHandle<()>,
}
impl UserStream {
    pub fn new() -> Self {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let (send, recv) = mpsc::channel::<Option<Value>>();
        let thread = thread::spawn(move || {
            let (tcp, _) = l.accept().unwrap();
            let mut ws = accept(tls(tcp)).unwrap();
            let frame: Value = serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap();
            assert_eq!(frame["method"], "userDataStream.subscribe.signature");
            assert_eq!(frame["id"], "spot-user-stream");
            let params = &frame["params"];
            assert_eq!(params["apiKey"], "offline-test-key");
            assert_eq!(params["recvWindow"], 5000);
            assert_eq!(
                params["signature"],
                signature(&format!(
                    "apiKey={}&recvWindow={}&timestamp={}",
                    params["apiKey"].as_str().unwrap(),
                    params["recvWindow"],
                    params["timestamp"]
                ))
            );
            ws.send(Message::Text(
                json!({"id":"spot-user-stream","status":200,"result":{"subscriptionId":11}})
                    .to_string()
                    .into(),
            ))
            .unwrap();
            // 用例装载或重开 WASM 期间可以没有推送。由 finish 或发送端释放结束会话。
            while let Ok(Some(frame)) = recv.recv() {
                ws.send(Message::Text(frame.to_string().into())).unwrap();
            }
        });
        Self {
            addr,
            frames: send,
            thread,
        }
    }
    pub fn finish(self) {
        self.frames.send(None).unwrap();
        self.thread.join().unwrap();
    }
}
#[derive(Default)]
pub(super) struct Orders {
    pub writes: usize,
    pub cancels: usize,
    pub queries: usize,
    pub numbered_queries: usize,
    pub trades_queries: usize,
    pub wrong_order_id: bool,
    pub trades: Vec<Value>,
    pub executed_quantity: Option<String>,
    pub throttle_account: bool,
    pub throttled_requests: usize,
    pub expire_after_order_read: bool,
    pub expired: bool,
    pub application_bytes: usize,
    pub client: String,
    pub quantity: String,
    pub price: Option<String>,
    pub reject_before_write: bool,
    pub reject_cancel: bool,
    pub drop_response: bool,
    pub response_client: Option<String>,
    pub cancelled_client: Option<String>,
}
pub(super) struct Venue {
    pub addr: SocketAddr,
    pub state: Arc<Mutex<Orders>>,
    stop: Arc<std::sync::atomic::AtomicBool>,
    thread: thread::JoinHandle<()>,
}
impl Venue {
    pub fn new_with_witness() -> (Self, mpsc::Receiver<()>) {
        let (wrote, witness) = mpsc::channel();
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let state = Arc::new(Mutex::new(Orders::default()));
        let store = state.clone();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let done = stop.clone();
        let thread = thread::spawn(move || {
            for tcp in l.incoming() {
                let tcp = tcp.unwrap();
                if done.load(std::sync::atomic::Ordering::SeqCst) {
                    break;
                }
                let mut tls = tls(tcp);
                let mut bytes = vec![];
                while !bytes.ends_with(b"\r\n\r\n") {
                    let mut b = [0];
                    match tls.read(&mut b) {
                        Ok(1) => bytes.push(b[0]),
                        Ok(_) | Err(_) => break,
                    }
                    assert!(bytes.len() < 32768)
                }
                if bytes.is_empty() {
                    continue;
                }
                let header = String::from_utf8(bytes.clone()).unwrap();
                let mut line = header.lines().next().unwrap().split(' ');
                let verb = line.next().unwrap();
                let target = line.next().unwrap();
                let (path, query) = target.split_once('?').unwrap_or((target, ""));
                let mut params = BTreeMap::new();
                if path != "/api/v3/ping" {
                    let (public, sig) = query.rsplit_once("&signature=").unwrap();
                    assert_eq!(sig, signature(public));
                    assert!(
                        header
                            .to_ascii_lowercase()
                            .contains("x-mbx-apikey: offline-test-key\r\n")
                    );
                    for part in public.split('&') {
                        let (key, v) = part.split_once('=').unwrap();
                        assert!(params.insert(key, v).is_none());
                    }
                    assert_eq!(params["recvWindow"], "5000");
                    assert!(params["timestamp"].parse::<u64>().is_ok());
                }
                let mut state = store.lock().unwrap();
                let view = |s: &Orders| {
                    let executed = s.executed_quantity.as_deref().unwrap_or("0");
                    let status = if s.expired {
                        "EXPIRED"
                    } else if s.cancelled_client.is_some() {
                        "CANCELED"
                    } else if executed == "0" {
                        "NEW"
                    } else if executed == s.quantity {
                        "FILLED"
                    } else {
                        "PARTIALLY_FILLED"
                    };
                    json!({"symbol":"BTCUSDT","orderId":if s.wrong_order_id {72}else{71},"clientOrderId":s.cancelled_client.as_ref().unwrap_or(&s.client),"side":"BUY","type":if s.price.is_some(){"LIMIT"}else{"MARKET"},"origQty":s.quantity,
            "price":s.price.clone().unwrap_or_else(||"0".into()),"timeInForce":"GTC","executedQty":executed,"status":status,"updateTime":if s.expired {2000}else{1000}})
                };
                let mut status = "200 OK";
                let content = match (verb, path) {
                    ("GET", "/api/v3/ping") => json!({}),
                    ("GET", "/api/v3/account") if state.throttle_account => {
                        state.throttled_requests += 1;
                        status = "429 Too Many Requests";
                        json!({"code":-1003,"msg":"Too many requests."})
                    }
                    ("GET", "/api/v3/account") => {
                        assert_eq!(params["omitZeroBalances"], "false");
                        json!({"uid":7,"accountType":"SPOT","canTrade":true,"permissions":["SPOT"],"balances":[{"asset":"USDT","free":"1000.00","locked":"0"}]})
                    }
                    ("GET", "/api/v3/openOrders") => {
                        if state.writes > 0
                            && !state.expired
                            && state.cancelled_client.is_none()
                            && state.executed_quantity.as_ref() != Some(&state.quantity)
                        {
                            json!([view(&state)])
                        } else {
                            json!([])
                        }
                    }
                    ("GET", "/api/v3/order") => {
                        state.queries += 1;
                        assert_eq!(params["symbol"], "BTCUSDT");
                        if state.writes == 0 {
                            status = "400 Bad Request";
                            json!({"code":-2013,"msg":"Order does not exist."})
                        } else {
                            match (params.get("orderId"), params.get("origClientOrderId")) {
                                (Some(&"71"), None) => state.numbered_queries += 1,
                                (None, Some(client)) => assert_eq!(
                                    *client,
                                    state.cancelled_client.as_ref().unwrap_or(&state.client)
                                ),
                                _ => panic!("expected exactly one original order selector"),
                            }
                            let result = view(&state);
                            if std::mem::take(&mut state.expire_after_order_read) {
                                state.expired = true;
                            }
                            result
                        }
                    }
                    ("GET", "/api/v3/myTrades") => {
                        state.trades_queries += 1;
                        assert_eq!(params["symbol"], "BTCUSDT");
                        assert_eq!(params["orderId"], "71");
                        assert_eq!(params["fromId"], "0");
                        assert_eq!(params["limit"], "1000");
                        json!(state.trades)
                    }
                    ("POST", "/api/v3/order") => {
                        wrote.send(()).unwrap();
                        state.application_bytes += bytes.len();
                        state.writes += 1;
                        assert!(!state.reject_before_write);
                        assert_eq!(params["symbol"], "BTCUSDT");
                        assert_eq!(params["side"], "BUY");
                        assert_eq!(params["newOrderRespType"], "ACK");
                        match params["type"] {
                            "LIMIT" => {
                                assert!(params.contains_key("price"));
                                assert_eq!(params["timeInForce"], "GTC");
                            }
                            "MARKET" => {
                                assert!(!params.contains_key("price"));
                                assert!(!params.contains_key("timeInForce"));
                            }
                            other => panic!("unexpected order type {other}"),
                        }
                        state.client = params["newClientOrderId"].into();
                        state.quantity = params["quantity"].into();
                        state.price = params.get("price").map(|s| s.to_string());
                        if state.drop_response {
                            continue;
                        }
                        json!({"orderId":71,"symbol":"BTCUSDT","clientOrderId":state.response_client.as_ref().unwrap_or(&state.client)})
                    }
                    ("DELETE", "/api/v3/order") => {
                        wrote.send(()).unwrap();
                        state.cancels += 1;
                        assert_eq!(params["orderId"], "71");
                        assert_eq!(params["origClientOrderId"], state.client);
                        if state.reject_cancel {
                            status = "400 Bad Request";
                            json!({"code":-1021,"msg":"Timestamp outside recvWindow."})
                        } else {
                            state.cancelled_client = Some(params["newClientOrderId"].into());
                            json!({"orderId":71,"symbol":"BTCUSDT","clientOrderId":state.cancelled_client,"origClientOrderId":state.client,"status":"CANCELED"})
                        }
                    }
                    _ => panic!("unexpected venue route {verb} {path}"),
                };
                let raw = content.to_string();
                let retry_after = if status.starts_with("429") {
                    "Retry-After: 120\r\n"
                } else {
                    ""
                };
                write!(tls,"HTTP/1.1 {status}\r\n{retry_after}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",raw.len(),raw).unwrap();
                tls.flush().unwrap();
            }
        });
        (
            Self {
                addr,
                state,
                stop,
                thread,
            },
            witness,
        )
    }
    pub fn finish(self) {
        self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        TcpStream::connect(self.addr).unwrap();
        self.thread.join().unwrap();
    }
}
