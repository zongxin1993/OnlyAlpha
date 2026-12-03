use super::*;
use crate::broker_verifier::RecordedHttp;
use crate::provider::broker::onlyalpha::provider::authority::BrokerRead;
use recovery::{fact_from_wit, prefix_wit, snapshot};

impl<J: Journal, S: BrokerObservationStore, A: BrokerAuthority> WasmBrokerGateway<J, S, A> {
    /// Execute a scoped read, returning only the matching, independently verified WIT result.
    pub async fn read(
        &mut self,
        input: ReadRequest,
        driver: &mut impl TransportDriver,
        clock: &impl IoClock,
    ) -> Result<ReadResult> {
        let definition = Arc::clone(&self.session.definition);
        let installation = &definition.installation;
        if matches!(input, ReadRequest::Subscribe | ReadRequest::Poll) {
            return Err(failure("WASM_BROKER_SUBSCRIPTION_ENTRY_REQUIRED"));
        }
        if !read_capability(&definition.capabilities, &input) {
            return Err(failure("WASM_BROKER_CAPABILITY"));
        }
        let journal = self
            .broker
            .journal_prefix(&self.journal, None)
            .map_err(broker_error)?;
        let context = read_context(
            &mut self.broker,
            &self.journal,
            &journal,
            matches!(
                input,
                ReadRequest::Orders(_)
                    | ReadRequest::Trades(_)
                    | ReadRequest::FeeEvidence(_)
                    | ReadRequest::Positions
            ),
            None,
            definition.budget.max_output_items,
        )?;
        if matches!(
            input,
            ReadRequest::Orders(false) | ReadRequest::Trades(None)
        ) && context.commands.iter().any(|row| {
            row.dispatched_sequence.is_none()
                && matches!(row.original.body, wit::CommandBody::Submit(_))
        }) {
            return Err(failure("WASM_BROKER_READ_INCOMPLETE"));
        }
        let interface = self.session.world.onlyalpha_provider_broker();
        let grant = self.session.instance.operation_authority()?;
        let resource = definition.lease.with_current(|| {
            self.authority.with_read(&definition.scope, &input, || {
                if matches!(input, ReadRequest::Disconnect) {
                    self.broker
                        .set_connection(onlyalpha_broker::Connection::Disconnected);
                    self.subscribed = None;
                    self.synchronized = None;
                }
                self.session
                    .instance
                    .call(|store| {
                        interface.broker_session().call_start_read(
                            store,
                            self.session.resource,
                            &input,
                            &context,
                            Resource::<BrokerRead>::new_borrow(grant),
                        )
                    })?
                    .map_err(guest_error)
            })
        })?;
        let operation = OperationResource {
            instance: &mut self.session.instance,
            resource,
        };
        let mut io = OperationIo::open(
            driver,
            clock,
            &installation.routes,
            &installation.queue,
            definition.lease.clone(),
            RouteUse::BrokerRead,
            installation.io_budget,
        )?;
        let mut next = wit::StepInput::Next;
        let mut pending = None;
        let mut observations = Vec::new();
        let mut transported = false;
        let steps = u64::from(installation.io_budget.requests) * 4 + 4;
        for _ in 0..steps {
            io.check_current()?;
            let progress = operation
                .instance
                .call(|store| {
                    interface.operation().call_read_step(
                        store,
                        operation.resource,
                        &next,
                        Resource::<BrokerRead>::new_borrow(grant),
                    )
                })?
                .map_err(guest_error)?;
            match progress {
                wit::Progress::Transport(request) => {
                    if pending.is_some() {
                        return Err(failure("WASM_BROKER_OBSERVATION_MISSING"));
                    }
                    let (request, completion) = io
                        .exchange(request, |driver, effect, deadline, limit| {
                            if !matches!(effect, TransportRequest::Http(_)) {
                                return Err(failure("WASM_BROKER_READ_ROUTE"));
                            }
                            transported = true;
                            self.authority.with_read_transport(
                                &definition.scope,
                                &input,
                                effect,
                                || driver.start_read(effect, deadline, limit),
                            )
                        })
                        .await?;
                    if let (Some(TransportRequest::Http(http)), TransportResult::Http(response)) =
                        (request, &completion.outcome)
                    {
                        pending = Some((completion.id, http, response.clone()));
                    }
                    next = wit::StepInput::Transport(completion);
                }
                wit::Progress::RecordObservation(id) => {
                    let (_, request, response) = pending
                        .take()
                        .filter(|(expected, _, _)| *expected == id)
                        .ok_or_else(|| failure("WASM_BROKER_OBSERVATION_RELATION"))?;
                    let prefix = self
                        .broker
                        .journal_prefix(&self.journal, None)
                        .map_err(broker_error)?;
                    if prefix != journal {
                        return Err(failure("WASM_BROKER_READ_PREFIX_CHANGED"));
                    }
                    let receipt = record_observation(
                        &mut self.observations,
                        &definition.fingerprint,
                        prefix,
                        None,
                        id,
                        request.clone(),
                        response.clone(),
                    )?;
                    observations.push(RecordedHttp {
                        request: (&request).into(),
                        response,
                        receipt: receipt.clone(),
                    });
                    next = wit::StepInput::Recorded(wit::ConfirmedObservation {
                        context: None,
                        request_id: id,
                        receipt,
                    });
                }
                wit::Progress::Done(wit::OperationResult::Reading(output)) => {
                    if pending.is_some() {
                        return Err(failure("WASM_BROKER_OBSERVATION_MISSING"));
                    }
                    return definition
                        .lease
                        .with_current(|| {
                            self.authority.with_read(&definition.scope, &input, || {
                                if self
                                    .broker
                                    .journal_prefix(&self.journal, None)
                                    .map_err(broker_error)?
                                    != journal
                                {
                                    return Err(failure("WASM_BROKER_READ_PREFIX_CHANGED"));
                                }
                                match &output.evidence {
                                    wit::ReadProof::Venue(receipts)
                                        if !receipts.is_empty()
                                            && receipts.iter().eq(observations
                                                .iter()
                                                .map(|row| &row.receipt)) =>
                                    {
                                        self.session
                                            .verifier
                                            .as_mut()
                                            .ok_or_else(|| {
                                                failure("WASM_BROKER_VERIFIER_REQUIRED")
                                            })?
                                            .read(
                                                installation.configuration.scope.clone(),
                                                input.clone(),
                                                observations,
                                                &installation.configuration,
                                                context,
                                                &output,
                                            )?;
                                    }
                                    wit::ReadProof::NoTrackedSubmits(prefix)
                                        if !transported
                                            && *prefix == prefix_wit(&journal)
                                            && empty_read(&input, &output.value) =>
                                    {
                                        if self
                                            .broker
                                            .commands_at(
                                                &self.journal,
                                                &journal,
                                                definition.budget.max_output_items,
                                            )
                                            .map_err(broker_error)?
                                            .iter()
                                            .any(|(command, _)| {
                                                command.operation() == Operation::Submit
                                            })
                                        {
                                            return Err(failure("WASM_BROKER_READ_INCOMPLETE"));
                                        }
                                    }
                                    wit::ReadProof::LocalState
                                        if !transported
                                            && input == ReadRequest::Disconnect
                                            && output.value
                                                == ReadResult::Connection(
                                                    wit::Connection::Disconnected,
                                                ) =>
                                    {
                                        ()
                                    }
                                    _ => return Err(failure("WASM_BROKER_READ_EVIDENCE")),
                                }
                                validate_read(&definition.scope, &input, &output.value)?;
                                Ok(output.value)
                            })
                        })
                        .map(|result| {
                            if let ReadResult::Connection(connection) = &result {
                                use onlyalpha_broker::Connection as State;
                                match connection {
                                    wit::Connection::Disconnected => {
                                        self.broker.set_connection(State::Disconnected)
                                    }
                                    wit::Connection::Connecting => {
                                        self.broker.set_connection(State::Connecting)
                                    }
                                    wit::Connection::Connected => {
                                        self.broker.set_connection(State::Connected)
                                    }
                                    wit::Connection::Authenticating => {
                                        self.broker.set_connection(State::Authenticating)
                                    }
                                    wit::Connection::Reconnecting => {
                                        self.broker.set_connection(State::Reconnecting)
                                    }
                                    wit::Connection::Failed => {
                                        self.broker.set_connection(State::Failed)
                                    }
                                    wit::Connection::Ready => {
                                        unreachable!("read never publishes Ready")
                                    }
                                }
                            }
                            result
                        });
                }
                wit::Progress::Stopped => return Err(failure("WASM_BROKER_READ_STOPPED")),
                _ => return Err(failure("WASM_BROKER_RESULT_CATEGORY")),
            }
        }
        Err(failure("WASM_BROKER_STEP_LIMIT"))
    }
}

