use bigdecimal::{BigDecimal as D, Zero};
use num_bigint::BigInt;
use onlyalpha_domain::{
    base::OnlyDomainModel,
    execution_history::{HistoryError, ReceiptIndex},
    identifiers::{OnlyIdentifier, OnlyInstrumentId},
    numeric::OnlyDecimal,
    time::OnlyTradingDay,
};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    str::FromStr,
    sync::Arc,
};
pub(crate) type Decimal = D;
pub(crate) const MAX_COMMANDS: usize = 4096;
pub(crate) const MAX_CHECKPOINT: usize = 32 * 1024 * 1024;
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(pub String);
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Error {}
impl From<onlyalpha_domain::errors::OnlyDomainError> for Error {
    fn from(e: onlyalpha_domain::errors::OnlyDomainError) -> Self {
        Self(e.to_string())
    }
}
impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Self(e.to_string())
    }
}
pub(crate) fn err(s: &str) -> Error {
    Error(s.into())
}
pub fn digest(b: &[u8]) -> String {
    Sha256::digest(b)
        .iter()
        .map(|x| format!("{x:02x}"))
        .collect()
}
pub(crate) fn hash(v: &Value) -> String {
    digest(&onlyalpha_json::compact_bytes(v))
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Applied,
    Duplicate,
    Conflict,
    Stale,
}
#[derive(Debug, Clone)]
pub struct Outcome {
    pub status: Status,
    pub fact: Option<Value>,
}
pub(crate) fn outcome(status: Status) -> Outcome {
    Outcome { status, fact: None }
}
pub(crate) fn row<'a>(v: &'a Value, fields: &[&str]) -> Result<&'a Map<String, Value>, Error> {
    let r = v.as_object().ok_or_else(|| err("LEDGER_RECORD_REQUIRED"))?;
    if r.get("schema_version").and_then(Value::as_u64) != Some(1)
        || r.len() != fields.len() + 1
        || fields.iter().any(|f| !r.contains_key(*f))
    {
        return Err(err("LEDGER_FIELDS_INVALID"));
    }
    Ok(r)
}
pub(crate) fn text(v: &Value) -> Result<&str, Error> {
    v.as_str()
        .filter(|s| !s.is_empty() && s.len() <= 256)
        .ok_or_else(|| err("LEDGER_TEXT_INVALID"))
}
pub(crate) fn id(v: &Value) -> Result<String, Error> {
    let s = text(v)?;
    if OnlyIdentifier::new(s)?.value() != s {
        return Err(err("LEDGER_ID_NONCANONICAL"));
    }
    Ok(s.into())
}
pub(crate) fn fingerprint(v: &Value) -> Result<(), Error> {
    let s = text(v)?;
    if s.len() != 64
        || !s
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(err("LEDGER_FINGERPRINT_INVALID"));
    }
    Ok(())
}
pub(crate) fn uint(v: &Value) -> Result<u64, Error> {
    v.as_u64().ok_or_else(|| err("LEDGER_UNSIGNED_REQUIRED"))
}
pub(crate) fn boolean(v: &Value) -> Result<bool, Error> {
    v.as_bool().ok_or_else(|| err("LEDGER_BOOL_REQUIRED"))
}
pub(crate) fn time(v: &Value) -> Result<BigInt, Error> {
    let s = v.to_string();
    if !v.is_number() || s.len() > 40 {
        return Err(err("LEDGER_TIME_INVALID"));
    }
    s.parse().map_err(|_| err("LEDGER_TIME_INVALID"))
}
pub(crate) fn money(v: &Value, p: u8) -> Result<D, Error> {
    let s = text(v)?;
    let n: OnlyDecimal = s.parse()?;
    let d = D::from_str(&n.to_string()).map_err(|_| err("LEDGER_DECIMAL_INVALID"))?;
    let (_, scale) = d.as_bigint_and_exponent();
    if scale > i64::from(p) || scale < -64 {
        return Err(err("LEDGER_MONEY_BOUND_OR_PRECISION"));
    }
    let canonical = d.with_scale(i64::from(p));
    if canonical
        .as_bigint_and_exponent()
        .0
        .to_string()
        .trim_start_matches('-')
        .len()
        > 128
    {
        return Err(err("LEDGER_MONEY_BOUND_OR_PRECISION"));
    }
    Ok(canonical)
}
pub(crate) fn nonnegative(v: &Value, p: u8) -> Result<D, Error> {
    let n = money(v, p)?;
    if n < D::zero() {
        return Err(err("LEDGER_NEGATIVE_AMOUNT"));
    }
    Ok(n)
}
pub(crate) fn analytical(v: &Value) -> Result<D, Error> {
    let s = v
        .as_str()
        .filter(|s| s.len() <= 1100)
        .ok_or_else(|| err("LEDGER_ANALYTICAL_INPUT"))?;
    let raw = D::from_str(s).map_err(|_| err("LEDGER_ANALYTICAL_INPUT"))?;
    let (c, scale) = raw.as_bigint_and_exponent();
    if c.to_string().len() > 1024 || !(-512..=512).contains(&scale) {
        return Err(err("LEDGER_ANALYTICAL_BOUND"));
    }
    let n: OnlyDecimal = s.parse()?;
    let d = D::from_str(&n.to_string()).map_err(|_| err("LEDGER_ANALYTICAL_INPUT"))?;
    let (c, scale) = d.as_bigint_and_exponent();
    if c.to_string().len() > 1024 || !(-512..=512).contains(&scale) {
        return Err(err("LEDGER_ANALYTICAL_BOUND"));
    }
    if d.normalized().to_plain_string().len() > 1024 {
        return Err(err("LEDGER_ANALYTICAL_BOUND"));
    }
    Ok(d)
}
pub(crate) fn analytical_record(d: &D, p: u8) -> String {
    let scale = d.normalized().as_bigint_and_exponent().1.max(i64::from(p));
    d.with_scale(scale).to_plain_string()
}
pub(crate) fn formatted(d: &D, p: u8) -> String {
    d.with_scale(i64::from(p)).to_plain_string()
}
pub(crate) fn key(family: &str, id: &str) -> String {
    onlyalpha_json::compact_text(&json!([family, id]))
}
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Reservation {
    pub order: String,
    pub original: D,
    pub consumed: D,
    pub remaining: D,
    pub released: D,
    pub sent: bool,
    pub acknowledged: bool,
    pub unknown: bool,
    pub cancel_pending: bool,
    pub terminal_outcome: Option<String>,
}
impl Reservation {
    pub fn record(&self, p: u8) -> Value {
        json!({"order":self.order,"original":formatted(&self.original,p),"consumed":formatted(&self.consumed,p),"remaining":formatted(&self.remaining,p),"released":formatted(&self.released,p),"sent":self.sent,"acknowledged":self.acknowledged,"unknown":self.unknown,"cancel_pending":self.cancel_pending,"terminal_outcome":self.terminal_outcome})
    }
}

