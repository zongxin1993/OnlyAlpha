use super::*;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use serde_json::json;
use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    thread,
};
use tokio_tungstenite::tungstenite::{Message, accept};
// 固定公开 loopback 测试向量，服务端私钥只对应这张链尾证书。
const CA: &[u8] = include_bytes!("../../../../test-data/private-protocol-tls/ca.pem");
const CERT: &[u8] = include_bytes!("../../../../test-data/private-protocol-tls/server.pem");
const KEY: &[u8] = include_bytes!("../../../../test-data/private-protocol-tls/server-key.pem");
fn io(address: &str) -> LoopbackClient {
    LoopbackClient::new(
        Credentials::new("api-key-value".into(), "secret-value".into()).unwrap(),
        &ExplicitTlsRoots::new(vec![CA.into()]).unwrap(),
        address,
    )
    .unwrap()
}
fn listener() -> (TcpListener, String) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap().to_string();
    (l, addr)
}
fn tls(l: TcpListener) -> rustls::StreamOwned<rustls::ServerConnection, TcpStream> {
    let (tcp, _) = l.accept().unwrap();
    tcp.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    tcp.set_write_timeout(Some(Duration::from_secs(5))).unwrap();
    let conf = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from_pem_slice(CERT).unwrap()],
            PrivateKeyDer::from_pem_slice(KEY).unwrap(),
        )
        .unwrap();
    rustls::StreamOwned::new(rustls::ServerConnection::new(Arc::new(conf)).unwrap(), tcp)
}
#[test]
fn invalid_explicit_roots_are_rejected_before_transport() {
    assert!(ExplicitTlsRoots::new(vec![]).is_err());
    let invalid = ExplicitTlsRoots::new(vec![b"not a certificate".to_vec()]).unwrap();
    assert!(matches!(resolved_clients(&invalid, &[]), Err(e) if e == err("BINANCE_TLS_ROOT")));
}
#[test]
fn https_uses_explicit_trust_and_signs_the_exact_transmitted_query() {
    let (l, addr) = listener();
    let server = thread::spawn(move || {
        let mut s = tls(l);
        let mut bytes = Vec::new();
        let mut one = [0u8; 1];
        while !bytes.ends_with(b"\r\n\r\n") {
            s.read_exact(&mut one).unwrap();
            bytes.push(one[0]);
            assert!(bytes.len() < 16384);
        }
        let header = String::from_utf8(bytes).unwrap();
        assert!(header.starts_with("GET /api/v3/order?recvWindow=5000&symbol=BTCUSDT&timestamp=1000&signature=3669540deb37f37c237d516b9124b86e2220f007228afb67198cf7b629c4766c HTTP/1.1\r\n"));
        assert!(
            header
                .to_ascii_lowercase()
                .contains("x-mbx-apikey: api-key-value")
        );
        s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}").unwrap();
        s.flush().unwrap();
    });
    let io = io(&addr);
    let r = io
        .request(
            "/api/v3/order",
            &BTreeMap::from([("symbol".into(), "BTCUSDT".into())]),
            &Budget::new(5000, 1),
        )
        .unwrap();
    assert_eq!(r, b"{}");
    server.join().unwrap();
}
#[test]
fn wss_signed_subscription_and_frame_limit_survive_real_tls_handshake() {
    let (l, addr) = listener();
    let server = thread::spawn(move || {
        let mut ws = accept(tls(l)).unwrap();
        let raw = ws.read().unwrap();
        let request: Value = serde_json::from_str(raw.to_text().unwrap()).unwrap();
        assert_eq!(request["method"], "userDataStream.subscribe.signature");
        assert_eq!(request["params"]["timestamp"], 1000);
        ws.send(Message::Text(
            json!({"id":"one","status":200,"result":{"subscriptionId":3}})
                .to_string()
                .into(),
        ))
        .unwrap();
        ws.send(Message::Text("stream-observation".into())).unwrap();
        ws.send(Message::Text("x".repeat(8192).into())).unwrap();
    });
    let io = io(&addr);
    let reply = io.subscribe("one", &Budget::new(5000, 1)).unwrap();
    assert_eq!(wire_json(&reply).unwrap()["result"]["subscriptionId"], 3);
    io.blocked_until
        .set(Some(Instant::now() + Duration::from_secs(60)));
    assert_eq!(
        io.next(&Budget::new(5000, 1)).unwrap(),
        b"stream-observation"
    );
    assert!(io.next(&Budget::new(5000, 1)).is_err());
    assert!(io.socket.borrow().is_none());
    server.join().unwrap();
}
#[test]
fn blocked_receive_drops_its_socket_and_explicit_close_ends_the_new_subscription() {
    use std::io::ErrorKind;
    use tokio_tungstenite::tungstenite::{Error as WsError, error::ProtocolError};

    let (listener, addr) = listener();
    let server = thread::spawn(move || {
        for (id, session) in [("first", 1), ("second", 2)] {
            let mut ws = accept(tls(listener.try_clone().unwrap())).unwrap();
            let frame = ws.read().unwrap();
            let subscribe = wire_json(frame.to_text().unwrap().as_bytes()).unwrap();
            assert_eq!(subscribe["id"], id);
            assert_eq!(subscribe["method"], "userDataStream.subscribe.signature");
            ws.send(Message::Text(
                json!({"id":id,"status":200,"result":{"subscriptionId":session}})
                    .to_string()
                    .into(),
            ))
            .unwrap();
            match ws.read() {
                Ok(Message::Close(_))
                | Err(
                    WsError::ConnectionClosed
                    | WsError::Protocol(ProtocolError::ResetWithoutClosingHandshake),
                ) => {}
                Err(WsError::Io(e))
                    if matches!(
                        e.kind(),
                        ErrorKind::UnexpectedEof
                            | ErrorKind::ConnectionReset
                            | ErrorKind::ConnectionAborted
                    ) => {}
                result => panic!("private peer did not observe closure: {result:?}"),
            }
        }
    });
    let io = io(&addr);
    for (id, session) in [("first", 1), ("second", 2)] {
        let reply = io.subscribe(id, &Budget::new(5000, 1)).unwrap();
        assert_eq!(
            crate::subscription_id(id, &wire_json(&reply).unwrap()).unwrap(),
            session
        );
        if id == "first" {
            assert_eq!(
                io.next(&Budget::new(250, 1)).unwrap_err(),
                err("BINANCE_DEADLINE")
            );
        } else {
            io.close();
        }
        assert!(io.socket.borrow().is_none());
        assert_eq!(
            io.next(&Budget::new(5000, 1)).unwrap_err(),
            err("BINANCE_WS_DISCONNECTED")
        );
    }
    server.join().unwrap();
}
