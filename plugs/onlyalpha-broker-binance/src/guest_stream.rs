use super::{guest_command, protocol::*, wit::*};
use onlyalpha_broker_binance::{codec, normalize as n, wire_response};
use serde_json::{Value, json};

pub(super) const SUBSCRIBE: &[u8] =
    br#"{"id":"spot-user-stream","method":"userDataStream.subscribe.signature"}"#;
pub(super) fn validate_subscription(
    config: &Configuration,
    request: &str,
    bytes: &[u8],
) -> Proof<u64> {
    let host = match config.environment {
        Environment::SpotTestnet => "ws-api.testnet.binance.vision",
        Environment::Live => "ws-api.binance.com",
    };
    let request = wire_response::wire_json(request.as_bytes())?;
    if request
        != json!({"host":host,"port":443,"path":"/ws-api/v3","route":"spot-user-stream","public_subscribe":SUBSCRIBE})
    {
        return Err(Failure::Invalid);
    }
    Ok(n::subscription_id(
        "spot-user-stream",
        &wire_response::wire_json(bytes)?,
    )?)
}
pub(super) fn frame(
    config: &Configuration,
    sub: u64,
    epoch: u64,
    journal: &JournalPrefix,
    commands: &[JournalCommand],
    time: i64,
    bytes: &[u8],
) -> Proof<Fact> {
    if epoch == 0 || time < 0 {
        return Err(Failure::Invalid);
    }
    let doc = wire_response::wire_json(bytes)?;
    let event = n::subscription_event(sub, &doc)?;
    let event_time = n::ns(&event["E"])?;
    let session = format!("ws-{epoch}");
    let prov = n::Provenance {
        session: &session,
        received: time,
        source: "binance-stream",
    };
    if event["e"] == "outboundAccountPosition" {
        let snapshots = balance_snapshots(config, &event["B"], event_time, true)?;
        let scope = onlyalpha_broker::Scope::decode(&guest_command::scope_record(&config.scope))?;
        let canonical = n::balances(&scope, &currencies(config)?, &event["B"], event_time, true)?;
        let payload = Value::Array(canonical.into_iter().map(|s| s.record()).collect());
        let row = prov
            .fact(&scope, "balances", "BALANCES", event_time, payload)?
            .record();
        return Ok(Fact {
            scope: config.scope.clone(),
            session,
            update_id: row["update_id"].as_str().ok_or(Failure::Invalid)?.into(),
            source_sequence: None,
            event_ns: event_time.to_string(),
            init_ns: time.max(event_time).to_string(),
            correlation: "balances".into(),
            causation: "binance-stream".into(),
            quality: row["quality"]
                .as_array()
                .ok_or(Failure::Invalid)?
                .iter()
                .map(|v| v.as_str().map(str::to_owned).ok_or(Failure::Invalid))
                .collect::<Proof<_>>()?,
            body: FactBody::Balances(snapshots),
        });
    }
    let client = if event["x"] == "CANCELED" {
        event["C"]
            .as_str()
            .filter(|s| !s.is_empty())
            .or_else(|| event["c"].as_str())
    } else {
        event["c"].as_str()
    }
    .ok_or(Failure::Invalid)?;
    let registry = originals(commands, journal, config)?;
    let (_, original, bound) = registry
        .values()
        .find(|(_, c, _)| codec::wire_client(c.client()) == client)
        .ok_or(Failure::Invalid)?;
    let (derived, id) = n::execution_report(original, event, event_time, &prov)?;
    if bound.is_some_and(|n| n != id) {
        return Err(Failure::Invalid);
    }
    fact(&config.scope, &derived)
}
pub(super) fn replay_frame(
    config: &Configuration,
    subscription: u64,
    epoch: u64,
    prefix: &JournalPrefix,
    commands: &[JournalCommand],
    received: i64,
    bytes: &[u8],
) -> Proof<Option<Fact>> {
    if epoch == 0 || received < 0 {
        return Err(Failure::Invalid);
    }
    let doc = wire_response::wire_json(bytes)?;
    if n::terminated_subscription(subscription, &doc)? {
        return Ok(None);
    }
    frame(
        config,
        subscription,
        epoch,
        prefix,
        commands,
        received,
        bytes,
    )
    .map(Some)
}
pub(super) fn replay(config: &Configuration, batch: &ReplayBatch) -> Proof<ObservedFacts> {
    let mut facts = vec![];
    let mut receipts = vec![];
    if batch.observations.len() != batch.journal_prefixes.len() {
        return Err(Failure::Invalid);
    }
    let mut previous = batch.preceding_observation.clone();
    for (row, prefix) in batch.observations.iter().zip(&batch.journal_prefixes) {
        let prior = previous.as_ref().map_or(0, |r| r.sequence);
        if row.binding != batch.frozen.binding
            || row.sequence != prior.checked_add(1).ok_or(Failure::Invalid)?
            || row.sequence > batch.frozen.observation_length
            || row.previous
                != previous
                    .as_ref()
                    .map_or_else(|| "0".repeat(64), |r| r.sha256.clone())
            || prefix.length > batch.frozen.journal_length
        {
            return Err(Failure::Invalid);
        }
        let receipt = Receipt {
            sequence: row.sequence,
            sha256: row.sha.clone(),
        };
        match &row.action {
            ObservedAction::Websocket(s) => {
                if s.epoch >= row.sequence
                    || s.journal.length != prefix.length
                    || s.journal.sha256 != prefix.sha256
                {
                    return Err(Failure::Invalid);
                }
                let commands = batch
                    .commands
                    .iter()
                    .filter(|c| c.dispatched_sequence.is_some_and(|at| at <= prefix.length))
                    .cloned()
                    .collect::<Vec<_>>();
                facts.extend(replay_frame(
                    config,
                    s.subscription,
                    s.epoch,
                    prefix,
                    &commands,
                    row.at_ns,
                    &row.bytes,
                )?);
                receipts.push(receipt.clone())
            }
            ObservedAction::Subscription(request) => {
                validate_subscription(config, request, &row.bytes)?;
            }
            ObservedAction::Rest(_) => (),
        }
        previous = Some(receipt)
    }
    if batch.final_batch
        && previous.as_ref().map_or(0, |r| r.sequence) != batch.frozen.observation_length
    {
        return Err(Failure::Invalid);
    }
    if batch.final_batch
        && previous
            .as_ref()
            .is_some_and(|r| r.sha256 != batch.frozen.observation_sha256)
    {
        return Err(Failure::Invalid);
    }
    Ok(ObservedFacts { facts, receipts })
}