pub(crate) fn decimal(v: &Value) -> Result<D, Error> {
    let d = money(v, 18)?;
    Ok(d.normalized())
}
pub(crate) fn positive(v: &Value) -> Result<D, Error> {
    let d = decimal(v)?;
    if d <= D::zero() {
        return Err(err("LEDGER_POSITIVE_REQUIRED"));
    }
    Ok(d)
}
pub(crate) fn instrument(v: &Value) -> Result<String, Error> {
    let s = text(v)?;
    if OnlyInstrumentId::from_str(s)?.to_string() != s {
        return Err(err("LEDGER_INSTRUMENT_INVALID"));
    }
    Ok(s.into())
}
pub(crate) fn day(v: &Value) -> Result<(), Error> {
    OnlyTradingDay::from_record(&json!({"schema_version":1,"value":v}))?;
    Ok(())
}
#[derive(Clone)]
pub(crate) struct Allocation {
    pub identity: Option<String>,
    pub short: bool,
    pub cycle: u64,
    pub realized_exact: D,
    pub quantity: D,
    pub cost: D,
    pub realized: D,
    pub version: u64,
    pub evidence: String,
}
impl Allocation {
    pub fn empty() -> Self {
        Self {
            identity: None,
            short: false,
            cycle: 0,
            realized_exact: D::zero(),
            quantity: D::zero(),
            cost: D::zero(),
            realized: D::zero(),
            version: 0,
            evidence: String::new(),
        }
    }
    pub fn record(&self, p: u8) -> Value {
        let mut record = json!({"schema_version":1,"quantity":self.quantity.normalized().to_plain_string(),"identity":self.identity,"cycle":self.cycle,"realized_exact":analytical_record(&self.realized_exact,p),"cost":analytical_record(&self.cost,p),"realized":analytical_record(&self.realized,p),"version":self.version});
        if self.short {
            record["position_side"] = json!("SHORT");
        }
        record
    }
}
#[derive(Clone)]
pub(crate) struct Line {
    pub allocation: Allocation,
    pub mark: D,
    pub multiplier: D,
    pub market: D,
    pub unrealized: D,
}
impl Line {
    pub fn record(&self, p: u8) -> Value {
        json!({"allocation":self.allocation.record(p),"allocation_evidence":self.allocation.evidence,"mark":self.mark.normalized().to_plain_string(),"multiplier":self.multiplier.normalized().to_plain_string(),"market_value":formatted(&self.market,p),"unrealized":analytical_record(&self.unrealized,p)})
    }
}
/// 分录和权益时间线只追加。整页共享，分叉后只复制尾页的引用。
#[derive(Clone, Default)]
pub(crate) struct LedgerRows {
    pages: Vec<Arc<[Arc<Value>]>>,
    tail: Vec<Arc<Value>>,
}

