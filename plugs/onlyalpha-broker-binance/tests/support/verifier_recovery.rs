use super::*;
use serde_json::{Value, json};

fn response(status: u16, body: &Value) -> Response {
    Response {
        status,
        received_at_ns: 3_000_000_000,
        retry_after_ms: None,
        bytes: serde_json::to_vec(body).unwrap(),
    }
}
fn request(method: Method, route: &str, path: &str, query: &str) -> WireRequest {
    WireRequest {
        method,
        route: route.into(),
        host: "testnet.binance.vision".into(),
        port: 443,
        path: path.into(),
        query: query.into(),
        body: vec![],
    }
}
fn verifier() -> (Store<()>, BrokerVerifier) {
    let engine = Engine::default();
    let compiled =
        Component::new(&engine, artifact("onlyalpha_broker_binance_verifier.wasm")).unwrap();
    let mut store = Store::new(&engine, ());
    let linker = Linker::new(&engine);
    let instance = BrokerVerifier::instantiate(&mut store, &compiled, &linker).unwrap();
    (store, instance)
}
fn configuration() -> Configuration {
    Configuration {
        scope: scope(),
        environment: Environment::SpotTestnet,
        venue_account: 7,
        currencies: vec![Currency {
            code: "USDT".into(),
            precision: 8,
            kind: "CRYPTO".into(),
        }],
        recv_window_ms: 5000,
        timeout_ms: 1000,
        max_response_bytes: 16384,
        max_requests: 8,
    }
}
#[test]
fn cancel_wire_and_ack_require_the_original_client_order_and_venue() {
    let (mut store, instance) = verifier();
    let api = instance.onlyalpha_provider_broker_verification();
    let mut exp = expected();
    exp.target = Some(exp.original.clone());
    exp.original.id = "cancel-1".into();
    exp.original.body = CommandBody::Cancel(CancelRequest {
        id: "c1".into(),
        order: "order".into(),
        reason: "cancel".into(),
        metadata: vec![],
    });
    exp.venue_order = Some("BINANCE:BTCUSDT:17".into());
    const CANCEL: &str = "oc_45b92ab246f1b3e79e76bb9ef56b8dda";
    let wire = request(
        Method::Delete,
        "spot-cancel",
        "/api/v3/order",
        &format!(
            "orderId=17&symbol=BTCUSDT&origClientOrderId=client%2F1&newClientOrderId={CANCEL}"
        ),
    );
    assert!(
        api.call_check_request(&mut store, &wire, &exp)
            .unwrap()
            .is_some()
    );
    for (from, to) in [
        ("orderId=17", "orderId=18"),
        ("BTCUSDT", "ETHUSDT"),
        ("client%2F1", "client%2F2"),
        (CANCEL, "other-cancel"),
    ] {
        let mut wrong = wire.clone();
        wrong.query = wire.query.replace(from, to);
        assert!(
            api.call_check_request(&mut store, &wrong, &exp)
                .unwrap()
                .is_none()
        );
    }
    let mut wrong = exp.clone();
    wrong.target.as_mut().unwrap().order = "other".into();
    assert!(
        api.call_check_request(&mut store, &wire, &wrong)
            .unwrap()
            .is_none()
    );
    let ack = json!({"orderId":17,"symbol":"BTCUSDT","clientOrderId":CANCEL,"origClientOrderId":"client/1","status":"CANCELED"});
    let proof = |store: &mut Store<()>, status, body: &Value| {
        api.call_check_response(store, &wire, &exp, &response(status, body))
            .unwrap()
    };
    assert!(matches!(
        proof(&mut store, 200, &ack),
        Some(ResponseProof::Received)
    ));
    for (field, bad) in [
        ("orderId", json!(18)),
        ("symbol", json!("ETHUSDT")),
        ("clientOrderId", json!("other")),
        ("origClientOrderId", json!("client/2")),
        ("status", json!("NEW")),
    ] {
        let mut invalid = ack.clone();
        invalid[field] = bad;
        assert!(proof(&mut store, 200, &invalid).is_none(), "{field}");
    }
    assert!(proof(&mut store, 503, &json!({"code":-1102})).is_none());
    assert!(matches!(
        proof(&mut store, 400, &json!({"code":-1102})),
        Some(ResponseProof::Rejected)
    ));
}

