use super::*;
use crate::broker_verifier::{RecordedFrame, RecordedHttp};
use crate::provider::broker::onlyalpha::provider::authority::BrokerReconcile;
use onlyalpha_broker::{Discovery, OrderView, Presence, Snapshot};
use onlyalpha_domain::{base::OnlyDomainModel, identifiers::OnlyInstrumentId};

pub(super) const EMPTY_PREFIX: &str =
    "0000000000000000000000000000000000000000000000000000000000000000";

/// A candidate checkpoint. Recovery independently reads both owning prefixes before use.
pub type BrokerCheckpoint = wit::Checkpoint;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReconciliationPhase {
    Discover,
    Resolve,
}

#[derive(Clone, Copy)]
pub(super) enum ReplayPurpose<'a> {
    Recovery(&'a BrokerCommand),
    Synchronization,
}

impl ReplayPurpose<'_> {
    fn authorized<T>(
        self,
        authority: &mut impl BrokerAuthority,
        scope: &Scope,
        action: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        match self {
            Self::Recovery(command) => authority.with_recovery(scope, command, action),
            Self::Synchronization => authority.with_synchronization(scope, action),
        }
    }
}

impl<J: Journal, S: BrokerObservationStore, A: BrokerAuthority> WasmBrokerGateway<J, S, A> {
    pub fn recovery_checkpoint(&mut self) -> Result<BrokerCheckpoint> {
        let binding = &self.session.definition.fingerprint;
        let journal = self
            .broker
            .journal_prefix(&self.journal, None)
            .map_err(broker_error)?;
        let length = self.observations.length(binding)?;
        let fingerprint = checked_observation_prefix(&mut self.observations, binding, length)?
            .map_or_else(|| EMPTY_PREFIX.to_owned(), |row| row.receipt.sha256);
        for evidence in self.broker.external_reconciliation_evidence() {
            verify_fact_evidence(&mut self.observations, &self.broker, binding, evidence)?;
        }
        Ok(BrokerCheckpoint {
            binding: binding.clone(),
            journal_length: journal.sequence(),
            journal_sha256: journal.fingerprint().to_owned(),
            observation_length: length,
            observation_sha256: fingerprint,
        })
    }