impl LedgerRows {
    pub(crate) fn push(&mut self, row: Arc<Value>) {
        self.tail.push(row);
        if self.tail.len() == 64 {
            self.pages.push(std::mem::take(&mut self.tail).into());
        }
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &Arc<Value>> {
        self.pages
            .iter()
            .flat_map(|page| page.iter())
            .chain(&self.tail)
    }
}

#[derive(Clone)]
pub(crate) struct Ledger {
    precision: u8,
    pub initial: D,
    pub cash: D,
    pub external: D,
    pub funding: Option<D>,
    pub external_occurred: bool,
    pub day_flow_occurred: bool,
    pub realized: D,
    pub rounding_residual: D,
    pub fees: D,
    pub lifecycle: String,
    pub flags: BTreeSet<String>,
    pub reservations: BTreeMap<String, Reservation>,
    terminal_reservations: ReceiptIndex<String, Reservation>,
    pub lines: BTreeMap<String, Line>,
    pub economic_version: u64,
    pub valuation_version: u64,
    pub trade_sequence: Option<u64>,
    pub high_water: D,
    pub max_drawdown: D,
    pub day_start: D,
    pub day_external: D,
    // 已入账的正文不可变。候选状态可以共享它们，追加仍只改变当前候选。
    pub entries: LedgerRows,
    pub fee_entries: LedgerRows,
}
pub fn equity_return(equity: &D, base: &D) -> Result<Option<String>, Error> {
    for value in [equity, base] {
        let (coefficient, scale) = value.as_bigint_and_exponent();
        if coefficient.to_string().len() > 1024 || !(-512..=512).contains(&scale) {
            return Err(err("LEDGER_ARITHMETIC_BOUND"));
        }
    }
    Ok(Ledger::ratio(equity - base, base))
}

impl Ledger {
    pub fn new(initial: D, p: u8) -> Self {
        let mut entries = LedgerRows::default();
        entries.push(Arc::new(
            json!({"kind":"INITIAL_ALLOCATION","amount":formatted(&initial,p),"sequence":0,"affects_cash":true}),
        ));
        Self {
            precision: p,
            cash: initial.clone(),
            high_water: initial.clone(),
            day_start: initial.clone(),
            entries,
            initial,
            external: D::zero(),
            funding: None,
            external_occurred: false,
            day_flow_occurred: false,
            realized: D::zero(),
            rounding_residual: D::zero(),
            fees: D::zero(),
            lifecycle: "CREATED".into(),
            flags: BTreeSet::new(),
            reservations: BTreeMap::new(),
            terminal_reservations: ReceiptIndex::default(),
            lines: BTreeMap::new(),
            economic_version: 0,
            valuation_version: 0,
            trade_sequence: None,
            max_drawdown: D::zero(),
            day_external: D::zero(),
            fee_entries: LedgerRows::default(),
        }
    }
    pub fn reservation(&self, id: &str) -> Option<&Reservation> {
        self.reservations
            .get(id)
            .or_else(|| self.terminal_reservations.get(id))
    }