fn empty_read(input: &ReadRequest, result: &ReadResult) -> bool {
    match (input, result) {
        (ReadRequest::Orders(false), ReadResult::Orders(rows)) => rows.is_empty(),
        (ReadRequest::Trades(None), ReadResult::TradeQuery(rows)) => rows.is_empty(),
        _ => false,
    }
}

pub(super) fn read_capability(capabilities: &Capabilities, input: &ReadRequest) -> bool {
    let capability = match input {
        ReadRequest::Connect | ReadRequest::Disconnect => "CONNECT",
        ReadRequest::Authenticate => "AUTHENTICATE",
        ReadRequest::Account => "QUERY_ACCOUNT",
        ReadRequest::Balances => "QUERY_BALANCES",
        ReadRequest::Positions => "QUERY_POSITIONS",
        ReadRequest::Orders(true) => "QUERY_OPEN_ORDERS",
        ReadRequest::Orders(false) => "QUERY_ORDERS",
        ReadRequest::Trades(_) => "QUERY_TRADES",
        ReadRequest::FeeEvidence(_) => "QUERY_FEE_EVIDENCE",
        ReadRequest::Subscribe | ReadRequest::Poll => {
            return [
                "PUSH_ORDER_UPDATES",
                "PUSH_TRADE_UPDATES",
                "PUSH_ACCOUNT_UPDATES",
                "PUSH_POSITION_UPDATES",
            ]
            .iter()
            .any(|capability| capabilities.contains(capability));
        }
    };
    capabilities.contains(capability)
}