#[test]
fn two_original_trades_and_fees_require_stable_order_terms_and_the_same_prefix() {
    let (mut store, instance) = verifier();
    let api = instance.onlyalpha_provider_broker_verification();
    let command = expected().original;
    let config = configuration();
    let prefix = JournalPrefix {
        length: 2,
        sha256: "a".repeat(64),
    };
    let ctx = DiscoveryContext {
        journal: prefix.clone(),
        target: None,
        venue_order: None,
        prior: vec![],
    };
    let order = json!({"symbol":"BTCUSDT","orderId":17,"clientOrderId":"client/1","side":"BUY","type":"LIMIT","price":"10.00","timeInForce":"GTC","origQty":"4","executedQty":"4","status":"FILLED","updateTime":2000});
    let fill = |id, quantity, fee| json!({"symbol":"BTCUSDT","orderId":17,"id":id,"time":1500,"qty":quantity,"price":"10.00","isMaker":true,"isBuyer":true,"commission":fee,"commissionAsset":"USDT"});
    let trades = json!([fill(7, "1", "0.001"), fill(8, "3", "0.002")]);
    let rows = |first: &Value, trades: &Value, last: &Value| {
        let account = json!({"uid":7,"accountType":"SPOT","canTrade":true,"balances":[]});
        let query = "symbol=BTCUSDT&origClientOrderId=client%2F1";
        [
            (
                "recovery-account",
                "/api/v3/account",
                "omitZeroBalances=false",
                &account,
            ),
            ("recovery-order", "/api/v3/order", query, first),
            (
                "recovery-trades",
                "/api/v3/myTrades",
                "symbol=BTCUSDT&orderId=17&fromId=0&limit=1000",
                trades,
            ),
            ("recovery-order", "/api/v3/order", query, last),
        ]
        .into_iter()
        .enumerate()
        .map(|(i, (r, p, q, b))| RecordedHttp {
            request: request(Method::Get, r, p, q),
            response: response(200, b),
            receipt: Receipt {
                sequence: i as u64 + 1,
                sha256: format!("{:064x}", i + 1),
            },
        })
        .collect::<Vec<_>>()
    };
    let check = |store: &mut Store<()>, rows: &[RecordedHttp], context: &DiscoveryContext| {
        api.call_check_discovery(store, &command, &prefix, rows, &config, context)
            .unwrap()
    };
    let valid = rows(&order, &trades, &order);
    let result = check(&mut store, &valid, &ctx).unwrap();
    assert!(matches!(result.presence, Presence::Present(_)));
    let fills: Vec<_> = result
        .facts
        .iter()
        .filter_map(|f| match &f.body {
            FactBody::Trade(fill) => Some(fill),
            _ => None,
        })
        .collect();
    assert_eq!(fills.len(), 2);
    for (fill, quantity) in fills.iter().zip(["1", "3"]) {
        assert_eq!(fill.quantity.0, quantity);
        assert_eq!(fill.venue_order.as_deref(), Some("BINANCE:BTCUSDT:17"));
    }
    let read_context = ReadContext {
        journal: prefix.clone(),
        commands: vec![JournalCommand {
            original: command.clone(),
            venue_order: None,
            dispatched_sequence: Some(2),
        }],
        stream: None,
    };
    let read_rows = |rows: &[RecordedHttp]| {
        let mut http = rows[..3].to_vec();
        for r in &mut http {
            r.request.route = r.request.route.replace("recovery-", "spot-");
        }
        http
    };
    let fee_request = ReadRequest::FeeEvidence("order".into());
    let fees = api
        .call_check_read(
            &mut store,
            &scope(),
            &fee_request,
            &read_rows(&valid),
            &config,
            &read_context,
        )
        .unwrap()
        .unwrap();
    let ReadResult::Fees(fees) = fees.value else {
        panic!("expected exact fee evidence")
    };
    assert_eq!(fees.len(), 2);
    for (fee, (id, total)) in fees.iter().zip([
        ("BINANCE:BTCUSDT:7", "0.001"),
        ("BINANCE:BTCUSDT:8", "0.002"),
    ]) {
        assert_eq!(fee.venue_trade, id);
        assert_eq!(
            fee.total_commission
                .value
                .parse::<onlyalpha_domain::numeric::OnlyDecimal>()
                .unwrap(),
            total.parse().unwrap()
        );
        assert_eq!(fee.total_commission.currency.code, "USDT");
    }
    for (field, value) in [
        ("orderId", json!(18)),
        ("commissionAsset", json!("MISSING")),
        ("commission", json!("invalid")),
    ] {
        let mut bad = trades.clone();
        bad[1][field] = value;
        assert!(
            api.call_check_read(
                &mut store,
                &scope(),
                &fee_request,
                &read_rows(&rows(&order, &bad, &order)),
                &config,
                &read_context
            )
            .unwrap()
            .is_none(),
            "{field}"
        );
    }
    let mut known_discovery = ctx.clone();
    known_discovery.venue_order = Some("BINANCE:BTCUSDT:17".into());
    let mut precise = valid.clone();
    for i in [1, 3] {
        precise[i].request.query = "symbol=BTCUSDT&orderId=17".into();
    }
    assert!(check(&mut store, &precise, &known_discovery).is_some());
    assert!(check(&mut store, &valid, &known_discovery).is_none());
    let mut wrong_order = order.clone();
    wrong_order["orderId"] = json!(18);
    precise[1].response = response(200, &wrong_order);
    assert!(check(&mut store, &precise, &known_discovery).is_none());
    let mut bound = read_context.clone();
    bound.commands[0].venue_order = Some("BINANCE:BTCUSDT:17".into());
    let mut numbered = read_rows(&valid);
    numbered[1].request.query = "symbol=BTCUSDT&orderId=17".into();
    for req in [
        ReadRequest::Orders(false),
        ReadRequest::Trades(None),
        fee_request.clone(),
    ] {
        let n = if matches!(req, ReadRequest::Orders(_)) {
            2
        } else {
            3
        };
        assert!(
            api.call_check_read(&mut store, &scope(), &req, &numbered[..n], &config, &bound)
                .unwrap()
                .is_some()
        );
        assert!(
            api.call_check_read(
                &mut store,
                &scope(),
                &req,
                &read_rows(&valid)[..n],
                &config,
                &bound
            )
            .unwrap()
            .is_none()
        );
        let mut wrong = numbered.clone();
        let mut other_order = order.clone();
        other_order["orderId"] = json!(18);
        wrong[1].response = response(200, &other_order);
        assert!(
            api.call_check_read(&mut store, &scope(), &req, &wrong[..n], &config, &bound)
                .unwrap()
                .is_none()
        );
    }
    let mut mixed = bound.clone();
    let mut unissued = mixed.commands[0].clone();
    unissued.original.order = "unissued".into();
    unissued.original.id = "unissued-submit".into();
    unissued.original.client = "unissued-client".into();
    unissued.dispatched_sequence = None;
    unissued.venue_order = None;
    mixed.commands.push(unissued);
    for req in [
        ReadRequest::Orders(false),
        ReadRequest::Trades(None),
        ReadRequest::FeeEvidence("unissued".into()),
    ] {
        let n = if matches!(req, ReadRequest::Orders(_)) {
            2
        } else {
            3
        };
        assert!(
            api.call_check_read(&mut store, &scope(), &req, &numbered[..n], &config, &mixed)
                .unwrap()
                .is_none()
        );
    }
    assert!(
        api.call_check_read(
            &mut store,
            &scope(),
            &fee_request,
            &numbered,
            &config,
            &mixed
        )
        .unwrap()
        .is_some()
    );
    let mut wrong = ctx.clone();
    wrong.journal.length = 1;
    assert!(check(&mut store, &valid, &wrong).is_none());
    for (field, value) in [
        ("price", json!("11")),
        ("timeInForce", json!("IOC")),
        ("origQty", json!("5")),
        ("side", json!("SELL")),
        ("clientOrderId", json!("wrong")),
    ] {
        let mut other = order.clone();
        other[field] = value;
        assert!(
            check(&mut store, &rows(&other, &trades, &other), &ctx).is_none(),
            "{field}"
        );
    }
    let mut changed = order.clone();
    changed["updateTime"] = json!(2001);
    assert!(check(&mut store, &rows(&order, &trades, &changed), &ctx).is_none());
    for (field, value) in [
        ("symbol", json!("ETHUSDT")),
        ("orderId", json!(18)),
        ("qty", json!("2")),
        ("id", json!(7)),
    ] {
        let mut bad = trades.clone();
        bad[1][field] = value;
        assert!(
            check(&mut store, &rows(&order, &bad, &order), &ctx).is_none(),
            "{field}"
        );
    }
    let mut absent = valid[..2].to_vec();
    absent[1].response = response(400, &json!({"code":-2013}));
    let missing = check(&mut store, &absent, &ctx).unwrap();
    assert!(matches!(missing.presence, Presence::Inconclusive));
    assert!(missing.facts.is_empty());
}

