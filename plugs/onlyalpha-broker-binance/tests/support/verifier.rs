use super::artifact;
use wasmtime::{
    Engine, Store,
    component::{Component, Linker},
};
wasmtime::component::bindgen!({path:"../../contracts/wasm/v3",world:"broker-verifier"});
use exports::onlyalpha::provider::broker_verification::*;

fn scope() -> Scope {
    Scope {
        engine: "engine".into(),
        runtime: "runtime".into(),
        gateway: "gateway".into(),
        account: "account".into(),
        generation: "a".repeat(64),
        runtime_kind: RuntimeKind::Live,
    }
}
fn expected() -> TradeSemantics {
    let original = Command {
        scope: scope(),
        id: "submit-1".into(),
        order: "order".into(),
        client: "client/1".into(),
        body: CommandBody::Submit(OrderRequest {
            id: "request-1".into(),
            instrument: "BTCUSDT.BINANCE".into(),
            side: OrderSide::Buy,
            order_type: "LIMIT".into(),
            quantity: ("4".into(), 0),
            time_in_force: "GTC".into(),
            account: "account".into(),
            offset: "NONE".into(),
            price: Some(("10.00".into(), 2)),
            stop_price: None,
            expire_ns: None,
            tags: vec![],
            metadata: vec![],
            intent: ExecutionIntent {
                side: OrderSide::Buy,
                effect: "OPEN".into(),
                position_side: "LONG".into(),
                position_mode: "NETTING".into(),
                close_scope: "ANY".into(),
                exposure_constraint: "NONE".into(),
            },
        }),
    };
    TradeSemantics {
        original,
        target: None,
        venue_order: None,
        venue_account: 7,
        environment: Environment::SpotTestnet,
    }
}
#[test]
fn pinned_verifier_checks_every_effective_spot_order_field_and_frozen_uid() {
    let bytes = artifact("onlyalpha_broker_binance_verifier.wasm");
    let engine = Engine::default();
    let compiled = Component::new(&engine, bytes).unwrap();
    let mut store = Store::new(&engine, ());
    let linker = Linker::new(&engine);
    let instance = BrokerVerifier::instantiate(&mut store, &compiled, &linker).unwrap();
    let api = instance.onlyalpha_provider_broker_verification();
    let wire=WireRequest{method:Method::Post,route:"spot-submit".into(),host:"testnet.binance.vision".into(),port:443,path:"/api/v3/order".into(),
        query:"newClientOrderId=client%2F1&newOrderRespType=ACK&price=10.00&quantity=4&side=BUY&symbol=BTCUSDT&timeInForce=GTC&type=LIMIT".into(),body:vec![]};
    let exp = expected();
    assert!(
        api.call_check_request(&mut store, &wire, &exp)
            .unwrap()
            .is_some()
    );
    for (before, after) in [
        ("client%2F1", "client%2F2"),
        ("ACK", "FULL"),
        ("10.00", "11.00"),
        ("quantity=4", "quantity=5"),
        ("BUY", "SELL"),
        ("BTCUSDT", "ETHUSDT"),
        ("GTC", "IOC"),
        ("LIMIT", "MARKET"),
        ("quantity=4", "quantity=4&quantity=4"),
        ("quantity=4", "quantity=4&icebergQty=1"),
    ] {
        let mut wrong = wire.clone();
        wrong.query = wrong.query.replace(before, after);
        assert!(
            api.call_check_request(&mut store, &wrong, &exp)
                .unwrap()
                .is_none(),
            "{after}"
        );
    }
    let mut wrong = exp.clone();
    wrong.original.scope.account = "different-account".into();
    assert!(
        api.call_check_request(&mut store, &wire, &wrong)
            .unwrap()
            .is_none()
    );
    let mut req = wire;
    req.method = Method::Get;
    req.route = "spot-account".into();
    req.path = "/api/v3/account".into();
    req.query = "omitZeroBalances=false".into();
    let response=Response{status:200,received_at_ns:1_000_000_000,retry_after_ms:None,bytes:br#"{"uid":7,"accountType":"SPOT","canTrade":true,"balances":[{"asset":"USDT","free":"1.23","locked":"0"}]}"#.to_vec()};
    let evidence = vec![RecordedHttp {
        request: req,
        response,
        receipt: Receipt {
            sequence: 1,
            sha256: "b".repeat(64),
        },
    }];
    let ctx = ReadContext {
        journal: JournalPrefix {
            length: 0,
            sha256: "0".repeat(64),
        },
        commands: vec![],
        stream: None,
    };
    let mut config = Configuration {
        scope: scope(),
        environment: Environment::SpotTestnet,
        venue_account: 7,
        currencies: vec![Currency {
            code: "USDT".into(),
            precision: 2,
            kind: "CRYPTO".into(),
        }],
        recv_window_ms: 5000,
        timeout_ms: 1000,
        max_response_bytes: 4096,
        max_requests: 1,
    };
    assert!(
        api.call_check_read(
            &mut store,
            &scope(),
            &ReadRequest::Balances,
            &evidence,
            &config,
            &ctx
        )
        .unwrap()
        .is_some()
    );
    config.venue_account = 8;
    assert!(
        api.call_check_read(
            &mut store,
            &scope(),
            &ReadRequest::Balances,
            &evidence,
            &config,
            &ctx
        )
        .unwrap()
        .is_none()
    );
    config.venue_account = 7;
    config.currencies[0].precision = 1;
    assert!(
        api.call_check_read(
            &mut store,
            &scope(),
            &ReadRequest::Balances,
            &evidence,
            &config,
            &ctx
        )
        .unwrap()
        .is_none()
    );
}

#[path = "verifier_recovery.rs"]
mod recovery;
