use onlyalpha_broker::{BrokerCommand, Scope};
use onlyalpha_broker_binance::{
    Access, Binding, BoundCredentials,
    component::{SpotBinding, install},
    component_transport::{Addresses, SpotTransport},
    storage,
};
use onlyalpha_wasm_host::{
    Error, ResourceBudget, Result, WasmPluginManager,
    broker_plugin::{
        BrokerAccess, BrokerAuthority, BrokerScope, Configuration, Connection, Currency,
        Environment, ReadRequest, ReadResult, RuntimeKind,
    },
    io::{ExplicitTlsRoots, IoBudget, IoClock, Method, TransportQueue, TransportRequest},
    sha256_hex,
};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use serde_json::json;
use std::{
    cell::Cell,
    env, fs,
    io::{Read, Write},
    net::{SocketAddr, TcpListener},
    path::PathBuf,
    rc::Rc,
    sync::Arc,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use wit_component::ComponentEncoder;

fn artifact(name: &str) -> Vec<u8> {
    let root = PathBuf::from(
        env::var_os("ONLYALPHA_WASM_CORE_DIR").expect("provide built core Wasm directory"),
    );
    let core = fs::read(root.join(name)).unwrap();
    let component = ComponentEncoder::default()
        .module(&core)
        .unwrap()
        .validate(true)
        .encode()
        .unwrap();
    println!(
        "{name} core={} component={}",
        sha256_hex(&core),
        sha256_hex(&component)
    );
    component
}
const VERSION: &str = "key-secret@1";
const CA: &[u8] = include_bytes!("fixtures/spot-test-ca.pem");
const CERT: &[u8] = include_bytes!("fixtures/spot-test-peer.pem");
const KEY: &[u8] = include_bytes!("../../../test-data/private-protocol-tls/server-key.pem");
struct Clock(Instant, std::sync::atomic::AtomicBool);
impl IoClock for Clock {
    fn monotonic_ns(&self) -> u64 {
        self.0.elapsed().as_nanos().try_into().unwrap()
    }
    fn received_at_ns(&self) -> i64 {
        if self.1.load(std::sync::atomic::Ordering::SeqCst) {
            return -1;
        }
        1_000_000_000 + self.monotonic_ns() as i64
    }
    async fn until(&self, deadline: u64) {
        tokio::time::sleep_until((self.0 + Duration::from_nanos(deadline)).into()).await
    }
}
fn scope() -> Scope {
    Scope::decode(&json!({"engine":"engine","runtime":"runtime","gateway":"gateway","account":"account","runtime_kind":"SIM","generation":"a".repeat(64)})).unwrap()
}
fn config(precision: u8) -> Configuration {
    Configuration {
        scope: BrokerScope {
            engine: "engine".into(),
            runtime: "runtime".into(),
            gateway: "gateway".into(),
            account: "account".into(),
            generation: "a".repeat(64),
            runtime_kind: RuntimeKind::Sim,
        },
        environment: Environment::SpotTestnet,
        venue_account: 7,
        currencies: vec![Currency {
            code: "USDT".into(),
            precision,
            kind: "CRYPTO".into(),
        }],
        recv_window_ms: 5000,
        timeout_ms: 10_000,
        max_response_bytes: 4096,
        max_requests: 8,
    }
}
fn limits() -> IoBudget {
    IoBudget {
        timeout_ns: 10_000_000_000,
        requests: 8,
        request_bytes: 8192,
        response_bytes: 4096,
        output_bytes: 65_536,
        streams: 1,
    }
}
fn temp() -> PathBuf {
    let root = env::temp_dir().join(format!(
        "onlyalpha-broker-wasm-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir(&root).unwrap();
    root
}
struct Permission {
    scope: Scope,
    read: Rc<Cell<bool>>,
}
fn denied() -> Error {
    Error::InvalidHostInput("DENIED".into())
}
impl BrokerAuthority for Permission {
    fn with_current<T>(
        &mut self,
        _: &Scope,
        _: &BrokerCommand,
        _: &str,
        _: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        Err(denied())
    }
    fn with_read<T>(
        &mut self,
        scope: &Scope,
        read: &ReadRequest,
        action: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        if self.read.get()
            && &self.scope == scope
            && matches!(
                read,
                ReadRequest::Connect
                    | ReadRequest::Authenticate
                    | ReadRequest::Balances
                    | ReadRequest::Disconnect
                    | ReadRequest::Subscribe
                    | ReadRequest::Poll
            )
        {
            action()
        } else {
            Err(denied())
        }
    }
    fn with_read_transport<T>(
        &mut self,
        scope: &Scope,
        read: &ReadRequest,
        request: &TransportRequest,
        action: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        if let TransportRequest::Open { route, subscribe } = request {
            if matches!(read, ReadRequest::Subscribe)
                && route.host == "ws-api.testnet.binance.vision"
                && route.port == 443
                && route.path == "/ws-api/v3"
                && route.credential.as_deref() == Some(VERSION)
                && serde_json::from_slice::<serde_json::Value>(subscribe).unwrap()
                    == json!({"id":"spot-user-stream","method":"userDataStream.subscribe.signature"})
            {
                return self.with_read(scope, read, action);
            }
            return Err(denied());
        }
        if let TransportRequest::Receive { stream } = request {
            if *stream > 0 && matches!(read, ReadRequest::Subscribe | ReadRequest::Poll) {
                return self.with_read(scope, read, action);
            }
            return Err(denied());
        }
        let TransportRequest::Http(http) = request else {
            return Err(denied());
        };
        let (path, cred) = match read {
            ReadRequest::Connect => ("/api/v3/ping", None),
            ReadRequest::Balances | ReadRequest::Authenticate => ("/api/v3/account", Some(VERSION)),
            _ => return Err(denied()),
        };
        if http.route().host != "testnet.binance.vision"
            || http.route().port != 443
            || http.route().path != path
            || http.route().credential.as_deref() != cred
            || http.method() != Method::Get
            || !http.body().is_empty()
        {
            return Err(denied());
        }
        self.with_read(scope, read, action)
    }
}
fn credentials(sha: &str) -> Arc<BoundCredentials> {
    Arc::new(
        BoundCredentials::new(
            Binding {
                access: Access::ReadOnly,
                artifact_sha256: sha.into(),
                scope: scope(),
                environment: onlyalpha_broker_binance::Environment::SpotTestnet,
                uid: 7,
                key_slot: "key@1".into(),
                secret_slot: "secret@1".into(),
            },
            "offline-test-key".into(),
            "offline-test-secret".into(),
        )
        .unwrap(),
    )
}
fn endpoint(responses: Vec<(&'static str, String)>) -> (SocketAddr, thread::JoinHandle<()>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    let config = Arc::new(
        rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from_pem_slice(CERT).unwrap()],
            PrivateKeyDer::from_pem_slice(KEY).unwrap(),
        )
        .unwrap(),
    );
    (
        addr,
        thread::spawn(move || {
            for (path, body) in responses {
                let (tcp, _) = l.accept().unwrap();
                tcp.set_read_timeout(Some(Duration::from_secs(8))).unwrap();
                tcp.set_write_timeout(Some(Duration::from_secs(8))).unwrap();
                let mut tls = rustls::StreamOwned::new(
                    rustls::ServerConnection::new(config.clone()).unwrap(),
                    tcp,
                );
                let mut raw = vec![];
                while !raw.ends_with(b"\r\n\r\n") {
                    let mut byte = [0u8];
                    tls.read_exact(&mut byte).unwrap();
                    raw.push(byte[0]);
                    assert!(raw.len() < 8192);
                }
                let header = String::from_utf8(raw).unwrap();
                let line = header.lines().next().unwrap();
                if path == "/api/v3/ping" {
                    assert_eq!(line, "GET /api/v3/ping HTTP/1.1");
                    assert!(!header.to_lowercase().contains("x-mbx-apikey"))
                } else {
                    assert!(line.starts_with(
                        "GET /api/v3/account?omitZeroBalances=false&recvWindow=5000&timestamp="
                    ));
                    let query = line
                        .strip_prefix("GET /api/v3/account?")
                        .unwrap()
                        .strip_suffix(" HTTP/1.1")
                        .unwrap();
                    let (public, signature) = query.rsplit_once("&signature=").unwrap();
                    use hmac::{Hmac, KeyInit, Mac};
                    let mut mac =
                        Hmac::<sha2::Sha256>::new_from_slice(b"offline-test-secret").unwrap();
                    mac.update(public.as_bytes());
                    let expected = mac
                        .finalize()
                        .into_bytes()
                        .iter()
                        .map(|b| format!("{b:02x}"))
                        .collect::<String>();
                    assert_eq!(signature, expected);
                    assert!(
                        header
                            .to_lowercase()
                            .contains("x-mbx-apikey: offline-test-key\r\n")
                    );
                }
                write!(tls,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",body.len(),body).unwrap();
                tls.flush().unwrap();
            }
        }),
    )
}
#[test]
fn signed_account_reads_bind_uid_currency_and_durable_observation() {
    let provider = artifact("onlyalpha_broker_binance_component.wasm");
    let verifier = artifact("onlyalpha_broker_binance_verifier.wasm");
    let sha = sha256_hex(&provider);
    let vsha = sha256_hex(&verifier);
    let root = temp();
    let load = |manager: &WasmPluginManager, conf: Configuration, expected: &str| {
        install(
            manager,
            (&provider, &sha),
            (&verifier, expected),
            SpotBinding {
                config: conf,
                access: BrokerAccess::ReadOnly,
                credential_version: VERSION,
            },
            limits(),
            TransportQueue::new(1, 1).unwrap(),
            ResourceBudget::default(),
        )
    };
    let manager = WasmPluginManager::new(ResourceBudget::default()).unwrap();
    assert!(matches!(
        load(&manager, config(8), &"0".repeat(64)),
        Err(Error::Sha256Mismatch { .. })
    ));
    let session = load(&manager, config(8), &vsha).unwrap();
    let keys = credentials(&sha);
    let clock = Arc::new(Clock(Instant::now(), Default::default()));
    let doc = |uid: u64, quantity: &str| {
        json!({"uid":uid,"accountType":"SPOT","canTrade":true,"permissions":["SPOT"],"balances":[{"asset":"USDT","free":quantity,"locked":"1.20"}]}).to_string()
    };
    let good = doc(7, "2.30");
    let (addr, server) = endpoint(vec![
        ("/api/v3/ping", "{}".into()),
        ("/api/v3/account", good.clone()),
        ("/api/v3/account", doc(8, "2.30")),
        ("/api/v3/account", doc(7, "2.000000001")),
    ]);
    let mut driver = SpotTransport::new(
        SpotBinding {
            config: config(8),
            access: BrokerAccess::ReadOnly,
            credential_version: VERSION,
        },
        &sha,
        &ExplicitTlsRoots::new(vec![CA.into()]).unwrap(),
        clock.clone(),
        move |v| {
            if v == VERSION {
                Ok(keys.clone())
            } else {
                Err(denied())
            }
        },
        Addresses {
            rest: Some(addr),
            websocket: None,
        },
    )
    .unwrap();
    let (journal, store) = storage::open(&session, &root, 256, 65_536, 16).unwrap();
    let grant = Rc::new(Cell::new(false));
    let mut gateway = session
        .gateway(
            journal,
            store,
            Permission {
                scope: scope(),
                read: grant.clone(),
            },
            16,
        )
        .unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        assert!(
            gateway
                .read(ReadRequest::Connect, &mut driver, &*clock)
                .await
                .is_err()
        );
        grant.set(true);
        assert!(matches!(
            gateway
                .read(ReadRequest::Connect, &mut driver, &*clock)
                .await
                .unwrap(),
            ReadResult::Connection(Connection::Connected)
        ));
        let ReadResult::Snapshots(rows) = gateway
            .read(ReadRequest::Balances, &mut driver, &*clock)
            .await
            .unwrap()
        else {
            panic!("missing balances")
        };
        assert_eq!(rows.len(), 1);
        assert!(
            gateway
                .read(ReadRequest::Balances, &mut driver, &*clock)
                .await
                .is_err()
        );
        assert!(
            gateway
                .read(ReadRequest::Balances, &mut driver, &*clock)
                .await
                .is_err()
        );
        assert!(matches!(
            gateway
                .read(ReadRequest::Disconnect, &mut driver, &*clock)
                .await
                .unwrap(),
            ReadResult::Connection(Connection::Disconnected)
        ));
    });
    server.join().unwrap();
    let checkpoint = gateway.recovery_checkpoint().unwrap();
    assert_eq!(checkpoint.observation_length, 4);
    drop(gateway);
    drop(manager);
    let manager = WasmPluginManager::new(ResourceBudget::default()).unwrap();
    let session = load(&manager, config(8), &vsha).unwrap();
    let (journal, store) = storage::open(&session, &root, 256, 65_536, 16).unwrap();
    let mut reopened = session
        .gateway(
            journal,
            store,
            Permission {
                scope: scope(),
                read: grant,
            },
            16,
        )
        .unwrap();
    assert_eq!(reopened.recovery_checkpoint().unwrap(), checkpoint);
    drop(reopened);
    let original = root.join("observations").join("00000000000000000002");
    let bytes = fs::read(&original).unwrap();
    assert!(
        bytes
            .windows(good.len())
            .any(|window| window == good.as_bytes())
    );
    fs::write(&original, &bytes[..bytes.len() - 1]).unwrap();
    let manager = WasmPluginManager::new(ResourceBudget::default()).unwrap();
    let session = load(&manager, config(8), &vsha).unwrap();
    assert!(storage::open(&session, &root, 256, 65_536, 16).is_err());
    fs::remove_dir_all(root).unwrap();
}