    pub fn reservation_mut(&mut self, id: &str) -> Result<&mut Reservation, Error> {
        self.reservations
            .get_mut(id)
            .ok_or_else(|| err("LEDGER_RESERVATION_UNKNOWN"))
    }

    // 仅由有限现金账本在本次守恒校验成功后调用，未知或待撤的预留继续参与后续核验。
    pub fn archive_terminal(&mut self, id: &str) -> Result<(), HistoryError> {
        if let Some(row) = self.reservations.get(id)
            && row.terminal_outcome.is_some()
            && row.remaining.is_zero()
            && !row.unknown
            && !row.cancel_pending
        {
            let (id, row) = self
                .reservations
                .remove_entry(id)
                .expect("checked reservation");
            self.terminal_reservations.bind(id, row)?;
        }
        Ok(())
    }

    pub fn reserved(&self) -> D {
        self.reservations
            .values()
            .map(|r| r.remaining.clone())
            .sum()
    }
    pub fn available(&self) -> D {
        if self.funding.is_some() {
            self.equity() - self.reserved()
        } else {
            &self.cash - self.reserved()
        }
    }
    pub fn cost(&self) -> D {
        self.lines.values().map(|l| l.allocation.cost.clone()).sum()
    }
    pub fn market(&self) -> D {
        self.lines.values().map(|l| l.market.clone()).sum()
    }
    pub fn unrealized(&self) -> D {
        self.lines.values().map(|l| l.unrealized.clone()).sum()
    }
    pub fn equity(&self) -> D {
        &self.cash + self.market()
    }
    pub fn rounding_adjustment(&self) -> D {
        self.rounding_residual.clone()
    }
    pub fn pnl_equity(&self) -> D {
        let unrealized = if self.funding.is_some() {
            self.unrealized().with_scale_round(
                i64::from(self.precision),
                bigdecimal::RoundingMode::HalfEven,
            )
        } else {
            self.unrealized()
        };
        &self.initial
            + &self.external
            + self.funding.clone().unwrap_or_default()
            + &self.realized
            + unrealized
            + self.rounding_adjustment()
            - &self.fees
    }
    pub fn status(&self) -> &str {
        if self.lifecycle == "CLOSED" {
            "CLOSED"
        } else if !self.flags.is_empty() {
            "RECONCILING"
        } else {
            &self.lifecycle
        }
    }
    pub fn ready(&self) -> bool {
        self.status() == "ACTIVE"
    }
    // One explicit precision8 HALF_EVEN boundary; intermediate division precision
    // must not erase a tail that determines the final rounding direction.
    fn rounded_ratio(n: D, d: &D) -> Option<D> {
        if d <= &D::zero() {
            return None;
        }
        let (mut a, sa) = n.as_bigint_and_exponent();
        let (mut b, sb) = d.as_bigint_and_exponent();
        let shift = 8 + sb - sa;
        let exponent = u32::try_from(shift.unsigned_abs()).expect("bounded Ledger scales");
        let power = BigInt::from(10).pow(exponent);
        if shift >= 0 {
            a *= power;
        } else {
            b *= power;
        }
        let negative = a < BigInt::zero();
        if negative {
            a = -a;
        }
        let mut q = &a / &b;
        let twice = (&a % &b) * 2;
        if twice > b || (twice == b && &q % 2 != BigInt::zero()) {
            q += 1;
        }
        if negative {
            q = -q;
        }
        Some(D::new(q, 8))
    }
    pub fn ratio(n: D, d: &D) -> Option<String> {
        Self::rounded_ratio(n, d).map(|v| v.to_plain_string())
    }
    pub fn drawdown(&self) -> D {
        Self::rounded_ratio(self.equity() - &self.high_water, &self.high_water)
            .unwrap_or_else(D::zero)
    }
    pub fn refresh(&mut self) {
        if self.funding.is_some() {
            if self.available() < D::zero() {
                self.flags.insert("INSUFFICIENT_MARGIN".into());
            } else {
                self.flags.remove("INSUFFICIENT_MARGIN");
            }
        }
        if self.equity() != self.pnl_equity() {
            self.flags.insert("EQUITY_VIEW_MISMATCH".into());
        } else {
            self.flags.remove("EQUITY_VIEW_MISMATCH");
        }
        self.high_water = self.high_water.clone().max(self.equity());
        self.max_drawdown = self.max_drawdown.clone().min(self.drawdown());
    }
    pub fn validate_admission(&self) -> Result<(), Error> {
        if self.reservations.len() > 512 || self.lines.len() > 256 {
            return Err(err("LEDGER_RESOURCE_BOUND"));
        }
        Ok(())
    }
    pub fn validate(&self) -> Result<(), Error> {
        if self.funding.is_none() && (self.cash < D::zero() || self.available() < D::zero()) {
            return Err(err("LEDGER_CASH_CONSERVATION"));
        }
        for d in [
            &self.cash,
            &self.external,
            &self.realized,
            &self.fees,
            &self.high_water,
            &self.cost(),
            &self.market(),
            &self.unrealized(),
        ] {
            let (c, s) = d.as_bigint_and_exponent();
            if c.to_string().len() > 1024 || !(-512..=512).contains(&s) {
                return Err(err("LEDGER_ARITHMETIC_BOUND"));
            }
        }
        for r in self.reservations.values() {
            if r.original != &r.remaining + &r.consumed + &r.released
                || [&r.original, &r.remaining, &r.consumed, &r.released]
                    .iter()
                    .any(|v| *v < &D::zero())
            {
                return Err(err("LEDGER_RESERVATION_CONSERVATION"));
            }
        }
        Ok(())
    }
    pub fn snapshot(&self, p: u8) -> Value {
        let daily = self.equity() - &self.day_start - (&self.external - &self.day_external);
        let mut snapshot = json!({"status":self.status(),"lifecycle":self.lifecycle,"flags":self.flags,"initial_capital":formatted(&self.initial,p),"cash":formatted(&self.cash,p),"external_cash_flow":formatted(&self.external,p),"reserved":formatted(&self.reserved(),p),"available":formatted(&self.available(),p),"position_cost":analytical_record(&self.cost(),p),"market_value":formatted(&self.market(),p),"realized_pnl":analytical_record(&self.realized,p),"realized_rounding_adjustment":analytical_record(&self.rounding_adjustment(),p),"unrealized_pnl":analytical_record(&self.unrealized(),p),"fees":formatted(&self.fees,p),"equity":formatted(&self.equity(),p),"pnl_equity":formatted(&self.pnl_equity(),p),"net_pnl":formatted(&(self.pnl_equity()-&self.initial-&self.external),p),"simple_return":if self.external_occurred{None}else{Self::ratio(self.equity()-&self.initial,&self.initial)},"high_water_mark":formatted(&self.high_water,p),"drawdown":formatted(&self.drawdown(),8),"maximum_drawdown":formatted(&self.max_drawdown,8),"day_start_equity":formatted(&self.day_start,p),"daily_pnl":formatted(&daily,p),"daily_return":if self.day_flow_occurred{None}else{Self::ratio(daily,&self.day_start)},"economic_version":self.economic_version,"valuation_version":self.valuation_version,"trade_sequence":self.trade_sequence});
        if let Some(funding) = &self.funding {
            snapshot["funding"] = json!(formatted(funding, p));
        }
        snapshot
    }
    pub fn record(&self, p: u8) -> Value {
        json!({"snapshot":self.snapshot(p),"reservations":self.reservations.iter().chain(self.terminal_reservations.iter()).map(|(k,v)|(k.clone(),v.record(p))).collect::<BTreeMap<_,_>>(),"lines":self.lines.iter().map(|(k,v)|(k.clone(),v.record(p))).collect::<BTreeMap<_,_>>(),"external_occurred":self.external_occurred,"day_flow_occurred":self.day_flow_occurred,"day_external":formatted(&self.day_external,p),
            "entries":self.entries.iter().map(Arc::as_ref).collect::<Vec<_>>(),
            "fee_entries":self.fee_entries.iter().map(Arc::as_ref).collect::<Vec<_>>()})
    }
}
pub(crate) fn normalize_allocation(v: &Value, p: u8) -> Result<Value, Error> {
    let mut fields = vec![
        "quantity",
        "cost",
        "realized",
        "version",
        "identity",
        "cycle",
        "realized_exact",
    ];
    if v.get("position_side").is_some() {
        if v["position_side"] != "SHORT" {
            return Err(err("LEDGER_ALLOCATION_POSITION_SIDE"));
        }
        fields.push("position_side");
    }
    let mut r = row(v, &fields)?.clone();
    let q = decimal(&r["quantity"])?;
    let c = analytical(&r["cost"])?;
    if q < D::zero() || c < D::zero() || (q == D::zero() && c != D::zero()) {
        return Err(err("LEDGER_ALLOCATION_QUANTITY_COST"));
    }
    r.insert("quantity".into(), json!(q.to_plain_string()));
    r.insert("cost".into(), json!(analytical_record(&c, p)));
    r.insert(
        "realized".into(),
        json!(analytical_record(&analytical(&r["realized"])?, p)),
    );
    let version = uint(&r["version"])?;
    let cycle = uint(&r["cycle"])?;
    let exact = analytical(&r["realized_exact"])?;
    let realized = analytical(&r["realized"])?;
    if cycle == 0 {
        if !r["identity"].is_null()
            || r.get("position_side").is_some()
            || version != 0
            || q != D::zero()
            || c != D::zero()
            || realized != D::zero()
            || exact != D::zero()
        {
            return Err(err("LEDGER_EMPTY_ALLOCATION_PROOF"));
        }
    } else {
        id(&r["identity"])?;
        if version == 0
            || realized != exact.with_scale_round(i64::from(p), bigdecimal::RoundingMode::HalfEven)
        {
            return Err(err("LEDGER_REALIZED_TARGET"));
        }
    }
    r.insert("realized_exact".into(), json!(analytical_record(&exact, p)));
    uint(&r["version"])?;
    Ok(Value::Object(r))
}
pub(crate) fn normalize_line(v: &Value) -> Result<Value, Error> {
    let mut r = row(
        v,
        &[
            "instrument",
            "allocation_version",
            "allocation_evidence",
            "mark",
            "multiplier",
        ],
    )?
    .clone();
    instrument(&r["instrument"])?;
    uint(&r["allocation_version"])?;
    fingerprint(&r["allocation_evidence"])?;
    for k in ["mark", "multiplier"] {
        r.insert(k.into(), json!(positive(&r[k])?.to_plain_string()));
    }
    Ok(Value::Object(r))
}
pub(crate) fn normalize(op: &str, v: &Value, p: u8) -> Result<Value, Error> {
    let (fields, amounts, ids): (&[&str], &[&str], &[&str]) = match op {
        "ACTIVATE" | "CLOSE" => (&[], &[], &[]),
        "RESERVE" => (
            &["reservation", "order", "amount"],
            &["amount"],
            &["reservation", "order"],
        ),
        "STAGE" => (&["reservation", "stage"], &[], &["reservation"]),
        "RELEASE" => (&["reservation", "outcome"], &[], &["reservation"]),
        "FUNDING" if v.get("funding_source").is_some() => (
            &[
                "cashflow",
                "source_fact",
                "amount",
                "funding_source",
                "trade_lineage",
            ],
            &["amount"],
            &["cashflow", "source_fact"],
        ),
        "CASH_FLOW" | "FUNDING" => (
            &["cashflow", "source_fact", "amount"],
            &["amount"],
            &["cashflow", "source_fact"],
        ),
        "FEE" => (
            &[
                "fee_instruction",
                "source_fact",
                "order",
                "trade",
                "charges",
                "rebates",
            ],
            &["charges", "rebates"],
            &["fee_instruction", "source_fact", "order", "trade"],
        ),
        "TRADE" => (
            &[
                "trade",
                "execution",
                "venue_trade",
                "order",
                "fee_instruction",
                "source_sequence",
                "side",
                "instrument",
                "notional",
                "charges",
                "rebates",
                "reservation",
                "terminal_fill",
                "before",
                "after",
                "allocation_evidence",
                "mark",
                "multiplier",
            ],
            &["notional", "charges", "rebates"],
            &[
                "trade",
                "execution",
                "venue_trade",
                "order",
                "fee_instruction",
            ],
        ),
        "SETTLEMENT" => (
            &[
                "instruction",
                "instrument",
                "before",
                "after",
                "before_evidence",
                "allocation_evidence",
            ],
            &[],
            &["instruction"],
        ),
        "VALUATION" => (
            &["valuation", "economic_version", "version", "lines"],
            &[],
            &["valuation"],
        ),
        _ => return Err(err("LEDGER_OP_UNSUPPORTED")),
    };
    let mut fields = fields.to_vec();
    if op == "TRADE" && v.get("trade_evidence").is_some() {
        fingerprint(&v["trade_evidence"])?;
        fields.push("trade_evidence");
    }
    if op == "TRADE" && v.get("spot_settlement").is_some() {
        use onlyalpha_domain::{base::OnlyDomainModel, value::OnlyMoney};
        fingerprint(&v["spot_settlement"])?;
        let fees = v["spot_fees"]
            .as_array()
            .filter(|fees| fees.len() <= 64)
            .ok_or_else(|| err("LEDGER_SPOT_FEES"))?;
        let mut assets = std::collections::BTreeSet::new();
        for fee in fees {
            if fee.as_object().is_none_or(|fields| fields.len() != 2) {
                return Err(err("LEDGER_SPOT_FEES"));
            }
            let amount = OnlyMoney::from_record(&fee["amount"])?;
            boolean(&fee["from_credit"])?;
            if amount.amount().is_zero()
                || amount.amount().is_negative()
                || !assets.insert(amount.currency().code().to_owned())
            {
                return Err(err("LEDGER_SPOT_FEES"));
            }
        }
        if v.get("trade_evidence").is_some() {
            return Err(err("LEDGER_SPOT_TRADE_PROFILE"));
        }
        fields.extend(["spot_fees", "spot_settlement"]);
    }
    let mut r = row(v, &fields)?.clone();
    for k in ids {
        id(&r[*k])?;
    }
    for k in amounts {
        r.insert((*k).into(), json!(formatted(&money(&r[*k], p)?, p)));
    }
    match op {
        "TRADE" => {
            uint(&r["source_sequence"])?;
            if !matches!(text(&r["side"])?, "BUY" | "SELL") {
                return Err(err("LEDGER_SIDE"));
            }
            for k in ["notional", "charges", "rebates"] {
                nonnegative(&r[k], p)?;
            }
            instrument(&r["instrument"])?;
            fingerprint(&r["allocation_evidence"])?;
            boolean(&r["terminal_fill"])?;
            if !r["reservation"].is_null() {
                id(&r["reservation"])?;
            }
            for k in ["before", "after"] {
                r.insert(k.into(), normalize_allocation(&r[k], p)?);
            }
            for k in ["mark", "multiplier"] {
                r.insert(k.into(), json!(positive(&r[k])?.to_plain_string()));
            }
        }
        "SETTLEMENT" => {
            instrument(&r["instrument"])?;
            fingerprint(&r["before_evidence"])?;
            fingerprint(&r["allocation_evidence"])?;
            for k in ["before", "after"] {
                r.insert(k.into(), normalize_allocation(&r[k], p)?);
            }
        }
        "FEE" => {
            nonnegative(&r["charges"], p)?;
            nonnegative(&r["rebates"], p)?;
        }
        "RESERVE" => {
            nonnegative(&r["amount"], p)?;
        }
        "VALUATION" => {
            uint(&r["economic_version"])?;
            uint(&r["version"])?;
            let rows = r["lines"]
                .as_array()
                .filter(|a| a.len() <= 256)
                .ok_or_else(|| err("LEDGER_LINES_BOUND"))?;
            let mut lines = rows
                .iter()
                .map(normalize_line)
                .collect::<Result<Vec<_>, _>>()?;
            lines.sort_by(|a, b| a["instrument"].as_str().cmp(&b["instrument"].as_str()));
            r.insert("lines".into(), json!(lines));
        }
        _ => {}
    }
    Ok(Value::Object(r))
}

pub(crate) fn checkpoint_row<'a>(
    v: &'a Value,
    fields: &[&str],
) -> Result<&'a serde_json::Map<String, Value>, Error> {
    let r = v
        .as_object()
        .ok_or_else(|| err("COMPONENT_CHECKPOINT_RECORD"))?;
    if r.get("schema_version").and_then(Value::as_u64) != Some(2)
        || r.len() != fields.len() + 1
        || fields.iter().any(|f| !r.contains_key(*f))
    {
        return Err(err("COMPONENT_CHECKPOINT_SCHEMA"));
    }
    Ok(r)
}

