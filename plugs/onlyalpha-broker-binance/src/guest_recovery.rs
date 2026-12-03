use super::{guest_command, protocol::*, wit::*};
use onlyalpha_broker::{BrokerCommand, Fact as BrokerFact};
use onlyalpha_broker_binance::{codec, normalize};
use serde_json::Value;
use std::collections::BTreeMap;

fn id_list(cmd: &BrokerCommand, history: &[JournalCommand]) -> Proof<Vec<String>> {
    let mut ids = vec![codec::wire_client(cmd.client())];
    for c in history {
        if c.dispatched_sequence.is_some()
            && c.original.order == cmd.order()
            && c.original.client == cmd.client()
            && matches!(c.original.body, CommandBody::Cancel(_))
        {
            ids.push(codec::cancel_client(
                &guest_command::decode(&c.original).ok_or(Failure::Invalid)?,
            ))
        }
    }
    Ok(ids)
}
struct ObservedOrder {
    first: OrderProof,
    last: OrderProof,
    trades: Vec<Receipt>,
    facts: Vec<BrokerFact>,
    doc: Value,
}
fn observe(
    ledger: &mut Ledger<'_>,
    cmd: &BrokerCommand,
    original: &Command,
    ids: &[String],
    query_client: &str,
    bound: Option<u64>,
) -> Proof<ObservedOrder> {
    let (first_raw, first_doc) = ledger.take(order_query(cmd, query_client, bound)?)?;
    let first_view = normalize::order_view(cmd, bound, ids, &first_doc)?;
    let first = OrderProof {
        evidence: first_raw.receipt.clone(),
        view: order_view(original, cmd, bound, ids, &first_doc)?,
    };
    let before = ledger.position;
    let executions = trades(ledger, cmd, &first_doc)?;
    let trades = ledger.rows[before..ledger.position]
        .iter()
        .map(|r| r.receipt.clone())
        .collect();
    let (last_raw, doc) = ledger.take(order_query(cmd, query_client, bound)?)?;
    let last_view = normalize::order_view(cmd, bound, ids, &doc)?;
    if last_view != first_view
        || doc["updateTime"] != first_doc["updateTime"]
        || doc["clientOrderId"] != first_doc["clientOrderId"]
    {
        return Err(Failure::Invalid);
    }
    let last = OrderProof {
        evidence: last_raw.receipt.clone(),
        view: order_view(original, cmd, bound, ids, &doc)?,
    };
    let facts = normalize::observed_facts(cmd, &doc, &last_view, &executions, last_raw.time)?;
    Ok(ObservedOrder {
        first,
        last,
        trades,
        facts,
        doc,
    })
}
pub(super) fn discovery(
    config: &Configuration,
    c: &Command,
    context: &DiscoveryContext,
    rows: &[Raw],
) -> Proof<Discovery> {
    let command = guest_command::decode(c).ok_or(Failure::Invalid)?;
    let original = match (&c.body, &context.target) {
        (CommandBody::Cancel(_), Some(t)) => t,
        (CommandBody::Submit(_), None) => c,
        _ => return Err(Failure::Invalid),
    };
    let target = guest_command::decode(original).ok_or(Failure::Invalid)?;
    if !matches!(original.body, CommandBody::Submit(_))
        || command.scope().record() != guest_command::scope_record(&config.scope)
        || target.scope() != command.scope()
        || target.order() != command.order()
        || target.client() != command.client()
    {
        return Err(Failure::Invalid);
    }
    let mut ledger = Ledger { rows, position: 0 };
    account(config, &mut ledger)?;
    let mut ids = vec![codec::wire_client(target.client())];
    if matches!(c.body, CommandBody::Cancel(_)) {
        ids.push(codec::cancel_client(&command))
    }
    let bound = venue_number(&target, context.venue_order.as_deref())?;
    let query_client = ids.last().ok_or(Failure::Invalid)?;
    let mut missing = vec![];
    let mut presence = Presence::Inconclusive;
    if let Some(row) = rows.get(ledger.position)
        && row.status == 400
        && row.role == "spot-order"
        && row.params == order_query(&target, query_client, bound)?.params
        && onlyalpha_broker_binance::wire_response::wire_json(&row.bytes)?["code"].as_i64()
            == Some(-2013)
    {
        ledger.position += 1;
    } else {
        let result = observe(&mut ledger, &target, original, &ids, query_client, bound)?;
        if !matches!(c.body, CommandBody::Cancel(_))
            || (result.doc["status"] == "CANCELED"
                && result.doc["clientOrderId"] == codec::cancel_client(&command))
        {
            let mut prior = BTreeMap::new();
            for p in &context.prior {
                if prior.insert(&p.identity, p).is_some() {
                    return Err(Failure::Invalid);
                }
            }
            for row in result.facts {
                match prior.remove(&row.identity().to_owned()) {
                    Some(p) if p.fingerprint != row.fingerprint() => return Err(Failure::Invalid),
                    Some(_) => (),
                    None => missing.push(fact(&config.scope, &row)?),
                }
            }
            if prior.values().any(|p| !p.accepted) {
                return Err(Failure::Invalid);
            }
            presence = Presence::Present(result.last.view)
        }
    }
    if ledger.position != rows.len() {
        return Err(Failure::Invalid);
    }
    Ok(Discovery {
        original: c.clone(),
        journal: context.journal.clone(),
        receipts: ledger.receipts(),
        as_of: rows.last().ok_or(Failure::Invalid)?.receipt.sequence,
        economic_through_ns: None,
        presence,
        facts: missing,
    })
}
pub(super) fn sync(
    config: &Configuration,
    input: &SynchronizationInput,
    rows: &[Raw],
) -> Proof<SynchronizationObservation> {
    let journal = JournalPrefix {
        length: input.checkpoint.journal_length,
        sha256: input.checkpoint.journal_sha256.clone(),
    };
    let originals = originals(&input.commands, &journal, config)?;
    let mut ledger = Ledger { rows, position: 0 };
    let (_, v) = account(config, &mut ledger)?;
    let permissions = v["permissions"]
        .as_array()
        .ok_or(Failure::Invalid)?
        .iter()
        .map(|p| p.as_str().map(str::to_string).ok_or(Failure::Invalid))
        .collect::<Proof<Vec<_>>>()?;
    if v["canTrade"] != true || !permissions.iter().any(|s| s == "SPOT") {
        return Err(Failure::Invalid);
    }
    let account = AccountProof {
        evidence: rows[0].receipt.clone(),
        venue_account: config.venue_account,
        can_trade: true,
        permissions,
    };
    let (raw, open) = ledger.take(Query::new("spot-open-orders", "/api/v3/openOrders", []))?;
    let open_orders_evidence = vec![raw.receipt.clone()];
    let mut open_orders = BTreeMap::new();
    for row in open.as_array().ok_or(Failure::Invalid)? {
        let (original, c, bound) = originals
            .values()
            .find(|(_, c, _)| row["clientOrderId"] == codec::wire_client(c.client()))
            .ok_or(Failure::Invalid)?;
        let view = order_view(original, c, *bound, &id_list(c, &input.commands)?, row)?;
        if !matches!(
            view.status,
            OrderStatus::Accepted | OrderStatus::PartiallyFilled
        ) || open_orders.insert(original.order.clone(), view).is_some()
        {
            return Err(Failure::Invalid);
        }
    }
    let mut orders = vec![];
    for (_, (orig, cmd, bound)) in originals {
        let ids = id_list(&cmd, &input.commands)?;
        let client = if open_orders.contains_key(&orig.order) {
            ids.first()
        } else {
            ids.last()
        }
        .ok_or(Failure::Invalid)?;
        let observed = observe(&mut ledger, &cmd, &orig, &ids, client, bound)?;
        let facts = observed
            .facts
            .iter()
            .map(|f| fact(&config.scope, f))
            .collect::<Proof<_>>()?;
        orders.push(TrackedOrder {
            original: orig,
            first: observed.first,
            trade_evidence: observed.trades,
            last: observed.last,
            facts,
        });
    }
    if ledger.position != rows.len() {
        return Err(Failure::Invalid);
    }
    Ok(SynchronizationObservation {
        input: input.clone(),
        account,
        open_orders_evidence,
        open_orders: open_orders.into_values().collect(),
        orders,
    })
}
