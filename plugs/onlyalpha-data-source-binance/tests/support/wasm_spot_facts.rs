use super::*;
use onlyalpha_data_source_binance::component_installation::{
    FileHistoryRecorder, PublicHttpDriver, PublicTransport, TransportClock,
};
use onlyalpha_wasm_host::io::ExplicitTlsRoots;
use onlyalpha_wasm_host::{
    io::{Route, RouteProtocol, RouteUse, TransportDriver, TransportRequest, TransportResponse},
    source_plugin::SourceOutput,
};
use serde_json::json;
use std::{future::Future, net::TcpListener, pin::Pin};
use tokio_tungstenite::tungstenite::{Message, accept};

const SYMBOL: &str = "币安人生USDT";
const SUB: &str = r#"{"method":"SUBSCRIBE","params":["币安人生usdt@referencePrice"],"id":1}"#;
#[derive(Clone, Copy, PartialEq)]
enum Case {
    Valid,
    Binary,
    WrongSymbol,
    WriteFailure,
    TextClockFailure,
    BinaryClockFailure,
    Cancel,
    Timeout,
}

struct Wire {
    inner: PublicTransport,
    case: Case,
}
impl TransportDriver for Wire {
    type Response = Pin<Box<dyn Future<Output = TransportResponse> + Send>>;
    fn start_read(
        &mut self,
        r: &TransportRequest,
        deadline: u64,
        limit: usize,
    ) -> onlyalpha_wasm_host::Result<Self::Response> {
        let response = self.inner.start_read(r, deadline, limit)?;
        let case = self.case;
        Ok(Box::pin(async move {
            match response.await {
                TransportResponse::Message(mut m)
                    if matches!(case, Case::TextClockFailure | Case::BinaryClockFailure) =>
                {
                    m.received_at_ns = -1;
                    TransportResponse::Message(m)
                }
                o => o,
            }
        }))
    }
    fn release_stream(&mut self, h: u64) {
        self.inner.release_stream(h)
    }
}

#[tokio::test]
async fn unicode_reference_stream_retains_null_and_stops_on_lost_evidence_or_cancelled_reads() {
    let dir = env::var_os("ONLYALPHA_WASM_CORE_DIR").unwrap();
    let files =
        ["component", "lookup_verifier", "reference_verifier"].map(|n| bytes(Path::new(&dir), n));
    let hashes = files.each_ref().map(|f| original_sha256(f));
    let artifact = |i: usize| Artifact {
        bytes: &files[i],
        sha256: &hashes[i],
    };
    for case in [
        Case::Valid,
        Case::Binary,
        Case::WrongSymbol,
        Case::WriteFailure,
        Case::TextClockFailure,
        Case::BinaryClockFailure,
        Case::Cancel,
        Case::Timeout,
    ] {
        let manager = WasmPluginManager::new(ResourceBudget::default()).unwrap();
        let ws = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = ws.local_addr().unwrap();
        let mut installation = spot_installation(&hashes[0]);
        let routes = Routes::new([Route {
            key: "reference-stream".into(),
            host: "stream.testnet.binance.vision".into(),
            port: 443,
            path: "/ws".into(),
            purpose: RouteUse::SourceRead,
            protocol: RouteProtocol::Wss {
                subscribe: SUB.as_bytes().into(),
                control: None,
            },
            credential: None,
            authentication: Default::default(),
        }])
        .unwrap();
        installation.routes = routes.clone();
        installation.io_budget.streams = 1;
        installation.io_budget.requests = 8;
        if case == Case::Timeout {
            installation.io_budget.timeout_ns = 250_000_000;
        }
        let Configuration::Spot(c) = &installation.configuration else {
            panic!()
        };
        let clock = TransportClock::default();
        let trust =
            ExplicitTlsRoots::new(vec![include_bytes!("../fixtures/probe-ca.pem").to_vec()])
                .unwrap();
        let http = PublicHttpDriver::spot(c, &trust, clock, None).unwrap();
        let mut wire = Wire {
            inner: PublicTransport::with_address(http, c, &trust, Some(addr)).unwrap(),
            case,
        };
        let mut asset = super::installation::usdm_instrument();
        asset.raw_symbol = SYMBOL.into();
        asset.id = format!("{SYMBOL}.BINANCE");
        asset.instrument_type = "CRYPTO_SPOT".into();
        asset.market_type = "CASH".into();
        let request = OperationRequest::SpotFacts((asset, SpotFactFamily::ReferencePrices));
        let root = env::temp_dir().join(format!(
            "onlyalpha-spot-facts-{}-{}",
            std::process::id(),
            addr.port()
        ));
        let mut recorder = FileHistoryRecorder::open(
            &root,
            "reference",
            &hashes[0],
            installation.profile.identity.clone(),
            request.clone(),
            routes,
            1048576,
            8,
        )
        .unwrap();
        if case == Case::WriteFailure {
            fs::create_dir(root.join("reference/.pending")).unwrap();
        }
        let mut session = install(
            &manager,
            artifact(0),
            artifact(1),
            artifact(2),
            installation,
            None,
        )
        .unwrap();
        let (opened, ready) = tokio::sync::oneshot::channel();
        let peer = std::thread::spawn(move || {
            let mut s = accept(super::probe::tls(&ws)).unwrap();
            assert_eq!(s.read().unwrap().to_text().unwrap(), SUB);
            let _ = opened.send(());
            if matches!(case, Case::Cancel | Case::Timeout) {
                assert!(s.read().is_err());
                return;
            }
            let event = json!({"e":"referencePrice","s":if case==Case::WrongSymbol{"ETHUSDT"}else{SYMBOL},"t":1000,"r":null});
            let m = if matches!(case, Case::Binary | Case::BinaryClockFailure) {
                Message::Binary(vec![0, 255].into())
            } else {
                Message::Text(event.to_string().into())
            };
            s.send(m).unwrap();
        });
        let mut op = session
            .start(request, &mut wire, &clock, Some(&mut recorder))
            .unwrap();
        if case == Case::Cancel {
            let pending = op.next();
            tokio::pin!(pending);
            tokio::select! { _=ready=>{}, _=&mut pending=>panic!("unexpected response") }
        } else {
            let out = op.next().await;
            if case == Case::Valid {
                let SourceOutput::Facts(facts) = out.unwrap() else {
                    panic!("missing facts")
                };
                assert!(
                    matches!(&facts[..],[Fact::ReferenceTick(t)] if t.instrument==format!("{SYMBOL}.BINANCE")&&t.price.is_none())
                );
            } else {
                assert!(out.is_err());
            }
        }
        if case != Case::Valid {
            assert!(op.next().await.is_err());
        }
        drop(op);
        drop(wire);
        peer.join().unwrap();
        drop(recorder);
        let observations = fs::read_dir(root.join("reference"))
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
            .count();
        assert_eq!(
            observations,
            usize::from(matches!(
                case,
                Case::Valid | Case::Binary | Case::WrongSymbol
            ))
        );
        fs::remove_dir_all(root).unwrap();
    }
}
