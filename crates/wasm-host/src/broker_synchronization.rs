use super::*;
use crate::broker_verifier::RecordedHttp;
use crate::provider::broker::onlyalpha::provider::authority::BrokerReconcile;
use onlyalpha_broker::Connection;
use std::collections::BTreeMap;

impl<J: Journal, S: BrokerObservationStore, A: BrokerAuthority> WasmBrokerGateway<J, S, A> {
    /// Converge the current account and the original Broker prefix under the same subscription.
    pub async fn synchronize(
        &mut self,
        owner: &impl RuntimeReader,
        subscription: ActiveSubscription,
        driver: &mut impl BrokerSubscriptionTransport,
        clock: &impl IoClock,
    ) -> Result<()> {
        let definition = Arc::clone(&self.session.definition);
        if definition.installation.access != BrokerAccess::Trading
            || self.subscribed.as_ref() != Some(&subscription)
            || subscription.epoch == 0
        {
            return Err(failure("WASM_BROKER_SUBSCRIPTION_RELATION"));
        }
        definition.lease.with_current(|| {
            self.authority.with_synchronization(&definition.scope, || {
                self.synchronized = None;
                self.broker.set_health(false, false, false);
                Ok(())
            })
        })?;
        if self.pending.is_some() {
            return Err(failure("WASM_BROKER_SUBSCRIPTION_RELATION"));
        }
        let observed = self
            .observations
            .read(&definition.fingerprint, subscription.evidence.sequence)?;
        if observed.binding != definition.fingerprint
            || observed.receipt != subscription.evidence
            || observed.hash() != subscription.evidence.sha256
            || observed.operation.is_some()
            || !matches!(observed.body, BrokerObservationBody::Subscription { ref request, .. } if *request == subscription.request)
        {
            return Err(failure("WASM_BROKER_SUBSCRIPTION_RELATION"));
        }
        driver.with_active(&definition.fingerprint, &subscription, |_| Ok(()))?;
        let checkpoint = self.recovery_checkpoint()?;
        let installation = &definition.installation;
        let mut io = OperationIo::open(
            driver,
            clock,
            &installation.routes,
            &installation.queue,
            definition.lease.clone(),
            RouteUse::BrokerReconcile,
            installation.io_budget,
        )?;
        let grant = self.session.instance.operation_authority()?;
        self.restore_observations(
            recovery::ReplayPurpose::Synchronization,
            &checkpoint,
            &io,
            grant,
        )?;
        let prefix = self
            .broker
            .journal_prefix(&self.journal, None)
            .map_err(broker_error)?;
        if prefix.sequence() != checkpoint.journal_length
            || prefix.fingerprint() != checkpoint.journal_sha256
        {
            return Err(failure("WASM_BROKER_SYNCHRONIZATION_CHANGED"));
        }
        let originals = self
            .broker
            .commands_at(&self.journal, &prefix, definition.budget.max_output_items)
            .map_err(broker_error)?;
        if !self.broker.pending().is_empty() || self.session.verifier.is_none() {
            return Err(failure("WASM_BROKER_SYNCHRONIZATION_PENDING"));
        }
        let commands = originals
            .iter()
            .map(|(command, sequence)| {
                project_journal_command(&self.broker, &prefix, command, *sequence)
            })
            .collect::<Result<Vec<_>>>()?;
        let expected = wit::SynchronizationInput {
            checkpoint,
            subscription: subscription.clone(),
            commands,
        };
        let interface = self.session.world.onlyalpha_provider_broker();
        let resource = definition.lease.with_current(|| {
            self.authority.with_synchronization(&definition.scope, || {
                self.session
                    .instance
                    .call(|store| {
                        interface.broker_session().call_start_synchronize(
                            store,
                            self.session.resource,
                            &expected,
                            Resource::<BrokerReconcile>::new_borrow(grant),
                        )
                    })?
                    .map_err(guest_error)
            })
        })?;
        let operation = OperationResource {
            instance: &mut self.session.instance,
            resource,
        };
        let mut next = wit::StepInput::Next;
        let mut observation_head = expected.checkpoint.observation_length;
        let mut latest = None;
        let mut recorded = Vec::new();
        let steps = u64::from(installation.io_budget.requests) * 4 + 4;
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
                            driver.with_active(&definition.fingerprint, &subscription, |driver| {
                                self.authority.with_synchronization_transport(
                                    &definition.scope,
                                    &subscription,
                                    effect,
                                    || driver.start_read(effect, deadline, limit),
                                )
                            })
                        })
                        .await?;
                    if let (
                        Some(TransportRequest::Http(request)),
                        TransportResult::Http(response),
                    ) = (request, &completion.outcome)
                    {
                        latest = Some((completion.id, request, response.clone()));
                    }
                    next = wit::StepInput::Transport(completion);
                }
                wit::Progress::RecordObservation(id) => {
                    let (_, request, response) = latest
                        .take()
                        .filter(|(expected, _, _)| *expected == id)
                        .ok_or_else(|| failure("WASM_BROKER_OBSERVATION_RELATION"))?;
                    if self
                        .broker
                        .journal_prefix(&self.journal, None)
                        .map_err(broker_error)?
                        != prefix
                    {
                        return Err(failure("WASM_BROKER_SYNCHRONIZATION_CHANGED"));
                    }
                    let receipt = record_observation(
                        &mut self.observations,
                        &definition.fingerprint,
                        prefix.clone(),
                        None,
                        id,
                        request.clone(),
                        response.clone(),
                    )?;
                    if observation_head.checked_add(1) != Some(receipt.sequence) {
                        return Err(failure("WASM_BROKER_SYNCHRONIZATION_CHANGED"));
                    }
                    observation_head = receipt.sequence;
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
                wit::Progress::Done(wit::OperationResult::Synchronized(proof)) => {
                    if latest.is_some()
                        || proof.input != expected
                        || proof.account.venue_account != installation.configuration.venue_account
                        || !proof.account.can_trade
                        || proof.open_orders_evidence.is_empty()
                    {
                        return Err(failure("WASM_BROKER_SYNCHRONIZATION_RELATION"));
                    }
                    let in_operation =
                        |receipt: &Receipt| recorded.iter().any(|row| row.receipt == *receipt);
                    if !in_operation(&proof.account.evidence)
                        || !proof.open_orders_evidence.iter().all(in_operation)
                        || proof.orders.iter().any(|order| {
                            order.trade_evidence.is_empty()
                                || !in_operation(&order.first.evidence)
                                || !in_operation(&order.last.evidence)
                                || !order.trade_evidence.iter().all(in_operation)
                        })
                    {
                        return Err(failure("WASM_BROKER_SYNCHRONIZATION_RECEIPT"));
                    }
                    let evidence = external_fact_evidence(
                        &definition.fingerprint,
                        recorded.iter().map(|row| &row.receipt),
                    )?;
                    self.session
                        .verifier
                        .as_mut()
                        .ok_or_else(|| failure("WASM_BROKER_VERIFIER_REQUIRED"))?
                        .synchronize(expected, recorded, &installation.configuration, &proof)?;
                    return io.with_current_driver(|driver| {
                        driver.with_active(&definition.fingerprint, &subscription, |_| {
                            self.authority.with_synchronization(&definition.scope, || {
                                if self
                                    .broker
                                    .journal_prefix(&self.journal, None)
                                    .map_err(broker_error)?
                                    != prefix
                                    || !self.broker.pending().is_empty()
                                    || self.observations.length(&definition.fingerprint)?
                                        != observation_head
                                {
                                    return Err(failure("WASM_BROKER_SYNCHRONIZATION_CHANGED"));
                                }
                                let additions = verify_orders(
                                    &self.broker,
                                    owner,
                                    &originals,
                                    &proof,
                                    definition.budget.max_output_items,
                                )?;
                                if !additions.is_empty() {
                                    self.broker
                                        .ingest_external_prefix(
                                            &mut self.journal,
                                            &additions,
                                            &evidence,
                                        )
                                        .map_err(broker_error)?;
                                    return Err(failure("WASM_BROKER_SYNCHRONIZATION_PENDING"));
                                }
                                self.broker.set_connection(Connection::Ready);
                                self.broker.set_health(true, true, true);
                                if !self.broker.ready() {
                                    return Err(failure("WASM_BROKER_SYNCHRONIZATION_PENDING"));
                                }
                                self.synchronized = Some(subscription.clone());
                                Ok(())
                            })
                        })
                    });
                }
                _ => return Err(failure("WASM_BROKER_RESULT_CATEGORY")),
            }
        }
        Err(failure("WASM_BROKER_STEP_LIMIT"))
    }
}

