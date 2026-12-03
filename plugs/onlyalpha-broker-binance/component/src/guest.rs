use onlyalpha_broker_binance::{codec, wire_response};
use onlyalpha_wasm_guest::broker::exports::onlyalpha::provider::broker as wit;
use onlyalpha_wasm_guest::broker::onlyalpha::provider::authority::{
    FrameKind, HttpRequest, Response, StreamFrame, TransportEffect, TransportResult,
};
use std::{cell::RefCell, collections::BTreeMap};
use wit::*;
#[path = "../../src/guest_command.rs"]
mod guest_command;
#[path = "../../src/guest_read.rs"]
mod protocol;
use protocol::{Failure, Query, Raw};

#[path = "../../src/guest_recovery.rs"]
mod recovery;
#[path = "../../src/guest_stream.rs"]
mod stream;
struct Binance;
struct Session(Configuration);
enum Task {
    Read(ReadRequest, ReadContext),
    Write(Command, onlyalpha_broker::BrokerCommand, Option<u64>, Query),
    Discovery(Command, DiscoveryContext),
    Synchronize(SynchronizationInput),
}
struct Workflow {
    config: Configuration,
    task: Task,
    state: RefCell<State>,
}
#[derive(Default)]
struct State {
    rows: Vec<Raw>,
    pending: Option<(Query, Option<Response>)>,
    closed: bool,
    stream_phase: u8,
    frame: Option<StreamFrame>,
    stream_receipt: Option<Receipt>,
}
fn error(kind: ErrorKind, code: &str) -> BrokerError {
    BrokerError {
        kind,
        code: code.into(),
    }
}
fn invalid() -> BrokerError {
    error(ErrorKind::Evidence, "BINANCE_PROTOCOL_RELATION")
}
fn checked<T>(value: Option<T>) -> Result<T, BrokerError> {
    value.ok_or_else(invalid)
}
impl Guest for Binance {
    type BrokerSession = Session;
    type Operation = Workflow;
    fn metadata() -> Declaration {
        use Capability::*;
        Declaration {
            plugin_id: "onlyalpha-broker-binance".into(),
            implementation: "binance.spot.broker".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            capabilities: vec![
                Connect,
                Authenticate,
                QueryBalances,
                QueryPositions,
                QueryOpenOrders,
                QueryOrders,
                QueryTrades,
                QueryFeeEvidence,
                SubmitOrder,
                CancelOrder,
                MarketOrder,
                LimitOrder,
                PartialFill,
                PushOrderUpdates,
                PushTradeUpdates,
            ],
        }
    }
    fn validate_config(input: Configuration) -> Result<(), BrokerError> {
        if !matches!(
            (&input.environment, &input.scope.runtime_kind),
            (Environment::Live, RuntimeKind::Live)
                | (
                    Environment::SpotTestnet,
                    RuntimeKind::Live | RuntimeKind::Sim
                )
        ) || input.venue_account == 0
            || input.currencies.is_empty()
            || protocol::currencies(&input).is_err()
            || !(1..=60_000).contains(&input.recv_window_ms)
            || !(1..=30_000).contains(&input.timeout_ms)
            || !(1..=8 * 1024 * 1024).contains(&input.max_response_bytes)
            || !(1..=4096).contains(&input.max_requests)
        {
            return Err(error(ErrorKind::Invalid, "BINANCE_CONFIGURATION"));
        }
        Ok(())
    }
    fn create(input: Configuration) -> Result<BrokerSession, BrokerError> {
        Self::validate_config(input.clone())?;
        Ok(BrokerSession::new(Session(input)))
    }
}
impl Session {
    fn open(&self, task: Task) -> Operation {
        Operation::new(Workflow {
            config: self.0.clone(),
            task,
            state: RefCell::new(State::default()),
        })
    }
    fn command(&self, c: &Command) -> Result<onlyalpha_broker::BrokerCommand, BrokerError> {
        let cmd = checked(guest_command::decode(c))?;
        if cmd.scope().record() != guest_command::scope_record(&self.0.scope) {
            return Err(invalid());
        }
        Ok(cmd)
    }
}
impl GuestBrokerSession for Session {
    fn preflight(&self, c: Command) -> Result<(), BrokerError> {
        let cmd = self.command(&c)?;
        if matches!(c.body, CommandBody::Submit(_)) {
            codec::submit_params(&cmd).map_err(|_| invalid())?;
        }
        Ok(())
    }
    fn start_read(
        &self,
        request: ReadRequest,
        context: ReadContext,
        _: &BrokerRead,
    ) -> Result<Operation, BrokerError> {
        match request {
            ReadRequest::Account => {
                return Err(error(
                    ErrorKind::Unsupported,
                    "BINANCE_MULTI_ASSET_ACCOUNT_USE_BALANCES",
                ));
            }
            ReadRequest::Trades(Some(_)) => {
                return Err(error(
                    ErrorKind::Unsupported,
                    "BINANCE_NO_GLOBAL_TRADE_SEQUENCE",
                ));
            }
            _ => (),
        }
        Ok(self.open(Task::Read(request, context)))
    }
    fn start_submit(&self, original: Command, _: &BrokerSubmit) -> Result<Operation, BrokerError> {
        let cmd = self.command(&original)?;
        let query = Query {
            role: "spot-submit",
            path: "/api/v3/order",
            params: codec::submit_params(&cmd).map_err(|_| invalid())?,
        };
        Ok(self.open(Task::Write(original, cmd, None, query)))
    }
    fn start_cancel(
        &self,
        cancel: Command,
        target: Command,
        venue: String,
        _: &BrokerCancel,
    ) -> Result<Operation, BrokerError> {
        let c = self.command(&cancel)?;
        let t = self.command(&target)?;
        if !matches!(cancel.body, CommandBody::Cancel(_))
            || !matches!(target.body, CommandBody::Submit(_))
            || c.order() != t.order()
            || c.client() != t.client()
        {
            return Err(invalid());
        }
        let symbol = codec::symbol(&t).map_err(|_| invalid())?;
        let id = checked(codec::venue_number(&symbol, &venue))?;
        let query = Query {
            role: "spot-cancel",
            path: "/api/v3/order",
            params: BTreeMap::from([
                ("symbol".into(), symbol),
                ("orderId".into(), id.to_string()),
                ("origClientOrderId".into(), codec::wire_client(t.client())),
                ("newClientOrderId".into(), codec::cancel_client(&c)),
            ]),
        };
        Ok(self.open(Task::Write(cancel, t, Some(id), query)))
    }
    fn start_reconcile(
        &self,
        c: Command,
        context: DiscoveryContext,
        _: &BrokerReconcile,
    ) -> Result<Operation, BrokerError> {
        self.command(&c)?;
        Ok(self.open(Task::Discovery(c, context)))
    }
    fn start_synchronize(
        &self,
        input: SynchronizationInput,
        _: &BrokerReconcile,
    ) -> Result<Operation, BrokerError> {
        Ok(self.open(Task::Synchronize(input)))
    }
    fn restore_observations(
        &self,
        batch: ReplayBatch,
        _: &BrokerReconcile,
    ) -> Result<ObservedFacts, BrokerError> {
        stream::replay(&self.0, &batch).map_err(|_| invalid())
    }
}
impl Workflow {
    fn stream_step(
        &self,
        req: &ReadRequest,
        ctx: &ReadContext,
        input: StepInput,
    ) -> Result<Progress, BrokerError> {
        let mut state = self.state.borrow_mut();
        let send = |id, effect| Progress::Transport(Request { id, effect });
        let done = |receipt| {
            Progress::Done(OperationResult::Reading(ObservedRead {
                evidence: ReadProof::Venue(vec![receipt]),
                value: ReadResult::Finished,
            }))
        };
        if state.closed {
            return Err(invalid());
        }
        match (req, state.stream_phase, input) {
            (ReadRequest::Subscribe, 0, StepInput::Next) => {
                state.stream_phase = 1;
                Ok(send(
                    1,
                    TransportEffect::OpenStream((
                        "spot-user-stream".into(),
                        stream::SUBSCRIBE.to_vec(),
                    )),
                ))
            }
            (
                ReadRequest::Subscribe,
                1,
                StepInput::Transport(Completion {
                    id: 1,
                    outcome: TransportResult::Opened(handle),
                }),
            ) => {
                state.stream_phase = 2;
                Ok(send(2, TransportEffect::ReceiveStream(handle)))
            }
            (
                ReadRequest::Subscribe,
                2,
                StepInput::Transport(Completion {
                    id: 2,
                    outcome: TransportResult::StreamMessage(frame),
                }),
            ) if matches!(frame.kind, FrameKind::Text) => {
                onlyalpha_broker_binance::normalize::subscription_id(
                    "spot-user-stream",
                    &wire_response::wire_json(&frame.bytes).map_err(|_| invalid())?,
                )
                .map_err(|_| invalid())?;
                state.stream_phase = 3;
                Ok(Progress::RecordObservation(2))
            }
            (ReadRequest::Subscribe, 3, StepInput::Recorded(r)) if r.request_id == 2 => {
                state.closed = true;
                Ok(done(r.receipt))
            }
            (ReadRequest::Poll, 0, StepInput::Next) => {
                let (guest, _) = ctx.stream.as_ref().ok_or_else(invalid)?;
                state.stream_phase = 1;
                Ok(send(1, TransportEffect::ReceiveStream(*guest)))
            }
            (
                ReadRequest::Poll,
                1,
                StepInput::Transport(Completion {
                    id: 1,
                    outcome: TransportResult::StreamMessage(frame),
                }),
            ) if matches!(frame.kind, FrameKind::Text) => {
                state.frame = Some(frame);
                state.stream_phase = 2;
                Ok(Progress::RecordObservation(1))
            }
            (ReadRequest::Poll, 2, StepInput::Recorded(r)) if r.request_id == 1 => {
                let received = r.context.ok_or_else(invalid)?;
                let (_, sub) = received.stream.as_ref().ok_or_else(invalid)?;
                let (start_guest, start) = ctx.stream.as_ref().ok_or_else(invalid)?;
                if received.stream.as_ref().map(|s| s.0) != Some(*start_guest)
                    || start.epoch != sub.epoch
                    || start.subscription != sub.subscription
                    || start.request != sub.request
                    || start.evidence.sha256 != sub.evidence.sha256
                    || start.evidence.sequence != sub.evidence.sequence
                {
                    return Err(invalid());
                }
                let frame = state.frame.take().ok_or_else(invalid)?;
                let fact = stream::frame(
                    &self.config,
                    sub.subscription,
                    sub.epoch,
                    &received.journal,
                    &received.commands,
                    frame.received_at_ns,
                    &frame.bytes,
                )
                .map_err(|_| invalid())?;
                state.stream_phase = 3;
                state.stream_receipt = Some(r.receipt.clone());
                Ok(Progress::Facts(ObservedFacts {
                    receipts: vec![r.receipt],
                    facts: vec![fact],
                }))
            }
            (ReadRequest::Poll, 3, StepInput::Next) => {
                state.closed = true;
                Ok(done(state.stream_receipt.take().ok_or_else(invalid)?))
            }
            _ => Err(invalid()),
        }
    }
    fn advance(&self, input: StepInput, verb: Method) -> Result<Progress, BrokerError> {
        let mut state = self.state.borrow_mut();
        if state.closed {
            return Err(invalid());
        }
        let id = u32::try_from(state.rows.len() + 1).map_err(|_| invalid())?;
        match input {
            StepInput::Next if state.pending.is_none() && state.rows.is_empty() => (),
            StepInput::Transport(Completion {
                id: found,
                outcome: TransportResult::Http(response),
            }) if found == id => {
                let (_, slot) = state.pending.as_mut().ok_or_else(invalid)?;
                if slot.is_some() || response.bytes.len() > self.config.max_response_bytes as usize
                {
                    return Err(invalid());
                }
                *slot = Some(response);
                return Ok(Progress::RecordObservation(id));
            }
            StepInput::Recorded(confirmation) if confirmation.request_id == id => {
                let (q, raw) = state.pending.take().ok_or_else(invalid)?;
                let raw = raw.ok_or_else(invalid)?;
                state.rows.push(Raw {
                    role: q.role.into(),
                    params: q.params,
                    status: raw.status,
                    time: raw.received_at_ns,
                    bytes: raw.bytes,
                    receipt: confirmation.receipt,
                });
            }
            StepInput::Transport(completion)
                if completion.id == id
                    && state.pending.is_some()
                    && matches!(self.task, Task::Write(..)) =>
            {
                let Task::Write(original, ..) = &self.task else {
                    return Err(invalid());
                };
                state.closed = true;
                return Ok(Progress::Done(OperationResult::Sent(DispatchClaim {
                    original: original.clone(),
                    request_id: Some(id),
                    outcome: DispatchResult::Unknown,
                })));
            }
            _ => return Err(invalid()),
        }
        let outcome = match &self.task {
            Task::Read(request, context) => {
                protocol::read(&self.config, request, context, &state.rows)
                    .map(OperationResult::Reading)
            }
            Task::Write(original, target, bound, query) => {
                if let Some(raw) = state.rows.first() {
                    let command = checked(guest_command::decode(original))?;
                    let value = wire_response::wire_json(&raw.bytes).ok();
                    let outcome = match value {
                        Some(v)
                            if (200..300).contains(&raw.status)
                                && codec::ack_venue(&command, target, *bound, &v).is_ok() =>
                        {
                            DispatchResult::Received(raw.receipt.clone())
                        }
                        Some(v)
                            if !(200..300).contains(&raw.status)
                                && wire_response::error_outcome(raw.status, v["code"].as_i64())
                                    == onlyalpha_broker::DispatchResult::Rejected =>
                        {
                            DispatchResult::Rejected(raw.receipt.clone())
                        }
                        _ => DispatchResult::Unknown,
                    };
                    Ok(OperationResult::Sent(DispatchClaim {
                        original: original.clone(),
                        request_id: Some(1),
                        outcome,
                    }))
                } else {
                    Err(Failure::Need(query.clone()))
                }
            }
            Task::Discovery(c, ctx) => recovery::discovery(&self.config, c, ctx, &state.rows)
                .map(OperationResult::Discovered),
            Task::Synchronize(input) => {
                recovery::sync(&self.config, input, &state.rows).map(OperationResult::Synchronized)
            }
        };
        match outcome {
            Ok(result) => {
                state.closed = true;
                Ok(Progress::Done(result))
            }
            Err(Failure::Need(query)) if state.rows.len() < self.config.max_requests as usize => {
                let effect = TransportEffect::Http(HttpRequest {
                    route: if matches!(self.task, Task::Discovery(..) | Task::Synchronize(_)) {
                        role_to_recovery(query.role).ok_or_else(invalid)?.into()
                    } else {
                        query.role.into()
                    },
                    method: verb,
                    query: query
                        .params
                        .iter()
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect(),
                    body: vec![],
                });
                state.pending = Some((query, None));
                Ok(Progress::Transport(Request {
                    id: state.rows.len() as u32 + 1,
                    effect,
                }))
            }
            _ => {
                state.closed = true;
                Err(invalid())
            }
        }
    }
}
impl GuestOperation for Workflow {
    fn read_step(&self, input: StepInput, _: &BrokerRead) -> Result<Progress, BrokerError> {
        if !matches!(self.task, Task::Read(..)) {
            return Err(invalid());
        }
        if let Task::Read(req, ctx) = &self.task
            && matches!(req, ReadRequest::Subscribe | ReadRequest::Poll)
        {
            return self.stream_step(req, ctx, input);
        }
        self.advance(input, Method::Get)
    }
    fn submit_step(&self, input: StepInput, _: &BrokerSubmit) -> Result<Progress, BrokerError> {
        if !matches!(self.task, Task::Write(_, _, None, _)) {
            return Err(invalid());
        }
        self.advance(input, Method::Post)
    }
    fn cancel_step(&self, input: StepInput, _: &BrokerCancel) -> Result<Progress, BrokerError> {
        if !matches!(self.task, Task::Write(_, _, Some(_), _)) {
            return Err(invalid());
        }
        self.advance(input, Method::Delete)
    }
    fn reconcile_step(
        &self,
        input: StepInput,
        _: &BrokerReconcile,
    ) -> Result<Progress, BrokerError> {
        if !matches!(self.task, Task::Discovery(..) | Task::Synchronize(_)) {
            return Err(invalid());
        }
        self.advance(input, Method::Get)
    }
}
onlyalpha_wasm_guest::broker::export!(Binance with_types_in onlyalpha_wasm_guest::broker);
#[used]
static SOURCE_READ_DESTRUCTOR: fn(
    onlyalpha_wasm_guest::broker::onlyalpha::provider::authority::SourceRead,
) = drop;
#[used]
static SOURCE_RECORD_DESTRUCTOR: fn(
    onlyalpha_wasm_guest::broker::onlyalpha::provider::authority::SourceRecord,
) = drop;

pub(super) fn role_to_recovery(role: &str) -> Option<&'static str> {
    match role {
        "spot-account" => Some("recovery-account"),
        "spot-order" => Some("recovery-order"),
        "spot-open-orders" => Some("recovery-open-orders"),
        "spot-trades" => Some("recovery-trades"),
        _ => None,
    }
}
