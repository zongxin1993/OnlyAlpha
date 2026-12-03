use onlyalpha_wasm_guest::broker_verifier::exports::onlyalpha::provider::broker_verification as wit;
use wit::*;
#[path = "../../src/guest_command.rs"]
mod guest_command;
#[path = "trade.rs"]
mod trade;

#[path = "../../src/guest_read.rs"]
mod protocol;
fn confirmed(
    config: &Configuration,
    rows: Vec<RecordedHttp>,
    recovery: bool,
) -> Option<Vec<protocol::Raw>> {
    let host = match config.environment {
        Environment::Live => "api.binance.com",
        Environment::SpotTestnet => "testnet.binance.vision",
    };
    if rows.len() > config.max_requests as usize {
        return None;
    }
    rows.into_iter()
        .map(|row| {
            let req = row.request;
            let role = if recovery {
                recovery_to_role(&req.route)?
            } else {
                req.route.as_str()
            };
            let path = match role {
                "spot-ping" => "/api/v3/ping",
                "spot-account" => "/api/v3/account",
                "spot-open-orders" => "/api/v3/openOrders",
                "spot-order" => "/api/v3/order",
                "spot-trades" => "/api/v3/myTrades",
                _ => return None,
            };
            if req.host != host
                || req.port != 443
                || req.path != path
                || !matches!(req.method, Method::Get)
                || !req.body.is_empty()
                || row.response.bytes.len() > config.max_response_bytes as usize
            {
                return None;
            }
            let params = if req.query.is_empty() {
                Default::default()
            } else {
                trade::parameters(&req.query)?
            };
            Some(protocol::Raw {
                role: role.into(),
                params,
                status: row.response.status,
                time: row.response.received_at_ns,
                bytes: row.response.bytes,
                receipt: row.receipt,
            })
        })
        .collect()
}
#[path = "../../src/guest_recovery.rs"]
mod recovery;
#[path = "../../src/guest_stream.rs"]
mod stream;
fn complete<T>(result: protocol::Proof<T>) -> Option<T> {
    match result {
        Ok(v) => Some(v),
        Err(protocol::Failure::Need(missing)) => {
            let _expected_unobserved_request = missing;
            None
        }
        Err(protocol::Failure::Invalid) => None,
    }
}
struct Binance;
impl Guest for Binance {
    fn check_read(
        scope: Scope,
        request: ReadRequest,
        observations: Vec<RecordedHttp>,
        config: Configuration,
        context: ReadContext,
    ) -> Option<ObservedRead> {
        if guest_command::scope_record(&scope) != guest_command::scope_record(&config.scope) {
            return None;
        }
        complete(protocol::read(
            &config,
            &request,
            &context,
            &confirmed(&config, observations, false)?,
        ))
    }
    fn check_request(wire: WireRequest, expected: TradeSemantics) -> Option<TradeSemantics> {
        trade::matches(&wire, &expected)?;
        Some(expected)
    }
    fn check_response(
        wire: WireRequest,
        expected: TradeSemantics,
        raw: Response,
    ) -> Option<ResponseProof> {
        trade::response(&wire, &expected, raw)
    }
    fn check_discovery(
        c: Command,
        j: JournalPrefix,
        rows: Vec<RecordedHttp>,
        config: Configuration,
        ctx: DiscoveryContext,
    ) -> Option<Discovery> {
        if j.length != ctx.journal.length || j.sha256 != ctx.journal.sha256 {
            return None;
        }
        recovery::discovery(&config, &c, &ctx, &confirmed(&config, rows, true)?).ok()
    }
    fn check_replay(
        batch: ReplayBatch,
        frames: Vec<RecordedFrame>,
        requests: Vec<RecordedHttp>,
        cfg: Configuration,
    ) -> Option<ObservedFacts> {
        let mut frames = frames.into_iter();
        let mut requests = requests.into_iter();
        for row in &batch.observations {
            match &row.action {
                ObservedAction::Rest(action) => {
                    let actual = requests.next()?;
                    let verb = |m: &Method| match m {
                        Method::Get => 0,
                        Method::Post => 1,
                        Method::Delete => 2,
                        Method::Put => 3,
                    };
                    let params = if actual.request.query.is_empty() {
                        Default::default()
                    } else {
                        trade::parameters(&actual.request.query)?
                    };
                    if actual.receipt.sha256 != row.sha
                        || actual.receipt.sequence != row.sequence
                        || actual.response.status != row.status
                        || actual.response.received_at_ns != row.at_ns
                        || actual.response.bytes != row.bytes
                        || actual.response.retry_after_ms != action.retry_after_ms
                        || verb(&action.verb) != verb(&actual.request.method)
                        || actual.request.path != action.path
                        || params != action.public_parameters.iter().cloned().collect()
                    {
                        return None;
                    }
                }
                ObservedAction::Websocket(s) => {
                    let actual = frames.next()?;
                    if !matches!(actual.frame.kind, FrameKind::Text)
                        || actual.subscription.subscription != s.subscription
                        || actual.subscription.epoch != s.epoch
                        || actual.journal.length != s.journal.length
                        || actual.journal.sha256 != s.journal.sha256
                        || actual.receipt.sequence != row.sequence
                        || actual.receipt.sha256 != row.sha
                        || actual.frame.received_at_ns != row.at_ns
                        || actual.frame.bytes != row.bytes
                    {
                        return None;
                    }
                    stream::replay_frame(
                        &cfg,
                        s.subscription,
                        s.epoch,
                        &actual.journal,
                        &actual.commands,
                        actual.frame.received_at_ns,
                        &actual.frame.bytes,
                    )
                    .ok()?;
                }
                ObservedAction::Subscription(_) => (),
            }
        }
        if frames.next().is_some() || requests.next().is_some() {
            return None;
        }
        stream::replay(&cfg, &batch).ok()
    }
    fn check_ingress(
        scope: Scope,
        frames: Vec<RecordedFrame>,
        config: Configuration,
    ) -> Option<ObservedFacts> {
        if guest_command::scope_record(&scope) != guest_command::scope_record(&config.scope)
            || frames.is_empty()
        {
            return None;
        }
        let mut receipts = vec![];
        let mut facts = vec![];
        for row in frames {
            if !matches!(row.frame.kind, FrameKind::Text)
                || row.subscription.epoch != row.subscription.evidence.sequence
            {
                return None;
            }
            if row.receipt.sequence == row.subscription.epoch {
                if row.receipt.sha256 != row.subscription.evidence.sha256
                    || stream::validate_subscription(
                        &config,
                        &row.subscription.request,
                        &row.frame.bytes,
                    )
                    .ok()?
                        != row.subscription.subscription
                {
                    return None;
                }
            } else {
                if row.receipt.sequence < row.subscription.epoch {
                    return None;
                }
                facts.push(
                    stream::frame(
                        &config,
                        row.subscription.subscription,
                        row.subscription.epoch,
                        &row.journal,
                        &row.commands,
                        row.frame.received_at_ns,
                        &row.frame.bytes,
                    )
                    .ok()?,
                );
            }
            receipts.push(row.receipt)
        }
        Some(ObservedFacts { receipts, facts })
    }
    fn check_synchronization(
        input: SynchronizationInput,
        rows: Vec<RecordedHttp>,
        config: Configuration,
    ) -> Option<SynchronizationObservation> {
        recovery::sync(&config, &input, &confirmed(&config, rows, true)?).ok()
    }
}
onlyalpha_wasm_guest::broker_verifier::export!(Binance with_types_in onlyalpha_wasm_guest::broker_verifier);

pub(super) fn recovery_to_role(role: &str) -> Option<&'static str> {
    match role {
        "recovery-account" => Some("spot-account"),
        "recovery-order" => Some("spot-order"),
        "recovery-open-orders" => Some("spot-open-orders"),
        "recovery-trades" => Some("spot-trades"),
        _ => None,
    }
}