    /// Resume an original command without acquiring a fresh send capability.
    pub async fn reconcile(
        &mut self,
        owner: &impl RuntimeReader,
        command: &BrokerCommand,
        checkpoint: &BrokerCheckpoint,
        phase: ReconciliationPhase,
        driver: &mut impl TransportDriver,
        clock: &impl IoClock,
    ) -> Result<CommandState> {
        if self.pending.is_some()
            || command.scope() != self.session.scope()
            || &self.recovery_checkpoint()? != checkpoint
        {
            return Err(failure("WASM_BROKER_RECOVERY_BINDING"));
        }
        let definition = Arc::clone(&self.session.definition);
        let binding = definition
            .binding
            .as_ref()
            .ok_or_else(|| failure("WASM_BROKER_VERIFIER_REQUIRED"))?;
        let (original, state) = self
            .broker
            .recover_external_dispatch(&self.journal, command, binding)
            .map_err(broker_error)?;
        if !matches!(
            state,
            CommandState::Unknown | CommandState::Known | CommandState::Reconciling
        ) {
            return Err(failure("WASM_BROKER_RECOVERY_STATE"));
        }
        definition.lease.with_current(|| {
            self.authority
                .with_recovery(&definition.scope, command, || {
                    self.broker
                        .begin_reconciliation(&self.journal, command.id())
                        .map_err(broker_error)
                })
        })?;
        let mut io = OperationIo::open(
            driver,
            clock,
            &definition.installation.routes,
            &definition.installation.queue,
            definition.lease.clone(),
            RouteUse::BrokerReconcile,
            definition.installation.io_budget,
        )?;
        let grant = self.session.instance.operation_authority()?;
        self.restore_observations(ReplayPurpose::Recovery(command), checkpoint, &io, grant)?;
        let journal = self
            .broker
            .journal_prefix(&self.journal, None)
            .map_err(broker_error)?;
        let target = if command.operation() == Operation::Cancel {
            Some(
                self.broker
                    .cancellation_target(&self.journal, command)
                    .map_err(broker_error)?,
            )
        } else {
            None
        };
        let prior = self
            .broker
            .discovery_facts_at(
                &self.journal,
                &journal,
                command,
                definition.budget.max_output_items,
            )
            .map_err(broker_error)?
            .into_iter()
            .map(|fact| wit::PriorFact {
                identity: fact.identity().to_owned(),
                fingerprint: fact.fingerprint().to_owned(),
                accepted: fact.record()["kind"] == "ACCEPTED",
            })
            .collect();
        let context = wit::DiscoveryContext {
            journal: prefix_wit(&journal),
            target: target.as_ref().map(project_command).transpose()?,
            venue_order: self
                .broker
                .venue_order_at(&journal, command.order())
                .map_err(broker_error)?
                .map(str::to_owned),
            prior,
        };
        let expected = project_command(command)?;
        let interface = self.session.world.onlyalpha_provider_broker();
        let resource = definition.lease.with_current(|| {
            self.authority
                .with_recovery(&definition.scope, command, || {
                    self.session
                        .instance
                        .call(|store| {
                            interface.broker_session().call_start_reconcile(
                                store,
                                self.session.resource,
                                &expected,
                                &context,
                                Resource::<BrokerReconcile>::new_borrow(grant),
                            )
                        })?
                        .map_err(guest_error)
                })
        })?;
        let operation = OperationResource {
            resource,
            instance: &mut self.session.instance,
        };
        let mut latest = None;
        let mut recorded = Vec::new();
        let mut next = wit::StepInput::Next;
        let steps = u64::from(definition.installation.io_budget.requests) * 4 + 4;
        for _ in 0..steps {
            io.check_current()?;
            let progress = operation
                .instance
                .call(|store| {
                    interface.operation().call_reconcile_step(
                        store,
                        operation.resource,
                        &next,
                        Resource::<BrokerReconcile>::new_borrow(grant),
                    )
                })?
                .map_err(guest_error)?;
            match progress {
                wit::Progress::Transport(request) => {
                    if latest.is_some() {
                        return Err(failure("WASM_BROKER_OBSERVATION_MISSING"));
                    }
                    let (request, completion) = io
                        .exchange(request, |driver, effect, deadline, limit| {
                            if !matches!(effect, TransportRequest::Http(_)) {
                                return Err(failure("WASM_BROKER_RECONCILE_ROUTE"));
                            }
                            self.authority.with_recovery_transport(
                                &definition.scope,
                                command,
                                effect,
                                || driver.start_read(effect, deadline, limit),
                            )
                        })
                        .await?;
                    if let (Some(TransportRequest::Http(http)), TransportResult::Http(raw)) =
                        (request, &completion.outcome)
                    {
                        latest = Some((completion.id, http, raw.clone()));
                    }
                    next = wit::StepInput::Transport(completion);
                }
                wit::Progress::RecordObservation(id) => {
                    let (_, request, response) = latest
                        .take()
                        .filter(|(observed_id, _, _)| *observed_id == id)
                        .ok_or_else(|| failure("WASM_BROKER_OBSERVATION_RELATION"))?;
                    let prefix = self
                        .broker
                        .journal_prefix(&self.journal, None)
                        .map_err(broker_error)?;
                    if prefix != journal {
                        return Err(failure("WASM_BROKER_RECOVERY_PREFIX_CHANGED"));
                    }
                    let receipt = record_observation(
                        &mut self.observations,
                        &definition.fingerprint,
                        prefix,
                        Some(&original),
                        id,
                        request.clone(),
                        response.clone(),
                    )?;
                    recorded.push(RecordedHttp {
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
                wit::Progress::Done(wit::OperationResult::Discovered(discovery)) => {
                    if latest.is_some()
                        || discovery.original != expected
                        || discovery.journal != prefix_wit(&journal)
                        || recorded.is_empty()
                        || discovery
                            .receipts
                            .iter()
                            .ne(recorded.iter().map(|observed| &observed.receipt))
                    {
                        return Err(failure("WASM_BROKER_DISCOVERY_RELATION"));
                    }
                    self.session
                        .verifier
                        .as_mut()
                        .ok_or_else(|| failure("WASM_BROKER_VERIFIER_REQUIRED"))?
                        .discovery(
                            expected,
                            prefix_wit(&journal),
                            recorded,
                            &definition.installation.configuration,
                            context,
                            &discovery,
                        )?;
                    let evidence =
                        external_fact_evidence(&definition.fingerprint, &discovery.receipts)?;
                    let proof =
                        discovery_from_wit(discovery, command, target.as_ref().unwrap_or(command))?;
                    return definition.lease.with_current(|| {
                        self.authority
                            .with_recovery(&definition.scope, command, || {
                                if self
                                    .broker
                                    .journal_prefix(&self.journal, None)
                                    .map_err(broker_error)?
                                    != journal
                                {
                                    return Err(failure("WASM_BROKER_RECOVERY_PREFIX_CHANGED"));
                                }
                                match phase {
                                    ReconciliationPhase::Discover => {
                                        self.broker.record_external_discovery(
                                            &mut self.journal,
                                            command,
                                            &proof,
                                            &evidence,
                                        )
                                    }
                                    ReconciliationPhase::Resolve => {
                                        self.broker.resolve_external_observed(
                                            &mut self.journal,
                                            owner,
                                            &proof,
                                            &evidence,
                                        )
                                    }
                                }
                                .map_err(broker_error)?;
                                self.broker
                                    .command_state(command.id())
                                    .ok_or_else(|| failure("WASM_BROKER_COMMAND_MISSING"))
                            })
                    });
                }
                wit::Progress::Stopped => return Err(failure("WASM_BROKER_RECOVERY_STOPPED")),
                _ => return Err(failure("WASM_BROKER_RESULT_CATEGORY")),
            }
        }
        Err(failure("WASM_BROKER_STEP_LIMIT"))
    }

    pub(super) fn restore_observations<D: TransportDriver, C: IoClock>(
        &mut self,
        purpose: ReplayPurpose<'_>,
        checkpoint: &BrokerCheckpoint,
        io: &OperationIo<'_, D, C>,
        grant: u32,
    ) -> Result<()> {
        let definition = &self.session.definition;
        let journal = self
            .broker
            .journal_prefix(&self.journal, Some(checkpoint.journal_length))
            .map_err(broker_error)?;
        if journal.fingerprint() != checkpoint.journal_sha256 {
            return Err(failure("WASM_BROKER_RECOVERY_PREFIX_CHANGED"));
        }
        let mut preceding: Option<Receipt> = None;
        let mut batch = Vec::new();
        let mut prefixes = Vec::new();
        for sequence in 1..=checkpoint.observation_length.max(1) {
            io.check_current()?;
            let last = sequence >= checkpoint.observation_length;
            let mut next_receipt = None;
            let mut frame_records = Vec::new();
            let mut http_records = Vec::new();
            let mut observed_prefix = None;
            if sequence <= checkpoint.observation_length {
                let row = self.observations.read(&definition.fingerprint, sequence)?;
                let parent = preceding
                    .as_ref()
                    .map_or(EMPTY_PREFIX, |receipt| receipt.sha256.as_str());
                let prefix = self
                    .broker
                    .journal_prefix(&self.journal, Some(row.journal.sequence()))
                    .map_err(broker_error)?;
                let command = if let Some(original) = &row.operation {
                    let (recorded, _) = self
                        .broker
                        .recover_external_dispatch(
                            &self.journal,
                            original.command(),
                            definition
                                .binding
                                .as_ref()
                                .ok_or_else(|| failure("WASM_BROKER_VERIFIER_REQUIRED"))?,
                        )
                        .map_err(broker_error)?;
                    if original.record() != recorded.record()
                        || recorded.sequence() > prefix.sequence()
                    {
                        return Err(failure("WASM_BROKER_OBSERVATION_PREFIX"));
                    }
                    Some(project_command(original.command())?)
                } else {
                    None
                };
                if row.binding != checkpoint.binding
                    || row.receipt.sequence != sequence
                    || row.previous != parent
                    || row.receipt.sha256 != row.hash()
                    || row.journal != prefix
                    || row.journal.sequence() > journal.sequence()
                    || (last && row.receipt.sha256 != checkpoint.observation_sha256)
                {
                    return Err(failure("WASM_BROKER_OBSERVATION_PREFIX"));
                }
                next_receipt = Some(row.receipt.clone());
                // Only stream frames can represent an ingress that was recorded before it
                // reached the Journal. REST convergence uses fresh queries in this operation.
                if matches!(purpose, ReplayPurpose::Synchronization)
                    && !matches!(row.body, BrokerObservationBody::Frame { .. })
                {
                    preceding = next_receipt;
                    continue;
                }
                prefixes.push(prefix_wit(&prefix));
                observed_prefix = Some(prefix.clone());
                let (action, status, at_ns, bytes) = match row.body {
                    BrokerObservationBody::Http { request, response } => {
                        http_records.push(RecordedHttp {
                            request: request.as_ref().into(),
                            response: response.clone(),
                            receipt: row.receipt.clone(),
                        });
                        (
                            wit::ObservedAction::Rest(wit::RestAction {
                                verb: request.method(),
                                path: request.route().path.clone(),
                                public_parameters: request.parameters().to_vec(),
                                original_command: command,
                                retry_after_ms: response.retry_after_ms,
                            }),
                            response.status,
                            response.received_at_ns,
                            response.bytes,
                        )
                    }
                    BrokerObservationBody::Frame {
                        subscription,
                        frame,
                    } => {
                        if row.operation.is_some()
                            || subscription.evidence.sequence == 0
                            || subscription.evidence.sequence >= sequence
                        {
                            return Err(failure("WASM_BROKER_SUBSCRIPTION_RELATION"));
                        }
                        let reference = self
                            .observations
                            .read(&definition.fingerprint, subscription.evidence.sequence)?;
                        if reference.binding != row.binding
                            || reference.receipt != subscription.evidence
                            || reference.hash() != reference.receipt.sha256
                            || !matches!(reference.body, BrokerObservationBody::Subscription { ref request, .. } if *request == subscription.request)
                        {
                            return Err(failure("WASM_BROKER_SUBSCRIPTION_RELATION"));
                        }
                        let action = wit::ObservedAction::Websocket(wit::StreamAction {
                            subscription: subscription.subscription,
                            epoch: subscription.epoch,
                            journal: prefix_wit(&prefix),
                        });
                        frame_records.push(RecordedFrame {
                            subscription,
                            journal: prefix_wit(&prefix),
                            frame: frame.clone(),
                            receipt: row.receipt.clone(),
                            commands: read_context(
                                &mut self.broker,
                                &self.journal,
                                &prefix,
                                true,
                                None,
                                definition.budget.max_output_items,
                            )?
                            .commands,
                        });
                        (action, 200, frame.received_at_ns, frame.bytes)
                    }
                    BrokerObservationBody::Subscription { request, frame, .. } => {
                        if row.operation.is_some() || frame.kind != crate::io::FrameKind::Text {
                            return Err(failure("WASM_BROKER_SUBSCRIPTION_RELATION"));
                        }
                        (
                            wit::ObservedAction::Subscription(request),
                            200,
                            frame.received_at_ns,
                            frame.bytes,
                        )
                    }
                };
                if bytes.len() > definition.installation.io_budget.response_bytes || at_ns < 0 {
                    return Err(failure("WASM_BROKER_OBSERVATION_PREFIX"));
                }
                batch.push(wit::Observation {
                    binding: row.binding,
                    sequence,
                    previous: row.previous,
                    action,
                    status,
                    at_ns,
                    bytes,
                    sha: row.receipt.sha256,
                });
            } else if checkpoint.observation_sha256 != EMPTY_PREFIX {
                return Err(failure("WASM_BROKER_OBSERVATION_PREFIX"));
            }
            let commands = if let Some(frame) = frame_records.first() {
                frame.commands.clone()
            } else {
                read_context(
                    &mut self.broker,
                    &self.journal,
                    observed_prefix.as_ref().unwrap_or(&journal),
                    true,
                    None,
                    definition.budget.max_output_items,
                )?
                .commands
            };
            let request = wit::ReplayBatch {
                frozen: checkpoint.clone(),
                preceding_observation: preceding,
                journal_prefixes: std::mem::take(&mut prefixes),
                commands,
                observations: std::mem::take(&mut batch),
                final_batch: last,
            };
            let proposed = definition.lease.with_current(|| {
                purpose.authorized(&mut self.authority, &definition.scope, || {
                    self.session
                        .instance
                        .call(|store| {
                            self.session
                                .world
                                .onlyalpha_provider_broker()
                                .broker_session()
                                .call_restore_observations(
                                    store,
                                    self.session.resource,
                                    &request,
                                    Resource::<BrokerReconcile>::new_borrow(grant),
                                )
                        })?
                        .map_err(guest_error)
                })
            })?;
            if proposed.receipts.len() > 1
                || proposed
                    .receipts
                    .iter()
                    .any(|receipt| next_receipt.as_ref() != Some(receipt))
                || (!proposed.facts.is_empty() && proposed.receipts.is_empty())
                || (!proposed.facts.is_empty()
                    && frame_records
                        .iter()
                        .any(|row| row.frame.kind != crate::io::FrameKind::Text))
            {
                return Err(failure("WASM_BROKER_REPLAY_RECEIPT"));
            }
            self.session
                .verifier
                .as_mut()
                .ok_or_else(|| failure("WASM_BROKER_VERIFIER_REQUIRED"))?
                .replay(
                    request,
                    frame_records,
                    http_records,
                    &definition.installation.configuration,
                    &proposed,
                )?;
            if proposed.facts.len() > definition.budget.max_output_items {
                return Err(failure("WASM_BROKER_REPLAY_FACT_LIMIT"));
            }
            let mut confirmed = Vec::new();
            for proposed in proposed.facts {
                let fact = fact_from_wit(proposed)?;
                stream::verify_fact_prefix(
                    &mut self.broker,
                    &self.journal,
                    &definition.scope,
                    &fact,
                    observed_prefix
                        .as_ref()
                        .ok_or_else(|| failure("WASM_BROKER_REPLAY_RECEIPT"))?,
                    definition.budget.max_output_items,
                )?;
                if let Some(first) = self
                    .broker
                    .confirmed_occurrence(&fact)
                    .map_err(broker_error)?
                {
                    let evidence = self
                        .broker
                        .external_fact_evidence(first)
                        .map_err(broker_error)?;
                    verify_fact_evidence(
                        &mut self.observations,
                        &self.broker,
                        &definition.fingerprint,
                        evidence,
                    )?;
                    if let Some(receipt) = &next_receipt
                        && evidence.receipts().len() == 1
                        && evidence.receipts()[0].0 == receipt.sequence
                        && first != &fact
                    {
                        return Err(failure("WASM_BROKER_REPLAY_RECEIPT"));
                    }
                } else {
                    confirmed.push(fact);
                }
            }
            if !confirmed.is_empty() {
                let receipt = next_receipt
                    .as_ref()
                    .ok_or_else(|| failure("WASM_BROKER_REPLAY_RECEIPT"))?;
                let evidence = external_fact_evidence(&definition.fingerprint, [receipt])?;
                io.check_current()?;
                definition.lease.with_current(|| {
                    purpose.authorized(&mut self.authority, &definition.scope, || {
                        self.broker
                            .ingest_external_prefix(&mut self.journal, &confirmed, &evidence)
                            .map_err(broker_error)
                    })
                })?;
            }
            preceding = next_receipt;
        }
        Ok(())
    }
}

pub(super) fn prefix_wit(prefix: &JournalPrefix) -> wit::JournalPrefix {
    wit::JournalPrefix {
        length: prefix.sequence(),
        sha256: prefix.fingerprint().to_owned(),
    }
}

fn discovery_from_wit(
    value: wit::Discovery,
    command: &BrokerCommand,
    target: &BrokerCommand,
) -> Result<Discovery> {
    let digest = onlyalpha_broker::digest(&json!(
        value
            .receipts
            .iter()
            .map(|receipt| (&receipt.sequence, &receipt.sha256))
            .collect::<Vec<_>>()
    ));
    let (presence, view) = match value.presence {
        wit::Presence::Present(view) => {
            if scope(&view.scope)? != *target.scope()
                || view.order != target.order()
                || view.client != target.client()
                || wit::CommandBody::Submit(view.original.clone()) != project_command(target)?.body
            {
                return Err(failure("WASM_BROKER_DISCOVERY_ORDER"));
            }
            let state = match view.status {
                wit::OrderStatus::Accepted => "ACCEPTED",
                wit::OrderStatus::PartiallyFilled => "PARTIALLY_FILLED",
                wit::OrderStatus::Filled => "FILLED",
                wit::OrderStatus::Cancelled => "CANCELLED",
                wit::OrderStatus::Rejected => "REJECTED",
                wit::OrderStatus::Expired => "EXPIRED",
            };
            let view = OrderView::decode(&json!({ "scope": target.scope().record(), "order": view.order,
                "client": view.client, "venue": view.venue_order, "request": target.record()["request"],
                "filled": view.filled, "status": state })).map_err(broker_error)?;
            (Presence::Present, Some(view))
        }
        wit::Presence::AbsentProven => (Presence::AbsentProven, None),
        wit::Presence::Inconclusive => (Presence::Inconclusive, None),
    };
    let facts = value
        .facts
        .into_iter()
        .map(fact_from_wit)
        .collect::<Result<Vec<_>>>()?;
    let proof = Discovery::new(command.clone(), digest, value.as_of, presence, view, facts)
        .map_err(broker_error)?;
    if let Some(time) = value.economic_through_ns {
        let time = time
            .parse::<i128>()
            .map_err(|_| failure("WASM_BROKER_INT"))?;
        return proof.with_economic_through(time).map_err(broker_error);
    }
    Ok(proof)
}

pub(super) fn fact_from_wit(fact: wit::Fact) -> Result<Fact> {
    let (kind, payload) = match fact.body {
        wit::FactBody::Accepted(row) => (
            "ACCEPTED",
            json!({"order": row.order, "venue": row.venue_order}),
        ),
        wit::FactBody::Rejected(row) => ("REJECTED", terminal(row)),
        wit::FactBody::Cancelled(row) => ("CANCELLED", terminal(row)),
        wit::FactBody::Expired(row) => ("EXPIRED", terminal(row)),
        wit::FactBody::Trade(row) => ("TRADE", fill(row)?),
        wit::FactBody::Connection(state) => (
            "CONNECTION",
            json!({"state": match state {
                wit::Connection::Disconnected => "DISCONNECTED", wit::Connection::Connecting => "CONNECTING",
                wit::Connection::Connected => "CONNECTED", wit::Connection::Authenticating => "AUTHENTICATING",
                wit::Connection::Ready => "READY", wit::Connection::Reconnecting => "RECONNECTING", wit::Connection::Failed => "FAILED",
            }}),
        ),
        wit::FactBody::Account(row) => ("ACCOUNT", snapshot(row)?.record()),
        wit::FactBody::Position(row) => ("POSITION", snapshot(row)?.record()),
        wit::FactBody::Balances(rows) => (
            "BALANCES",
            Value::Array(
                rows.into_iter()
                    .map(|row| Ok(snapshot(row)?.record()))
                    .collect::<Result<_>>()?,
            ),
        ),
    };
    Fact::decode(&json!({"scope": scope(&fact.scope)?.record(), "session": fact.session,
        "update_id": fact.update_id, "source_sequence": fact.source_sequence.as_deref().map(integer).transpose()?,
        "ts_event": integer(&fact.event_ns)?, "ts_init": integer(&fact.init_ns)?, "correlation": fact.correlation,
        "causation": fact.causation, "quality": fact.quality, "kind": kind, "payload": payload,
    })).map_err(broker_error)
}

fn terminal(row: wit::TerminalOrder) -> Value {
    json!({"order": row.order, "venue": row.venue_order, "reason": row.reason})
}

fn fill(row: wit::Fill) -> Result<Value> {
    let mut metadata = serde_json::Map::new();
    for (key, value) in row.metadata {
        if metadata.insert(key, json!(value)).is_some() {
            return Err(failure("WASM_BROKER_DUPLICATE_METADATA"));
        }
    }
    Ok(
        json!({"order": row.order, "fill": {"schema_version": 1, "trade_id": identifier(&row.trade), "order_id": identifier(&row.order),
            "venue_trade_id": row.venue_trade.as_deref().map(identifier), "venue_order_id": row.venue_order.as_deref().map(identifier),
            "price": amount(row.price), "quantity": amount(row.quantity),
            "ts_event": {"schema_version": 1, "unix_nanos": integer(&row.event_ns)?}, "ts_init": {"schema_version": 1, "unix_nanos": integer(&row.init_ns)?},
            "liquidity_side": row.liquidity, "external_sequence": row.external_sequence.as_deref().map(integer).transpose()?,
            "external_event_id": row.external_id, "metadata": metadata, "reference_price": row.reference_price.map(amount),
        }}),
    )
}

pub(super) fn snapshot(row: wit::Snapshot) -> Result<Snapshot> {
    let (kind, body) = match row.body {
        wit::SnapshotBody::Account(account) => {
            let mut body = balance(account.balance);
            body["equity"] = money(account.equity);
            ("ACCOUNT", body)
        }
        wit::SnapshotBody::Balance(row) => ("BALANCE", balance(row)),
        wit::SnapshotBody::Position(row) => {
            let instrument = row
                .instrument
                .parse::<OnlyInstrumentId>()
                .map_err(|_| failure("WASM_BROKER_INSTRUMENT"))?;
            (
                "POSITION",
                json!({"instrument": instrument.to_record(), "side": row.side,
                "quantity": amount(row.quantity), "available": amount(row.available), "frozen": amount(row.frozen),
                "average_price": row.average_price.map(amount)}),
            )
        }
    };
    Snapshot::decode(&json!({"scope": scope(&row.scope)?.record(), "kind": kind,
        "source_sequence": integer(&row.sequence)?, "snapshot_time": integer(&row.at_ns)?, "payload": body })).map_err(broker_error)
}

fn balance(row: wit::Balance) -> Value {
    json!({"currency": currency(row.currency), "ledger_cash": money(row.ledger),
        "trade_available_cash": money(row.available), "order_reserved_cash": money(row.reserved)})
}

fn currency(row: wit::Currency) -> Value {
    json!({"schema_version": 1, "code": row.code, "precision": row.precision, "currency_type": row.kind})
}
fn money(row: wit::Money) -> Value {
    json!({"schema_version": 1, "amount": row.value, "currency": currency(row.currency)})
}
fn amount((value, precision): wit::Amount) -> Value {
    json!({"schema_version": 1, "value": value, "precision": precision})
}
fn identifier(value: &str) -> Value {
    json!({"schema_version": 1, "value": value})
}

fn integer(text: &str) -> Result<serde_json::Number> {
    if text.len() > 4096
        || text.is_empty()
        || text == "-0"
        || text.starts_with("00")
        || text.starts_with("-0")
        || text
            .bytes()
            .enumerate()
            .any(|(index, byte)| !(byte.is_ascii_digit() || (index == 0 && byte == b'-')))
    {
        return Err(failure("WASM_BROKER_INT"));
    }
    let result = text
        .parse::<serde_json::Number>()
        .map_err(|_| failure("WASM_BROKER_INT"))?;
    if result.to_string() != text {
        return Err(failure("WASM_BROKER_INT"));
    }
    Ok(result)
}
