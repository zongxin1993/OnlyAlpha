use super::*;
use crate::broker_verifier::RecordedFrame;
use crate::provider::broker::onlyalpha::provider::authority::BrokerRead;
use recovery::{fact_from_wit, prefix_wit};

struct SubscriptionPoll<'a, J, S, A> {
    gateway: &'a mut WasmBrokerGateway<J, S, A>,
    confirmed: bool,
}

impl<J, S, A> Drop for SubscriptionPoll<'_, J, S, A> {
    fn drop(&mut self) {
        // A cancelled receive may already have consumed an unrecorded venue frame.
        if !self.confirmed {
            self.gateway.subscribed = None;
            self.gateway.synchronized = None;
            self.gateway.broker.set_health(false, false, false);
        }
    }
}

impl<J: Journal, S: BrokerObservationStore, A: BrokerAuthority> WasmBrokerGateway<J, S, A> {
    /// Open and prove an actual authenticated subscription before transferring its stream to the driver.
    pub async fn subscribe(
        &mut self,
        driver: &mut impl BrokerSubscriptionTransport,
        clock: &impl IoClock,
    ) -> Result<ActiveSubscription> {
        let definition = Arc::clone(&self.session.definition);
        let input = ReadRequest::Subscribe;
        if !read::read_capability(&definition.capabilities, &input) {
            return Err(failure("WASM_BROKER_CAPABILITY"));
        }
        let start_prefix = self
            .broker
            .journal_prefix(&self.journal, None)
            .map_err(broker_error)?;
        let start_context = read_context(
            &mut self.broker,
            &self.journal,
            &start_prefix,
            false,
            None,
            definition.budget.max_output_items,
        )?;
        let interface = self.session.world.onlyalpha_provider_broker();
        let grant = self.session.instance.operation_authority()?;
        let resource = definition.lease.with_current(|| {
            self.authority.with_read(&definition.scope, &input, || {
                self.broker.set_health(false, false, false);
                self.subscribed = None;
                self.synchronized = None;
                self.session
                    .instance
                    .call(|store| {
                        interface.broker_session().call_start_read(
                            store,
                            self.session.resource,
                            &input,
                            &start_context,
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
        let installation = &definition.installation;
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
        let mut request_repr = None;
        let mut request_route = None;
        let mut latest = None;
        let mut verified = None;
        for _ in 0..u64::from(installation.io_budget.requests) * 6 + 6 {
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
                    if latest.is_some() || verified.is_some() {
                        return Err(failure("WASM_BROKER_OBSERVATION_MISSING"));
                    }
                    let prefix = self
                        .broker
                        .journal_prefix(&self.journal, None)
                        .map_err(broker_error)?;
                    let (effect, completion) = io
                        .exchange(request, |driver, effect, deadline, limit| {
                            match effect {
                                TransportRequest::Open { .. } if request_repr.is_none() => (),
                                TransportRequest::Receive { .. }
                                | TransportRequest::Send { .. }
                                    if request_repr.is_some() =>
                                {
                                    ()
                                }
                                _ => return Err(failure("WASM_BROKER_SUBSCRIPTION_ROUTE")),
                            }
                            self.authority.with_read_transport(
                                &definition.scope,
                                &input,
                                effect,
                                || driver.start_read(effect, deadline, limit),
                            )
                        })
                        .await?;
                    match (effect, &completion.outcome) {
                        (
                            Some(TransportRequest::Open { route, subscribe }),
                            TransportResult::Opened(_),
                        ) => {
                            request_route = Some(route.key.clone());
                            request_repr = Some(serde_json::json!({"host": route.host,"port": route.port,"path": route.path,
                                "route": route.key, "public_subscribe": subscribe}).to_string());
                        }
                        (Some(TransportRequest::Send { bytes, .. }), TransportResult::Sent) => {
                            let request = request_repr
                                .as_mut()
                                .ok_or_else(|| failure("WASM_BROKER_SUBSCRIPTION_RELATION"))?;
                            request.push_str(&serde_json::json!(bytes).to_string());
                        }
                        (
                            Some(TransportRequest::Receive { stream }),
                            TransportResult::StreamMessage(frame),
                        ) => {
                            if self
                                .broker
                                .journal_prefix(&self.journal, None)
                                .map_err(broker_error)?
                                != prefix
                            {
                                return Err(failure("WASM_BROKER_INGRESS_PREFIX_CHANGED"));
                            }
                            latest = Some((completion.id, prefix, stream, frame.clone()));
                        }
                        _ => (),
                    }
                    next = wit::StepInput::Transport(completion);
                }
                wit::Progress::RecordObservation(id) => {
                    let (_, journal, stream, frame) = latest
                        .take()
                        .filter(|(expected, _, _, _)| *expected == id)
                        .ok_or_else(|| failure("WASM_BROKER_OBSERVATION_RELATION"))?;
                    let request = request_repr
                        .as_deref()
                        .ok_or_else(|| failure("WASM_BROKER_SUBSCRIPTION_RELATION"))?;
                    let receipt = definition.lease.with_current(|| {
                        self.authority.with_read(&definition.scope, &input, || {
                            append_observation(
                                &mut self.observations,
                                &definition.fingerprint,
                                journal.clone(),
                                None,
                                id,
                                BrokerObservationBody::Subscription {
                                    route: request_route.clone().ok_or_else(|| {
                                        failure("WASM_BROKER_SUBSCRIPTION_RELATION")
                                    })?,
                                    request: request.to_owned(),
                                    frame: frame.clone(),
                                },
                            )
                        })
                    })?;
                    if frame.kind != crate::io::FrameKind::Text {
                        return Err(failure("WASM_BROKER_SUBSCRIPTION_FRAME"));
                    }
                    let subscription = io.inspect_stream(stream, |driver, guest| {
                        driver.subscription_candidate(
                            &definition.fingerprint,
                            stream,
                            guest,
                            request,
                            &receipt,
                            &frame,
                        )
                    })?;
                    if subscription.evidence != receipt
                        || subscription.request != request
                        || subscription.epoch != receipt.sequence
                    {
                        return Err(failure("WASM_BROKER_SUBSCRIPTION_RELATION"));
                    }
                    self.session
                        .verifier
                        .as_mut()
                        .ok_or_else(|| failure("WASM_BROKER_VERIFIER_REQUIRED"))?
                        .ingress(
                            installation.configuration.scope.clone(),
                            vec![RecordedFrame {
                                subscription: subscription.clone(),
                                journal: prefix_wit(&journal),
                                commands: Vec::new(),
                                frame,
                                receipt: receipt.clone(),
                            }],
                            &installation.configuration,
                            &wit::ObservedFacts {
                                receipts: vec![receipt.clone()],
                                facts: Vec::new(),
                            },
                        )?;
                    next = wit::StepInput::Recorded(wit::ConfirmedObservation {
                        context: None,
                        request_id: id,
                        receipt,
                    });
                    verified = Some((stream, subscription));
                }
                wit::Progress::Done(wit::OperationResult::Reading(wit::ObservedRead {
                    evidence: wit::ReadProof::Venue(receipts),
                    value: ReadResult::Finished,
                })) => {
                    let Some((stream, subscription)) =
                        verified.filter(|(_, sub)| receipts == [sub.evidence.clone()])
                    else {
                        return Err(failure("WASM_BROKER_SUBSCRIPTION_RELATION"));
                    };
                    io.keep_stream(stream, |driver, guest| {
                        self.authority.with_read(&definition.scope, &input, || {
                            driver.retain_subscription(
                                &definition.fingerprint,
                                stream,
                                guest,
                                &subscription,
                            )
                        })
                    })?;
                    self.subscribed = Some(subscription.clone());
                    return Ok(subscription);
                }
                _ => return Err(failure("WASM_BROKER_RESULT_CATEGORY")),
            }
        }
        Err(failure("WASM_BROKER_STEP_LIMIT"))
    }

    /// Observe an active subscription without granting signature or dispatch authority.
    pub async fn poll_subscription(
        &mut self,
        subscription: &ActiveSubscription,
        driver: &mut impl BrokerSubscriptionTransport,
        clock: &impl IoClock,
    ) -> Result<usize> {
        let definition = &self.session.definition;
        if self.subscribed.as_ref() != Some(subscription) || subscription.epoch == 0 {
            return Err(failure("WASM_BROKER_SUBSCRIPTION_RELATION"));
        }
        definition.lease.with_current(|| {
            self.authority
                .with_read(&definition.scope, &ReadRequest::Poll, || Ok(()))
        })?;
        let mut poll = SubscriptionPoll {
            gateway: self,
            confirmed: false,
        };
        let additions = poll.gateway.poll_bound(subscription, driver, clock).await?;
        poll.confirmed = true;
        Ok(additions)
    }

    async fn poll_bound(
        &mut self,
        subscription: &ActiveSubscription,
        driver: &mut impl BrokerSubscriptionTransport,
        clock: &impl IoClock,
    ) -> Result<usize> {
        let definition = Arc::clone(&self.session.definition);
        let proof = self
            .observations
            .read(&definition.fingerprint, subscription.evidence.sequence)?;
        if proof.binding != definition.fingerprint
            || proof.receipt != subscription.evidence
            || proof.hash() != subscription.evidence.sha256
        {
            return Err(failure("WASM_BROKER_SUBSCRIPTION_RELATION"));
        }
        let BrokerObservationBody::Subscription { route, request, .. } = proof.body else {
            return Err(failure("WASM_BROKER_SUBSCRIPTION_RELATION"));
        };
        if request != subscription.request {
            return Err(failure("WASM_BROKER_SUBSCRIPTION_RELATION"));
        }
        let attachment = driver.with_active(&definition.fingerprint, subscription, |driver| {
            driver.attach(subscription)
        })?;
        if attachment.route != route {
            return Err(failure("WASM_BROKER_SUBSCRIPTION_RELATION"));
        }
        let input = ReadRequest::Poll;
        let start_prefix = self
            .broker
            .journal_prefix(&self.journal, None)
            .map_err(broker_error)?;
        let stream_context = Some((attachment.guest_id, subscription.clone()));
        let start_context = read_context(
            &mut self.broker,
            &self.journal,
            &start_prefix,
            true,
            stream_context.clone(),
            definition.budget.max_output_items,
        )?;
        let interface = self.session.world.onlyalpha_provider_broker();
        let grant = self.session.instance.operation_authority()?;
        let resource = definition.lease.with_current(|| {
            self.authority.with_read(&definition.scope, &input, || {
                self.session
                    .instance
                    .call(|store| {
                        interface.broker_session().call_start_read(
                            store,
                            self.session.resource,
                            &input,
                            &start_context,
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
        let installation = &definition.installation;
        let mut io = OperationIo::open(
            driver,
            clock,
            &installation.routes,
            &installation.queue,
            definition.lease.clone(),
            RouteUse::BrokerRead,
            installation.io_budget,
        )?;
        io.attach_stream(attachment.guest_id, attachment.handle, &attachment.route)?;
        let mut next = wit::StepInput::Next;
        let mut latest = None;
        let mut unreported = Vec::new();
        let mut recorded = Vec::new();
        let mut additions = 0usize;
        for _ in 0..u64::from(installation.io_budget.requests) * 6 + 6 {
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
                    if latest.is_some() || !unreported.is_empty() {
                        return Err(failure("WASM_BROKER_OBSERVATION_MISSING"));
                    }
                    let prefix = self
                        .broker
                        .journal_prefix(&self.journal, None)
                        .map_err(broker_error)?;
                    let (request, completion) = io.exchange(request, |driver, effect, deadline, limit| {
                        if !matches!(effect, TransportRequest::Receive { stream } if *stream == attachment.handle)
                        { return Err(failure("WASM_BROKER_SUBSCRIPTION_RELATION")); }
                        driver.with_active(&definition.fingerprint, subscription, |driver| {
                            self.authority.with_read_transport(&definition.scope, &input, effect, || driver.start_read(effect, deadline, limit))
                        })
                    }).await?;
                    if matches!(
                        completion.outcome,
                        TransportResult::StreamEnded | TransportResult::Failed(_)
                    ) {
                        return Err(failure("WASM_BROKER_SUBSCRIPTION_ENDED"));
                    }
                    if let (
                        Some(TransportRequest::Receive { .. }),
                        TransportResult::StreamMessage(frame),
                    ) = (request, &completion.outcome)
                    {
                        io.with_current_driver(|driver| {
                            driver.with_active(&definition.fingerprint, subscription, |_| Ok(()))
                        })?;
                        if self
                            .broker
                            .journal_prefix(&self.journal, None)
                            .map_err(broker_error)?
                            != prefix
                        {
                            return Err(failure("WASM_BROKER_INGRESS_PREFIX_CHANGED"));
                        }
                        latest = Some((completion.id, prefix, frame.clone()));
                    }
                    next = wit::StepInput::Transport(completion);
                }
                wit::Progress::RecordObservation(id) => {
                    let (_, prefix, frame) = latest
                        .take()
                        .filter(|(expected, _, _)| *expected == id)
                        .ok_or_else(|| failure("WASM_BROKER_OBSERVATION_RELATION"))?;
                    let receipt = io.with_current_driver(|driver| {
                        driver.with_active(&definition.fingerprint, subscription, |_| {
                            self.authority.with_read(&definition.scope, &input, || {
                                append_observation(
                                    &mut self.observations,
                                    &definition.fingerprint,
                                    prefix.clone(),
                                    None,
                                    id,
                                    BrokerObservationBody::Frame {
                                        subscription: subscription.clone(),
                                        frame: frame.clone(),
                                    },
                                )
                            })
                        })
                    })?;
                    let frame_context = read_context(
                        &mut self.broker,
                        &self.journal,
                        &prefix,
                        true,
                        stream_context.clone(),
                        definition.budget.max_output_items,
                    )?;
                    unreported.push((
                        prefix.clone(),
                        RecordedFrame {
                            subscription: subscription.clone(),
                            journal: prefix_wit(&prefix),
                            commands: frame_context.commands.clone(),
                            frame,
                            receipt: receipt.clone(),
                        },
                    ));
                    recorded.push(receipt.clone());
                    next = wit::StepInput::Recorded(wit::ConfirmedObservation {
                        context: Some(frame_context),
                        request_id: id,
                        receipt,
                    });
                }
                wit::Progress::Facts(observed) => {
                    let Some((prefix, _)) = unreported.first() else {
                        return Err(failure("WASM_BROKER_INGRESS_RECEIPT"));
                    };
                    if latest.is_some()
                        || !observed
                            .receipts
                            .iter()
                            .eq(unreported.iter().map(|(_, row)| &row.receipt))
                        || (!observed.facts.is_empty()
                            && unreported
                                .iter()
                                .any(|(_, row)| row.frame.kind != crate::io::FrameKind::Text))
                    {
                        return Err(failure("WASM_BROKER_INGRESS_RECEIPT"));
                    }
                    let prefix = prefix.clone();
                    let evidence =
                        external_fact_evidence(&definition.fingerprint, &observed.receipts)?;
                    let frames = std::mem::take(&mut unreported)
                        .into_iter()
                        .map(|(_, row)| row)
                        .collect();
                    self.session
                        .verifier
                        .as_mut()
                        .ok_or_else(|| failure("WASM_BROKER_VERIFIER_REQUIRED"))?
                        .ingress(
                            installation.configuration.scope.clone(),
                            frames,
                            &installation.configuration,
                            &observed,
                        )?;
                    let facts = observed
                        .facts
                        .into_iter()
                        .map(fact_from_wit)
                        .collect::<Result<Vec<_>>>()?;
                    io.with_current_driver(|driver| {
                        driver.with_active(&definition.fingerprint, subscription, |_| {
                            self.authority.with_read(&definition.scope, &input, || {
                                for fact in &facts {
                                    verify_fact_prefix(
                                        &mut self.broker,
                                        &self.journal,
                                        &definition.scope,
                                        fact,
                                        &prefix,
                                        definition.budget.max_output_items,
                                    )?;
                                }
                                if !facts.is_empty() {
                                    self.broker
                                        .ingest_external_prefix(
                                            &mut self.journal,
                                            &facts,
                                            &evidence,
                                        )
                                        .map_err(broker_error)?;
                                }
                                Ok(())
                            })
                        })
                    })?;
                    additions += facts.len();
                    next = wit::StepInput::Next;
                }
                wit::Progress::Done(wit::OperationResult::Reading(wit::ObservedRead {
                    value: wit::ReadResult::Finished,
                    evidence,
                })) => {
                    if recorded.is_empty()
                        || latest.is_some()
                        || !unreported.is_empty()
                        || !matches!(evidence, wit::ReadProof::Venue(receipts) if receipts == recorded)
                    {
                        return Err(failure("WASM_BROKER_INGRESS_RECEIPT"));
                    }
                    io.with_current_driver(|driver| {
                        driver.with_active(&definition.fingerprint, subscription, |_| Ok(()))
                    })?;
                    return Ok(additions);
                }
                _ => return Err(failure("WASM_BROKER_RESULT_CATEGORY")),
            }
        }
        Err(failure("WASM_BROKER_STEP_LIMIT"))
    }
}

pub(super) fn verify_fact_prefix(
    broker: &mut Broker,
    journal: &impl Journal,
    scope: &Scope,
    fact: &Fact,
    prefix: &JournalPrefix,
    limit: usize,
) -> Result<()> {
    if fact.scope() != *scope {
        return Err(failure("WASM_BROKER_INGRESS_SCOPE"));
    }
    if let Some(order) = fact.order() {
        let commands = broker
            .commands_at(journal, prefix, limit)
            .map_err(broker_error)?;
        if !commands.iter().any(|(command, position)| {
            command.order() == order
                && command.operation() == Operation::Submit
                && position.is_some()
        }) {
            return Err(failure("WASM_BROKER_INGRESS_UNDISPATCHED"));
        }
    }
    Ok(())
}