fn validate_read(expected: &Scope, input: &ReadRequest, result: &ReadResult) -> Result<()> {
    match (input, result) {
        (
            ReadRequest::Connect | ReadRequest::Authenticate | ReadRequest::Disconnect,
            ReadResult::Connection(connection),
        ) if *connection != wit::Connection::Ready => Ok(()),
        (
            ReadRequest::Account | ReadRequest::Balances | ReadRequest::Positions,
            ReadResult::Snapshots(snapshots),
        ) => {
            for candidate in snapshots {
                let kind_matches = matches!(
                    (input, &candidate.body),
                    (ReadRequest::Account, wit::SnapshotBody::Account(_))
                        | (ReadRequest::Balances, wit::SnapshotBody::Balance(_))
                        | (ReadRequest::Positions, wit::SnapshotBody::Position(_))
                );
                if !kind_matches || scope(&candidate.scope)? != *expected {
                    return Err(failure("WASM_BROKER_READ_SCOPE"));
                }
                snapshot(candidate.clone())?;
            }
            Ok(())
        }
        (ReadRequest::Orders(_), ReadResult::Orders(orders)) => {
            for order in orders {
                if scope(&order.scope)? != *expected {
                    return Err(failure("WASM_BROKER_READ_SCOPE"));
                }
            }
            Ok(())
        }
        (ReadRequest::Trades(_), ReadResult::TradeQuery(facts)) => {
            for fact in facts {
                if !matches!(fact.body, wit::FactBody::Trade(_))
                    || fact_from_wit(fact.clone())?.scope() != *expected
                {
                    return Err(failure("WASM_BROKER_READ_SCOPE"));
                }
            }
            Ok(())
        }
        (ReadRequest::FeeEvidence(_), ReadResult::Fees(fees)) => {
            if fees
                .iter()
                .any(|fee| expected.record()["account"] != fee.account)
            {
                return Err(failure("WASM_BROKER_READ_SCOPE"));
            }
            Ok(())
        }
        (ReadRequest::Subscribe | ReadRequest::Poll, ReadResult::Finished) => Ok(()),
        _ => Err(failure("WASM_BROKER_RESULT_CATEGORY")),
    }
}
