use super::*;

fn stream() -> wit::OperationRequest {
    wit::OperationRequest::SpotTradeStream(wit::SpotTradeStream {
        instrument: spot_bar_history(60_000).instrument,
        baseline: wit::TradeBaseline::Required,
    })
}

fn open(id: u32) -> Value {
    json!({"transport":{"id":id,"effect":{"open-stream":["ws",TOPIC]}}})
}

fn receive(id: u32, handle: u32) -> Value {
    json!({"transport":{"id":id,"effect":{"receive-stream":handle}}})
}

fn frame(body: &[u8]) -> TransportResponse {
    TransportResponse::Message(crate::io::StreamFrame {
        kind: crate::io::FrameKind::Text,
        received_at_ns: 31,
        bytes: body.to_vec(),
    })
}

#[test]
fn trade_reads_reject_foreign_subscriptions_symbols_and_gap_positions_before_transport() {
    let single = wit::OperationRequest::SpotFacts((
        spot_bar_history(60_000).instrument,
        wit::SpotFactFamily::Trades,
    ));
    let wrong_topic =
        json!({"transport":{"id":1,"effect":{"open-stream":["kline-stream",KLINE_TOPIC]}}});
    for (request, effect) in [
        (single.clone(), wrong_topic.clone()),
        (stream(), rest_read(1, "history", &[("symbol", "BTCUSDT")])),
        (
            stream(),
            rest_read(1, "history", &[("symbol", "BTCUSDT"), ("limit", "1")]),
        ),
        (
            stream(),
            rest_read(1, "history", &[("symbol", "BTCUSDT"), ("limit", "3")]),
        ),
        (
            single,
            rest_read(1, "history", &[("symbol", "BTCUSDT"), ("limit", "2")]),
        ),
        (stream(), wrong_topic),
        (
            stream(),
            rest_read(1, "history", &[("symbol", "ETHUSDT"), ("limit", "2")]),
        ),
        (stream(), trade_page(1, "7", "1")),
    ] {
        let mut capture = Capture::default();
        let error = run_spot(request, &[effect], vec![], &mut capture).unwrap_err();
        assert!(error.to_string().contains("WASM_SOURCE_TRADE_"), "{error}");
        assert!(capture.rows.is_empty());
    }
    for request in [
        trade_page(2, "9", "1"),
        rest_read(2, "history", &[("symbol", "BTCUSDT"), ("limit", "2")]),
    ] {
        let mut capture = Capture::default();
        let error = run_spot(
            stream(),
            &[
                rest_read(1, "history", &[("symbol", "BTCUSDT"), ("limit", "2")]),
                observe(1, &[trade_fact(7, 7)]),
                request,
            ],
            vec![http_response(json!([raw_trade(7, 1000)]))],
            &mut capture,
        )
        .unwrap_err();
        assert!(
            error.to_string().contains("WASM_SOURCE_TRADE_GAP"),
            "{error}"
        );
        assert_eq!(capture.rows.len(), 1);
    }
}

#[test]
fn trade_subscription_requires_its_own_ack_and_withdraws_ready_on_disconnect() {
    let mut capture = Capture::default();
    let error = run_spot(
        stream(),
        &[open(1), receive(2, 0), observe(2, &[])],
        vec![
            TransportResponse::Opened(42),
            frame(br#"{"result":null,"id":2}"#),
        ],
        &mut capture,
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("WASM_SOURCE_TRADE_WIRE"),
        "{error}"
    );
    assert!(capture.rows.is_empty());

    let fact = trade_fact(7, 7);
    for reconnect in [false, true] {
        let mut steps = vec![
            rest_read(1, "history", &[("symbol", "BTCUSDT"), ("limit", "2")]),
            observe(1, std::slice::from_ref(&fact)),
            open(2),
        ];
        let mut replies = vec![
            http_response(json!([raw_trade(7, 1000)])),
            TransportResponse::Opened(42),
        ];
        let mut receipts = vec![json!({"sequence":1,"sha256":receipt().sha256})];
        if reconnect {
            steps.extend([receive(3, 0), observe(3, &[]), receive(4, 0), open(5)]);
            replies.extend([
                frame(TRADE_ACK),
                TransportResponse::Ended,
                TransportResponse::Opened(42),
            ]);
            receipts.push(json!({"sequence":2,"sha256":page_receipt(2).sha256}));
        }
        steps.push(
            json!({"trade-event":{"state":"ready","checkpoint-id":7,"observed":{
            "receipts":receipts,"facts":[fact]}}}),
        );
        let mut capture = Capture::default();
        let error = run_spot(stream(), &steps, replies, &mut capture).unwrap_err();
        assert!(
            error.to_string().contains("WASM_SOURCE_TRADE_CHECKPOINT"),
            "{error}"
        );
        assert!(!capture.finished);
        assert_eq!(capture.rows.len(), if reconnect { 2 } else { 1 });
    }
}

#[test]
fn continuous_trade_recovery_reads_the_exact_next_id_from_the_confirmed_baseline() {
    let facts = [trade_fact(7, 7), trade_fact(8, 8)];
    let receipts =
        [receipt(), page_receipt(2)].map(|r| json!({"sequence":r.sequence,"sha256":r.sha256}));
    let steps = [
        rest_read(1, "history", &[("symbol", "BTCUSDT"), ("limit", "2")]),
        observe(1, &facts[..1]),
        trade_page(2, "8", "1"),
        observe(2, &facts[1..]),
        json!({"trade-event":{"state":"recovering","checkpoint-id":8,"observed":{"receipts":receipts,"facts":facts}}}),
    ];
    let mut capture = Capture::default();
    let result = run_spot(
        stream(),
        &steps,
        vec![
            http_response(json!([raw_trade(7, 1000)])),
            http_response(json!([raw_trade(8, 1000)])),
        ],
        &mut capture,
    )
    .unwrap();
    assert!(
        matches!(result, SourceOutput::Trades(event) if event.checkpoint_id == Some(8) && event.state == wit::TradeContinuity::Recovering)
    );
    assert_eq!(capture.reads, 2);
    assert!(!capture.finished);
}