#[path = "support/peer.rs"]
mod peer;

#[test]
fn subscribed_frame_binds_actual_epoch_and_commits_observed_balances() {
    let provider = artifact("onlyalpha_broker_binance_component.wasm");
    let verifier = artifact("onlyalpha_broker_binance_verifier.wasm");
    let sha = sha256_hex(&provider);
    let manager = WasmPluginManager::new(ResourceBudget::default()).unwrap();
    let session = install(
        &manager,
        (&provider, &sha),
        (&verifier, &sha256_hex(&verifier)),
        SpotBinding {
            config: config(8),
            access: BrokerAccess::ReadOnly,
            credential_version: VERSION,
        },
        limits(),
        TransportQueue::new(1, 1).unwrap(),
        ResourceBudget::default(),
    )
    .unwrap();
    let root = temp();
    let (j, s) = storage::open(&session, &root, 256, 65_536, 16).unwrap();
    let mut gateway = session
        .gateway(
            j,
            s,
            Permission {
                scope: scope(),
                read: Rc::new(Cell::new(true)),
            },
            16,
        )
        .unwrap();
    let clock = Arc::new(Clock(Instant::now(), Default::default()));
    let keys = credentials(&sha);
    let ws = peer::UserStream::new();
    let mut driver = SpotTransport::new(
        SpotBinding {
            config: config(8),
            access: BrokerAccess::ReadOnly,
            credential_version: VERSION,
        },
        &sha,
        &ExplicitTlsRoots::new(vec![CA.into()]).unwrap(),
        clock.clone(),
        move |v| {
            if v == VERSION {
                Ok(keys.clone())
            } else {
                Err(denied())
            }
        },
        Addresses {
            rest: None,
            websocket: Some(ws.addr),
        },
    )
    .unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async{
    let sub=gateway.subscribe(&mut driver,&*clock).await.unwrap();
    assert_eq!(sub.subscription,11);assert_eq!(sub.epoch,sub.evidence.sequence);
    let mut foreign=sub.clone();foreign.epoch+=1;assert!(gateway.poll_subscription(&foreign,&mut driver,&*clock).await.is_err());
    ws.frames.send(Some(json!({"subscriptionId":11,"event":{"e":"outboundAccountPosition","E":900,"B":[{"a":"USDT","f":"8.00","l":"2.00"}]}}))).unwrap();
    assert_eq!(gateway.poll_subscription(&sub,&mut driver,&*clock).await.unwrap(),1);
    let facts=gateway.pending_facts().unwrap();assert_eq!(facts.len(),1);assert_eq!(facts[0].record()["kind"],"BALANCES");
    ws.frames.send(Some(json!({"subscriptionId":12,"event":{"e":"outboundAccountPosition","E":901,"B":[]}}))).unwrap();
    assert!(gateway.poll_subscription(&sub,&mut driver,&*clock).await.is_err());assert_eq!(gateway.pending_facts().unwrap().len(),1);
 });
    ws.finish();
    drop(gateway);
    fs::remove_dir_all(root).unwrap();
}
#[path = "support/live.rs"]
mod live;
#[path = "support/runtime_owner.rs"]
mod runtime_owner;
#[path = "support/spot_testnet.rs"]
mod spot_testnet;
#[path = "support/verifier.rs"]
mod verifier;