#[test]
fn execution_report_requires_a_preceding_dispatch_exact_limit_terms_and_subscription() {
    let (mut store, instance) = verifier();
    let api = instance.onlyalpha_provider_broker_verification();
    let config = configuration();
    let trade = json!({"subscriptionId":1,"event":{"e":"executionReport","E":1000,"s":"BTCUSDT","S":"BUY","o":"LIMIT","f":"GTC","p":"10.00","q":"4","c":"client/1","i":17,"x":"TRADE","X":"PARTIALLY_FILLED","t":7,"T":1000,"l":"1","L":"10","m":true}});
    let frame = RecordedFrame {
        subscription: ActiveSubscription {
            request: "spot-user-stream".into(),
            subscription: 1,
            epoch: 1,
            evidence: Receipt {
                sequence: 1,
                sha256: "a".repeat(64),
            },
        },
        journal: JournalPrefix {
            length: 2,
            sha256: "b".repeat(64),
        },
        receipt: Receipt {
            sequence: 2,
            sha256: "c".repeat(64),
        },
        frame: StreamFrame {
            kind: FrameKind::Text,
            received_at_ns: 1_000_000_000,
            bytes: serde_json::to_vec(&trade).unwrap(),
        },
        commands: vec![JournalCommand {
            original: expected().original,
            venue_order: None,
            dispatched_sequence: Some(2),
        }],
    };
    let check = |store: &mut Store<()>, f: &RecordedFrame| {
        api.call_check_ingress(store, &scope(), std::slice::from_ref(f), &config)
            .unwrap()
    };
    let evidence = check(&mut store, &frame).unwrap();
    assert_eq!(evidence.facts.len(), 1);
    let FactBody::Trade(fill) = &evidence.facts[0].body else {
        panic!("expected venue fill")
    };
    assert_eq!(fill.venue_trade.as_deref(), Some("BINANCE:BTCUSDT:7"));
    let mut wrong_number = frame.clone();
    wrong_number.commands[0].venue_order = Some("BINANCE:BTCUSDT:18".into());
    assert!(check(&mut store, &wrong_number).is_none());
    for marker in [None, Some(3)] {
        let mut wrong = frame.clone();
        wrong.commands[0].dispatched_sequence = marker;
        assert!(check(&mut store, &wrong).is_none());
    }
    for (key, value) in [
        ("p", json!("11")),
        ("f", json!("IOC")),
        ("c", json!("other")),
        ("s", json!("ETHUSDT")),
        ("q", json!("5")),
        ("S", json!("SELL")),
    ] {
        let mut other = trade.clone();
        other["event"][key] = value;
        let mut wrong = frame.clone();
        wrong.frame.bytes = serde_json::to_vec(&other).unwrap();
        assert!(check(&mut store, &wrong).is_none(), "{key}");
    }
    for change in [0, 1, 2] {
        let mut wrong = frame.clone();
        match change {
            0 => wrong.subscription.subscription = 2,
            1 => wrong.subscription.epoch = 3,
            _ => wrong.frame.kind = FrameKind::Binary,
        }
        assert!(check(&mut store, &wrong).is_none());
    }
}
#[test]
fn only_exact_terminated_subscription_can_replay_without_economic_facts() {
    let (mut store, instance) = verifier();
    let api = instance.onlyalpha_provider_broker_verification();
    let cfg = configuration();
    let prefix = JournalPrefix {
        length: 2,
        sha256: "a".repeat(64),
    };
    let prev = Receipt {
        sequence: 1,
        sha256: "b".repeat(64),
    };
    let receipt = Receipt {
        sequence: 2,
        sha256: "c".repeat(64),
    };
    for (subscription, time, kind, actual_epoch, valid) in [
        (1, json!(5000), "eventStreamTerminated", 1, true),
        (2, json!(5000), "eventStreamTerminated", 1, false),
        (1, Value::Null, "eventStreamTerminated", 1, false),
        (1, json!(5000), "foreignEvent", 1, false),
        (1, json!(5000), "eventStreamTerminated", 2, false),
    ] {
        let bytes =
            serde_json::to_vec(&json!({"subscriptionId":subscription,"event":{"e":kind,"E":time}}))
                .unwrap();
        let batch = ReplayBatch {
            frozen: Checkpoint {
                binding: "d".repeat(64),
                journal_length: 2,
                journal_sha256: prefix.sha256.clone(),
                observation_length: 2,
                observation_sha256: receipt.sha256.clone(),
            },
            preceding_observation: Some(prev.clone()),
            journal_prefixes: vec![prefix.clone()],
            commands: vec![],
            final_batch: true,
            observations: vec![Observation {
                binding: "d".repeat(64),
                sequence: 2,
                previous: prev.sha256.clone(),
                action: ObservedAction::Websocket(StreamAction {
                    subscription: 1,
                    epoch: 1,
                    journal: prefix.clone(),
                }),
                status: 0,
                at_ns: 5_000_000_000,
                bytes: bytes.clone(),
                sha: receipt.sha256.clone(),
            }],
        };
        let row = RecordedFrame {
            subscription: ActiveSubscription {
                request: "spot-user-stream".into(),
                subscription: 1,
                epoch: actual_epoch,
                evidence: prev.clone(),
            },
            journal: prefix.clone(),
            frame: StreamFrame {
                kind: FrameKind::Text,
                received_at_ns: 5_000_000_000,
                bytes,
            },
            receipt: receipt.clone(),
            commands: vec![],
        };
        let recovered = api
            .call_check_replay(&mut store, &batch, &[row], &[], &cfg)
            .unwrap();
        if valid {
            assert!(recovered.unwrap().facts.is_empty());
        } else {
            assert!(recovered.is_none());
        }
    }
}