fn verify_orders(
    broker: &Broker,
    owner: &impl RuntimeReader,
    originals: &[(BrokerCommand, Option<u64>)],
    proof: &wit::SynchronizationObservation,
    limit: usize,
) -> Result<Vec<Fact>> {
    let changed = || failure("WASM_BROKER_SYNCHRONIZATION_CHANGED");
    let mut additions = Vec::new();
    let mut tracked = BTreeMap::new();
    for (command, sequence) in originals {
        if sequence.is_some() && command.operation() == Operation::Submit {
            tracked.insert(command.id(), command);
        }
    }
    if tracked.len() != proof.orders.len() {
        return Err(changed());
    }
    let mut expected_open = Vec::new();
    for order in &proof.orders {
        let Some(command) = tracked.remove(order.original.id.as_str()) else {
            return Err(changed());
        };
        if broker.command_state(command.id()) != Some(CommandState::Resolved)
            || order.original != project_command(command)?
            || order.first.evidence == order.last.evidence
            || order.first.view != order.last.view
        {
            return Err(changed());
        }
        let view = &order.last.view;
        let local = owner
            .order_view(command)
            .map_err(broker_error)?
            .ok_or_else(|| failure("WASM_BROKER_SYNCHRONIZATION_ORDER"))?
            .record();
        if scope(&view.scope)? != *command.scope()
            || view.order != command.order()
            || view.client != command.client()
            || project_command(command)?.body != wit::CommandBody::Submit(view.original.clone())
            || local["scope"] != command.scope().record()
            || local["order"] != view.order
            || local["client"] != view.client
            || local["venue"] != view.venue_order
            || local["request"] != command.record()["request"]
        {
            return Err(changed());
        }
        if matches!(
            view.status,
            wit::OrderStatus::Accepted | wit::OrderStatus::PartiallyFilled
        ) {
            expected_open.push(view);
        }
        let previous = additions.len();
        for proposed in &order.facts {
            let fact = recovery::fact_from_wit(proposed.clone())?;
            if fact.scope() != *command.scope() || fact.order() != Some(command.order()) {
                return Err(changed());
            }
            if let Some(first) = broker.confirmed_occurrence(&fact).map_err(broker_error)? {
                if !owner
                    .application_receipt(first)
                    .map_err(broker_error)?
                    .is_some_and(|receipt| receipt.matches(first))
                {
                    return Err(changed());
                }
            } else {
                if additions.len() >= limit {
                    return Err(failure("WASM_BROKER_SYNCHRONIZATION_FACT_LIMIT"));
                }
                additions.push(fact);
            }
        }
        if previous == additions.len()
            && (local["filled"] != view.filled || local["status"] != order_status(view.status))
        {
            return Err(changed());
        }
    }
    let mut actual = proof.open_orders.iter().collect::<Vec<_>>();
    expected_open.sort_by(|left, right| left.order.cmp(&right.order));
    actual.sort_by(|left, right| left.order.cmp(&right.order));
    if actual != expected_open {
        return Err(changed());
    }
    Ok(additions)
}

fn order_status(status: wit::OrderStatus) -> &'static str {
    match status {
        wit::OrderStatus::Accepted => "ACCEPTED",
        wit::OrderStatus::PartiallyFilled => "PARTIALLY_FILLED",
        wit::OrderStatus::Filled => "FILLED",
        wit::OrderStatus::Cancelled => "CANCELLED",
        wit::OrderStatus::Rejected => "REJECTED",
        wit::OrderStatus::Expired => "EXPIRED",
    }
}