#[cfg(test)]
mod analytical_boundary_tests {
    #[test]
    fn ratios_round_once_at_precision8_and_keep_nonpositive_base_policy() {
        use super::{D, Ledger};
        use std::str::FromStr;
        for (n, d, expected) in [
            ("1", "200000000", "0.00000000"),
            ("3", "200000000", "0.00000002"),
            ("-3", "200000000", "-0.00000002"),
            ("-1", "200000000", "0.00000000"),
            ("1", "12", "0.08333333"),
        ] {
            assert_eq!(
                Ledger::ratio(D::from_str(n).unwrap(), &D::from_str(d).unwrap()).as_deref(),
                Some(expected)
            );
        }
        for base in ["0", "-1"] {
            assert_eq!(Ledger::ratio(D::from(1), &D::from_str(base).unwrap()), None);
        }
        let initial = D::from_str(&format!("3{}.00", "0".repeat(120))).unwrap();
        let fee = D::from_str(&format!("15{}.01", "0".repeat(111))).unwrap();
        assert_eq!(
            Ledger::ratio(fee.clone(), &initial).as_deref(),
            Some("0.00000001")
        );
        assert_eq!(
            Ledger::ratio(-fee, &initial).as_deref(),
            Some("-0.00000001")
        );
    }
    #[test]
    fn extreme_exponent_is_rejected_before_domain_arithmetic() {
        let result = std::panic::catch_unwind(|| {
            super::analytical(&serde_json::json!("1E+9223372036854775807"))
        });
        assert!(result.is_ok());
        assert!(result.unwrap().is_err());
    }
}
