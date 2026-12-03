//! Decode confirmed Spot REST observations against the frozen operation and venue account.
use super::{guest_command, wit::*};
use onlyalpha_broker::BrokerCommand;
use onlyalpha_broker_binance::{codec, normalize as n, wire_response};
use onlyalpha_domain::{base::OnlyDomainModel, value::OnlyCurrency};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Query {
    pub role: &'static str,
    pub path: &'static str,
    pub params: BTreeMap<String, String>,
}
impl Query {
    pub(super) fn new(
        role: &'static str,
        path: &'static str,
        params: impl IntoIterator<Item = (&'static str, String)>,
    ) -> Self {
        Self {
            role,
            path,
            params: params
                .into_iter()
                .map(|(k, v)| (k.to_string(), v))
                .collect(),
        }
    }
}
pub(super) struct Raw {
    pub role: String,
    pub params: BTreeMap<String, String>,
    pub status: u16,
    pub time: i64,
    pub bytes: Vec<u8>,
    pub receipt: Receipt,
}
pub(super) enum Failure {
    Need(Query),
    Invalid,
}
impl From<onlyalpha_broker::Error> for Failure {
    fn from(_: onlyalpha_broker::Error) -> Self {
        Self::Invalid
    }
}
pub(super) type Proof<T> = Result<T, Failure>;
pub(super) struct Ledger<'a> {
    pub rows: &'a [Raw],
    pub position: usize,
}
impl<'a> Ledger<'a> {
    pub(super) fn take(&mut self, query: Query) -> Proof<(&'a Raw, Value)> {
        let Some(row) = self.rows.get(self.position) else {
            return Err(Failure::Need(query));
        };
        if row.role != query.role || row.params != query.params || row.time < 0 || row.status != 200
        {
            return Err(Failure::Invalid);
        }
        self.position += 1;
        Ok((row, wire_response::wire_json(&row.bytes)?))
    }
    pub(super) fn receipts(&self) -> Vec<Receipt> {
        self.rows[..self.position]
            .iter()
            .map(|r| r.receipt.clone())
            .collect()
    }
}
pub(super) fn currencies(config: &Configuration) -> Proof<BTreeMap<String, OnlyCurrency>> {
    let mut out = BTreeMap::new();
    for c in &config.currencies {
        let record = json!({"schema_version":1,"code":c.code,"precision":c.precision,"currency_type":c.kind});
        let currency = OnlyCurrency::from_record(&record).map_err(|_| Failure::Invalid)?;
        if currency.to_record() != record || out.insert(c.code.clone(), currency).is_some() {
            return Err(Failure::Invalid);
        }
    }
    Ok(out)
}
pub(super) fn account(config: &Configuration, ledger: &mut Ledger<'_>) -> Proof<(i64, Value)> {
    let (raw, value) = ledger.take(Query::new(
        "spot-account",
        "/api/v3/account",
        [("omitZeroBalances", "false".into())],
    ))?;
    if value["uid"].as_u64() != Some(config.venue_account)
        || value["accountType"] != "SPOT"
        || !value["canTrade"].is_boolean()
        || !value["balances"].is_array()
    {
        return Err(Failure::Invalid);
    }
    Ok((raw.time, value))
}
pub(super) fn balance_snapshots(
    config: &Configuration,
    rows: &Value,
    time: i64,
    stream: bool,
) -> Proof<Vec<Snapshot>> {
    let scope = onlyalpha_broker::Scope::decode(&guest_command::scope_record(&config.scope))?;
    n::balances(&scope, &currencies(config)?, rows, time, stream)?
        .into_iter()
        .map(|snapshot| {
            let record = snapshot.record();
            let fields = &record["payload"];
            let currency = config
                .currencies
                .iter()
                .find(|c| fields["currency"]["code"] == c.code)
                .ok_or(Failure::Invalid)?;
            let money = |key: &str| -> Proof<Money> {
                Ok(Money {
                    currency: currency.clone(),
                    value: string(&fields[key]["amount"])?,
                })
            };
            Ok(Snapshot {
                scope: config.scope.clone(),
                sequence: "0".into(),
                at_ns: time.to_string(),
                body: SnapshotBody::Balance(Balance {
                    currency: currency.clone(),
                    ledger: money("ledger_cash")?,
                    available: money("trade_available_cash")?,
                    reserved: money("order_reserved_cash")?,
                }),
            })
        })
        .collect()
}
fn string(v: &Value) -> Proof<String> {
    v.as_str().map(str::to_owned).ok_or(Failure::Invalid)
}
pub(super) fn venue_number(command: &BrokerCommand, venue: Option<&str>) -> Proof<Option<u64>> {
    let symbol = codec::symbol(command)?;
    venue
        .map(|id| codec::venue_number(&symbol, id).ok_or(Failure::Invalid))
        .transpose()
}
pub(super) fn originals(
    commands: &[JournalCommand],
    journal: &JournalPrefix,
    config: &Configuration,
) -> Proof<BTreeMap<String, (Command, BrokerCommand, Option<u64>)>> {
    let mut orders = BTreeMap::new();
    let mut clients = BTreeSet::new();
    for row in commands {
        let Some(at) = row.dispatched_sequence else {
            continue;
        };
        if at == 0 || at > journal.length {
            return Err(Failure::Invalid);
        }
        let cmd = guest_command::decode(&row.original).ok_or(Failure::Invalid)?;
        if cmd.scope().record() != guest_command::scope_record(&config.scope) {
            return Err(Failure::Invalid);
        }
        let bound = if matches!(row.original.body, CommandBody::Submit(_)) {
            venue_number(&cmd, row.venue_order.as_deref())?
        } else {
            None
        };
        if matches!(row.original.body, CommandBody::Submit(_))
            && (!clients.insert(codec::wire_client(cmd.client()))
                || orders
                    .insert(cmd.order().to_owned(), (row.original.clone(), cmd, bound))
                    .is_some())
        {
            return Err(Failure::Invalid);
        }
    }
    Ok(orders)
}
pub(super) fn order_view(
    original: &Command,
    cmd: &BrokerCommand,
    bound: Option<u64>,
    clients: &[String],
    doc: &Value,
) -> Proof<OrderView> {
    let projected = n::order_view(cmd, bound, clients, doc)?.record();
    let CommandBody::Submit(request) = &original.body else {
        return Err(Failure::Invalid);
    };
    Ok(OrderView {
        scope: original.scope.clone(),
        order: original.order.clone(),
        client: original.client.clone(),
        original: request.clone(),
        filled: string(&projected["filled"])?,
        venue_order: string(&projected["venue"])?,
        status: match projected["status"].as_str() {
            Some("ACCEPTED") => OrderStatus::Accepted,
            Some("PARTIALLY_FILLED") => OrderStatus::PartiallyFilled,
            Some("FILLED") => OrderStatus::Filled,
            Some("CANCELLED") => OrderStatus::Cancelled,
            Some("EXPIRED") => OrderStatus::Expired,
            Some("REJECTED") => OrderStatus::Rejected,
            _ => return Err(Failure::Invalid),
        },
    })
}
pub(super) fn order_query(cmd: &BrokerCommand, client: &str, bound: Option<u64>) -> Proof<Query> {
    let selector = match bound {
        Some(id) => ("orderId", id.to_string()),
        None => ("origClientOrderId", client.to_owned()),
    };
    Ok(Query::new(
        "spot-order",
        "/api/v3/order",
        [("symbol", codec::symbol(cmd)?), selector],
    ))
}
pub(super) fn trades(
    ledger: &mut Ledger<'_>,
    cmd: &BrokerCommand,
    doc: &Value,
) -> Proof<Vec<Value>> {
    let venue = doc["orderId"].as_u64().ok_or(Failure::Invalid)?;
    let mut pages = n::TradePages::new(
        cmd,
        venue,
        doc["executedQty"].as_str().ok_or(Failure::Invalid)?,
        1000,
    )?;
    loop {
        let (_, v) = ledger.take(Query::new(
            "spot-trades",
            "/api/v3/myTrades",
            [
                ("symbol", codec::symbol(cmd)?),
                ("orderId", venue.to_string()),
                ("fromId", pages.cursor().to_string()),
                ("limit", "1000".into()),
            ],
        ))?;
        if pages.push(&v)? {
            return Ok(pages.rows);
        }
    }
}
pub(super) fn fact(scope: &Scope, value: &onlyalpha_broker::Fact) -> Proof<Fact> {
    let record = value.record();
    let p = &record["payload"];
    let terminal = || -> Proof<TerminalOrder> {
        Ok(TerminalOrder {
            order: string(&p["order"])?,
            venue_order: p["venue"].as_str().map(str::to_owned),
            reason: string(&p["reason"])?,
        })
    };
    let body = match record["kind"].as_str() {
        Some("ACCEPTED") => FactBody::Accepted(AcceptedOrder {
            order: string(&p["order"])?,
            venue_order: string(&p["venue"])?,
        }),
        Some("CANCELLED") => FactBody::Cancelled(terminal()?),
        Some("REJECTED") => FactBody::Rejected(terminal()?),
        Some("EXPIRED") => FactBody::Expired(terminal()?),
        Some("TRADE") => {
            let f = &p["fill"];
            let amount = |key: &str| -> Proof<(String, u8)> {
                Ok((
                    string(&f[key]["value"])?,
                    u8::try_from(f[key]["precision"].as_u64().ok_or(Failure::Invalid)?)
                        .map_err(|_| Failure::Invalid)?,
                ))
            };
            FactBody::Trade(Fill {
                trade: string(&f["trade_id"]["value"])?,
                order: string(&p["order"])?,
                venue_trade: Some(string(&f["venue_trade_id"]["value"])?),
                venue_order: Some(string(&f["venue_order_id"]["value"])?),
                price: amount("price")?,
                quantity: amount("quantity")?,
                event_ns: f["ts_event"]["unix_nanos"].to_string(),
                init_ns: f["ts_init"]["unix_nanos"].to_string(),
                liquidity: string(&f["liquidity_side"])?,
                external_sequence: Some(f["external_sequence"].to_string()),
                external_id: Some(string(&f["external_event_id"])?),
                metadata: vec![],
                reference_price: None,
            })
        }
        _ => return Err(Failure::Invalid),
    };
    Ok(Fact {
        scope: scope.clone(),
        session: string(&record["session"])?,
        update_id: string(&record["update_id"])?,
        source_sequence: None,
        event_ns: record["ts_event"].to_string(),
        init_ns: record["ts_init"].to_string(),
        correlation: string(&record["correlation"])?,
        causation: string(&record["causation"])?,
        quality: record["quality"]
            .as_array()
            .ok_or(Failure::Invalid)?
            .iter()
            .map(string)
            .collect::<Proof<_>>()?,
        body,
    })
}
pub(super) fn read(
    config: &Configuration,
    request: &ReadRequest,
    context: &ReadContext,
    rows: &[Raw],
) -> Proof<ObservedRead> {
    let mut ledger = Ledger { rows, position: 0 };
    let mut proof = None;
    let result = match request {
        ReadRequest::Disconnect => {
            proof = Some(ReadProof::LocalState);
            ReadResult::Connection(Connection::Disconnected)
        }
        ReadRequest::Connect => {
            let (_, value) = ledger.take(Query::new("spot-ping", "/api/v3/ping", []))?;
            if value != json!({}) {
                return Err(Failure::Invalid);
            }
            ReadResult::Connection(Connection::Connected)
        }
        ReadRequest::Authenticate | ReadRequest::Balances | ReadRequest::Positions => {
            let (time, v) = account(config, &mut ledger)?;
            match request {
                ReadRequest::Authenticate => ReadResult::Connection(Connection::Connected),
                ReadRequest::Positions => ReadResult::Snapshots(vec![]),
                _ => ReadResult::Snapshots(balance_snapshots(config, &v["balances"], time, false)?),
            }
        }
        ReadRequest::Orders(_) | ReadRequest::Trades(None) | ReadRequest::FeeEvidence(_) => {
            if context.commands.iter().any(|row| {
                matches!(row.original.body, CommandBody::Submit(_))
                    && row.dispatched_sequence.is_none()
                    && match request {
                        ReadRequest::Orders(false) | ReadRequest::Trades(None) => true,
                        ReadRequest::FeeEvidence(order) => row.original.order == *order,
                        _ => false,
                    }
            }) {
                return Err(Failure::Invalid);
            }
            let originals = originals(&context.commands, &context.journal, config)?;
            let no_submits = originals.is_empty()
                && context
                    .commands
                    .iter()
                    .all(|r| !matches!(r.original.body, CommandBody::Submit(_)));
            if no_submits
                && matches!(
                    request,
                    ReadRequest::Orders(false) | ReadRequest::Trades(None)
                )
            {
                proof = Some(ReadProof::NoTrackedSubmits(context.journal.clone()));
                if matches!(request, ReadRequest::Trades(None)) {
                    ReadResult::TradeQuery(vec![])
                } else {
                    ReadResult::Orders(vec![])
                }
            } else {
                account(config, &mut ledger)?;
                let clients = |cmd: &BrokerCommand| -> Proof<Vec<String>> {
                    let mut ids = vec![codec::wire_client(cmd.client())];
                    for logged in &context.commands {
                        if logged.dispatched_sequence.is_some()
                            && logged.original.order == cmd.order()
                            && logged.original.client == cmd.client()
                            && matches!(logged.original.body, CommandBody::Cancel(_))
                        {
                            ids.push(codec::cancel_client(
                                &guest_command::decode(&logged.original).ok_or(Failure::Invalid)?,
                            ))
                        }
                    }
                    Ok(ids)
                };
                if matches!(request, ReadRequest::Orders(true)) {
                    let (_, doc) =
                        ledger.take(Query::new("spot-open-orders", "/api/v3/openOrders", []))?;
                    let mut sorted = BTreeMap::new();
                    for row in doc.as_array().ok_or(Failure::Invalid)? {
                        let (original, cmd, bound) = originals
                            .values()
                            .find(|(_, c, _)| {
                                row["clientOrderId"] == codec::wire_client(c.client())
                            })
                            .ok_or(Failure::Invalid)?;
                        let view = order_view(original, cmd, *bound, &clients(cmd)?, row)?;
                        if !matches!(
                            view.status,
                            OrderStatus::Accepted | OrderStatus::PartiallyFilled
                        ) || sorted.insert(original.order.clone(), view).is_some()
                        {
                            return Err(Failure::Invalid);
                        }
                    }
                    ReadResult::Orders(sorted.into_values().collect())
                } else {
                    let mut views = vec![];
                    let mut facts = vec![];
                    let mut fees = vec![];
                    if let ReadRequest::FeeEvidence(id) = request
                        && !originals.contains_key(id)
                    {
                        return Err(Failure::Invalid);
                    }
                    for (order, (original, cmd, bound)) in originals {
                        if matches!(request,ReadRequest::FeeEvidence(id) if id!=&order) {
                            continue;
                        }
                        let (raw, v) = ledger.take(order_query(
                            &cmd,
                            &codec::wire_client(cmd.client()),
                            bound,
                        )?)?;
                        views.push(order_view(&original, &cmd, bound, &clients(&cmd)?, &v)?);
                        if matches!(request, ReadRequest::Orders(_)) {
                            continue;
                        }
                        for row in trades(&mut ledger, &cmd, &v)? {
                            if matches!(request, ReadRequest::Trades(_)) {
                                let prov = n::Provenance {
                                    session: "rest",
                                    received: raw.time,
                                    source: "binance-query",
                                };
                                facts
                                    .push(fact(&config.scope, &n::trade_fact(&cmd, &row, &prov)?)?);
                            } else {
                                let e = n::fee_evidence(&cmd, &row, &currencies(config)?)?;
                                let currency = config
                                    .currencies
                                    .iter()
                                    .find(|c| e["scope"]["currency"] == c.code)
                                    .ok_or(Failure::Invalid)?;
                                fees.push(FeeEvidence {
                                    evidence_id: string(&e["id"])?,
                                    reference: string(&e["reference"])?,
                                    revision: 1,
                                    venue_trade: string(&e["scope"]["id"])?,
                                    broker: config.scope.gateway.clone(),
                                    account: config.scope.account.clone(),
                                    total_commission: Money {
                                        value: string(&e["total"])?,
                                        currency: currency.clone(),
                                    },
                                });
                            }
                        }
                    }
                    match request {
                        ReadRequest::Orders(_) => ReadResult::Orders(views),
                        ReadRequest::Trades(_) => ReadResult::TradeQuery(facts),
                        _ => ReadResult::Fees(fees),
                    }
                }
            }
        }
        _ => return Err(Failure::Invalid),
    };
    if ledger.position != rows.len() {
        return Err(Failure::Invalid);
    }
    Ok(ObservedRead {
        evidence: proof.unwrap_or_else(|| ReadProof::Venue(ledger.receipts())),
        value: result,
    })
}
