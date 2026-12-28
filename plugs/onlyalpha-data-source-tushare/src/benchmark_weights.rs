//! Confirmed, offline Tushare weight snapshots for CSI 300 attribution.

use crate::{
    attribution_window::{Csi300Window, RecordedSourceMoment, RecordedSourcePhase, archive_sha256},
    industry_attribution::snapshot_pin as pin_for,
    protocol::{self, Table},
};
use jiff::civil::Date;
use onlyalpha_analytics::AttributionPosition;
use onlyalpha_backtest_analysis::{
    AttributionSourceReader, BenchmarkSnapshot, OpeningTiming, SourceBinding, SourceContext,
    SourceFacts, SourceKind, SourceMoment, SourcePin, SourceReadError, SourceSnapshot,
};
use onlyalpha_domain::{
    identifiers::OnlyInstrumentId,
    numeric::{OnlyDecimal, only_add},
};
use serde_json::{Value, json};
use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet},
};

const CONSTITUENT_COUNT: usize = 300;
const FIELDS: [&str; 4] = ["index_code", "con_code", "trade_date", "weight"];
const PROJECTION: &str = "tushare-csi300-opening-weights@1";
const BAD: SourceReadError = SourceReadError::Mismatch;

type Result<T> = std::result::Result<T, SourceReadError>;

/// The two publisher-confirmed exchange aliases. Each delivery fixes one alias.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Csi300TushareSymbol {
    Shanghai,
    Shenzhen,
}

impl Csi300TushareSymbol {
    fn code(self) -> &'static str {
        match self {
            Self::Shanghai => "000300.SH",
            Self::Shenzhen => "399300.SZ",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Csi300WeightQuery {
    pub symbol: Csi300TushareSymbol,
    pub trade_date: Date,
}

impl Csi300WeightQuery {
    /// Non-secret offline request identity. This grants no transport capability.
    pub fn request_record(&self) -> Value {
        let date = self.trade_date;
        json!({
            "api_name": "index_weight",
            "params": {
                "index_code": self.symbol.code(),
                "trade_date": format!("{:04}{:02}{:02}", date.year(), date.month(), date.day()),
            },
            "fields": FIELDS.join(","),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BenchmarkWeightSelection {
    pub source_id: String,
    pub capture: String,
    pub revision: String,
    pub query: Csi300WeightQuery,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BenchmarkWeightRule {
    pub source_ref: String,
    pub effective_at: RecordedSourceMoment,
    pub effective_until: Option<RecordedSourceMoment>,
}

/// Either an exact acquisition/publication or the retained lower endpoint of a
/// truncated microsecond. An authenticated phase witness narrows the possible
/// range according to its direction relative to a cut inside that bucket.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WeightObservation {
    Exact(RecordedSourceMoment),
    MicrosecondBucket {
        start_nanos: i128,
        phase: Option<RecordedSourcePhase>,
    },
}

/// Membership and the canonical security mapping independently confirmed for
/// this delivery and the exact index valuation cut.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BenchmarkWeightCoverage {
    pub source_ref: String,
    pub members: Vec<OnlyInstrumentId>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WeightPrecisionConvention {
    Exact,
    PublisherDesignated,
}

/// Proof that the response's individual percentage points are exact, or that
/// the publisher formally defines these representations as the input weights.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OfficialWeightPrecision {
    pub convention: WeightPrecisionConvention,
    pub decimal_places: u8,
    pub source_ref: String,
}

/// Trusted confirmation of one retained, complete opening-weight observation.
/// The owner confirms that the response is the stated CSI 300 edition, and
/// independently attests every scope, source reference and time carried here.
/// The completion event confirms that the required response was included.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BenchmarkWeightReceipt {
    pub selection: BenchmarkWeightSelection,
    pub index_id: String,
    pub edition: String,
    pub calendar_fingerprints: [String; 2],
    pub original_ref: String,
    pub response_ref: String,
    pub request: Value,
    pub raw_sha256: String,
    pub valued_at: RecordedSourceMoment,
    pub rule: BenchmarkWeightRule,
    pub published_at: WeightObservation,
    pub received_at: Option<WeightObservation>,
    pub complete_at: Option<WeightObservation>,
    pub coverage: Option<BenchmarkWeightCoverage>,
    pub precision: Option<OfficialWeightPrecision>,
    pub zero_cash_ref: Option<String>,
}

/// Original response bytes are read separately from the trusted confirmation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BenchmarkWeightOriginal {
    pub reference: String,
    pub request: Value,
    pub raw: Vec<u8>,
}

/// Authorised archive composition port. Reads and authenticates only the
/// selected revision and capture, independently of the supplied response bytes.
pub trait BenchmarkWeightReceiptReader {
    fn read_receipt(
        &self,
        selection: &BenchmarkWeightSelection,
    ) -> Result<Option<BenchmarkWeightReceipt>>;
}

pub trait BenchmarkWeightOriginalReader {
    fn read_original(&self, reference: &str) -> Result<Option<BenchmarkWeightOriginal>>;
}

/// Reads one bound benchmark source. Other source kinds can use their own
/// readers at the composition boundary.
pub struct BenchmarkWeightReader<'a> {
    window: &'a Csi300Window,
    selection: BenchmarkWeightSelection,
    receipts: &'a dyn BenchmarkWeightReceiptReader,
    originals: &'a dyn BenchmarkWeightOriginalReader,
}

impl<'a> BenchmarkWeightReader<'a> {
    pub fn new(
        window: &'a Csi300Window,
        selection: BenchmarkWeightSelection,
        receipts: &'a dyn BenchmarkWeightReceiptReader,
        originals: &'a dyn BenchmarkWeightOriginalReader,
    ) -> Result<Self> {
        check_refs([
            &selection.source_id,
            &selection.capture,
            &selection.revision,
        ])?;
        if selection.query.trade_date != window.dates()[0] {
            return Err(BAD);
        }
        Ok(Self {
            window,
            selection,
            receipts,
            originals,
        })
    }

    /// Freeze the projection from the independently confirmed original revision.
    pub fn pin(&self) -> Result<Option<SourcePin>> {
        Ok(self.snapshot(None)?.as_ref().map(pin_for))
    }

    fn snapshot(&self, pinned: Option<&SourcePin>) -> Result<Option<SourceSnapshot>> {
        let Some(receipt) = self.receipts.read_receipt(&self.selection)? else {
            return Ok(None);
        };
        let request = self.selection.query.request_record();
        if receipt.selection != self.selection
            || receipt.request != request
            || receipt.index_id != "000300"
            || &receipt.calendar_fingerprints != self.window.calendar_fingerprints()
            || !valid_sha(&receipt.raw_sha256)
        {
            return Err(BAD);
        }
        check_refs([
            &receipt.edition,
            &receipt.original_ref,
            &receipt.response_ref,
            &receipt.rule.source_ref,
        ])?;
        let members = receipt
            .coverage
            .as_ref()
            .map(confirmed_members)
            .transpose()?;
        if let Some(precision) = &receipt.precision {
            check_refs([&precision.source_ref])?;
            if precision.decimal_places > 28 {
                return Err(BAD);
            }
        }
        if let Some(cash_ref) = &receipt.zero_cash_ref {
            check_refs([cash_ref])?;
        }
        let timing = opening_timing(&receipt, self.window)?;
        let snapshot = self.window.snapshot_id(
            SourceKind::Benchmark,
            &self.selection.source_id,
            &self.selection.revision,
            PROJECTION,
            &evidence_sha(&receipt),
        );
        if pinned.is_some_and(|pin| pin.snapshot != snapshot) {
            return Err(BAD);
        }
        let original = self
            .originals
            .read_original(&receipt.response_ref)?
            .ok_or(SourceReadError::Unreadable)?;
        if original.reference != receipt.response_ref
            || original.request != request
            || original.raw.len() > protocol::MAX_RESPONSE
            || archive_sha256(&original.raw) != receipt.raw_sha256
        {
            return Err(BAD);
        }
        let Some(positions) = opening_positions(&receipt, members.as_ref(), &original.raw)? else {
            return Ok(None);
        };
        let coverage_ref = receipt
            .coverage
            .expect("opening positions require coverage")
            .source_ref;
        Ok(Some(SourceSnapshot {
            binding: SourceBinding {
                kind: SourceKind::Benchmark,
                source_id: self.selection.source_id.clone(),
                revision: self.selection.revision.clone(),
                snapshot,
                cutoff: self.window.cutoff().clone(),
                context: self.window.context().clone(),
            },
            facts: SourceFacts::Benchmark(Box::new(BenchmarkSnapshot {
                benchmark_id: "CSI:000300".into(),
                version: receipt.edition,
                total_value: "100".parse().expect("valid percentage denominator"),
                positions,
                cash_value: Some(zero()),
                cash_return: None,
                timing,
                coverage_ref: Some(coverage_ref),
                reference_returns: Vec::new(),
            })),
        }))
    }
}

impl AttributionSourceReader for BenchmarkWeightReader<'_> {
    fn read(&self, pin: &SourcePin, context: &SourceContext) -> Result<Option<SourceSnapshot>> {
        if pin.kind != SourceKind::Benchmark {
            return Ok(None);
        }
        if context != self.window.context()
            || pin.source_id != self.selection.source_id
            || pin.revision != self.selection.revision
            || &pin.cutoff != self.window.cutoff()
        {
            return Err(BAD);
        }
        let snapshot = self.snapshot(Some(pin))?;
        if snapshot
            .as_ref()
            .is_some_and(|snapshot| &pin_for(snapshot) != pin)
        {
            return Err(BAD);
        }
        Ok(snapshot)
    }
}

fn opening_positions(
    receipt: &BenchmarkWeightReceipt,
    confirmed_members: Option<&BTreeSet<String>>,
    raw: &[u8],
) -> Result<Option<Vec<AttributionPosition>>> {
    let table = match Table::decode(raw) {
        Ok(table) => table,
        Err(protocol::Error::Permission | protocol::Error::Provider) => return Ok(None),
        Err(_) => return Err(BAD),
    };
    table.require(&FIELDS).map_err(|_| BAD)?;
    if table.fields.len() != FIELDS.len() || table.rows.len() > CONSTITUENT_COUNT {
        return Err(BAD);
    }
    let mut weights = BTreeMap::new();
    for row in &table.rows {
        if row["index_code"].as_str() != Some(receipt.selection.query.symbol.code())
            || protocol::date(protocol::text(row, "trade_date").map_err(|_| BAD)?)
                .map_err(|_| BAD)?
                != receipt.selection.query.trade_date
        {
            return Err(BAD);
        }
        let instrument = equity_id(protocol::text(row, "con_code").map_err(|_| BAD)?)?;
        let identity = instrument.to_string();
        let value = percent_value(&row["weight"])?;
        if confirmed_members.is_some_and(|members| !members.contains(&identity))
            || receipt.precision.as_ref().is_some_and(|precision| {
                value
                    .to_bounded_plain_string(28, i64::from(precision.decimal_places))
                    .is_none()
            })
        {
            return Err(BAD);
        }
        if weights
            .insert(identity, AttributionPosition { instrument, value })
            .is_some()
        {
            return Err(BAD);
        }
    }
    let total = weights.values().try_fold(zero(), |sum, row| {
        only_add(&sum, &row.value).map_err(|_| BAD)
    })?;
    let denominator = "100".parse().expect("valid percentage denominator");
    let fully_invested = receipt.zero_cash_ref.is_some();
    let complete = weights.len() == CONSTITUENT_COUNT;
    if receipt.precision.is_some()
        && (total > denominator || (complete && fully_invested && total != denominator))
    {
        return Err(BAD);
    }
    if confirmed_members.is_none() || receipt.precision.is_none() || !fully_invested || !complete {
        return Ok(None);
    }
    Ok(Some(weights.into_values().collect()))
}

fn confirmed_members(coverage: &BenchmarkWeightCoverage) -> Result<BTreeSet<String>> {
    check_refs([&coverage.source_ref])?;
    if coverage.members.len() != CONSTITUENT_COUNT {
        return Err(BAD);
    }
    let mut members = BTreeSet::new();
    for instrument in &coverage.members {
        let identity = instrument.to_string();
        let provider_code = protocol::symbol(&identity).map_err(|_| BAD)?;
        if equity_id(&provider_code)? != *instrument || !members.insert(identity) {
            return Err(BAD);
        }
    }
    Ok(members)
}

fn equity_id(value: &str) -> Result<OnlyInstrumentId> {
    let (symbol, market) = value.split_once('.').ok_or(BAD)?;
    if symbol.len() != 6 || !symbol.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(BAD);
    }
    let venue = match market {
        "SH" => "XSHG",
        "SZ" => "XSHE",
        _ => return Err(BAD),
    };
    format!("{symbol}.{venue}").parse().map_err(|_| BAD)
}

fn percent_value(value: &Value) -> Result<OnlyDecimal> {
    let raw = value.as_number().ok_or(BAD)?.to_string();
    if raw.len() > 96 {
        return Err(BAD);
    }
    let weight: OnlyDecimal = raw.parse().map_err(|_| BAD)?;
    if weight.is_zero() || weight.is_negative() || weight.to_bounded_plain_string(28, 28).is_none()
    {
        return Err(BAD);
    }
    Ok(weight)
}

fn zero() -> OnlyDecimal {
    "0".parse().expect("valid zero")
}

fn opening_timing(
    receipt: &BenchmarkWeightReceipt,
    window: &Csi300Window,
) -> Result<OpeningTiming> {
    let start = &window.context().period.start;
    let valuation = window.moment(&receipt.valued_at)?;
    if valuation.unix_nanos != start.key.unix_nanos
        || valuation
            .opening
            .as_ref()
            .is_some_and(|proof| proof.order != Ordering::Equal)
    {
        return Err(BAD);
    }
    let mut effective_at = window.moment(&receipt.rule.effective_at)?;
    let effective_until = receipt
        .rule
        .effective_until
        .as_ref()
        .map(|time| window.moment(time))
        .transpose()?;
    if receipt
        .rule
        .effective_until
        .as_ref()
        .is_some_and(|until| window.proved_after(&receipt.rule.effective_at, until))
    {
        return Err(BAD);
    }
    let already_expired = effective_until
        .as_ref()
        .and_then(|until| opening_relation(until, start.key.unix_nanos))
        .is_some_and(|order| order != Ordering::Greater);
    if valuation.opening.is_none()
        && !already_expired
        && opening_relation(&effective_at, start.key.unix_nanos)
            .is_some_and(|order| order != Ordering::Greater)
    {
        // An unproved valuation at the required opening phase cannot authorize
        // the snapshot. Keep the existing timing omission with this witness.
        effective_at = valuation;
    }

    let published = receipt.published_at.during(window)?;
    let received = receipt
        .received_at
        .as_ref()
        .map(|time| time.during(window))
        .transpose()?;
    let complete = receipt
        .complete_at
        .as_ref()
        .map(|time| time.during(window))
        .transpose()?;
    if [received.as_ref(), complete.as_ref()]
        .into_iter()
        .flatten()
        .any(|time| published.proved_after(time, window))
        || received
            .as_ref()
            .zip(complete.as_ref())
            .is_some_and(|(response, batch)| response.proved_after(batch, window))
    {
        return Err(BAD);
    }
    let known_at = published.projection(window, false)?;
    let late_stage = [complete.as_ref(), received.as_ref()]
        .into_iter()
        .flatten()
        .find(|stage| stage.proves_late_at(&start.identity, start.key.unix_nanos));
    let acquired_at = if let Some(late) = late_stage {
        // A required stage known to be late proves the whole delivery was not
        // available at opening, even if the other stage lacks a witness.
        Some(late.projection(window, true)?)
    } else {
        received
            .zip(complete)
            .map(|(_, time)| {
                let at = time.projection(window, true)?;
                if at.unix_nanos < known_at.unix_nanos && time.first != time.last {
                    // A publication known to be after the opening makes the delivery
                    // late. Use the bucket's upper bound to preserve the possible
                    // publication-before-delivery ordering.
                    return Ok(unphased(time.last));
                }
                Ok(at)
            })
            .transpose()?
    };
    Ok(OpeningTiming {
        effective_at,
        effective_until,
        known_at,
        acquired_at,
    })
}

fn opening_relation(moment: &SourceMoment, opening: i128) -> Option<Ordering> {
    match moment.unix_nanos.cmp(&opening) {
        Ordering::Equal => moment.opening.as_ref().map(|proof| proof.order),
        order => Some(order),
    }
}

struct ObservedRange {
    first: i128,
    last: i128,
    anchor: Option<RecordedSourceMoment>,
}

impl WeightObservation {
    fn during(&self, window: &Csi300Window) -> Result<ObservedRange> {
        match self {
            Self::Exact(moment) => {
                window.moment(moment)?;
                Ok(ObservedRange {
                    first: moment.unix_nanos,
                    last: moment.unix_nanos,
                    anchor: Some(moment.clone()),
                })
            }
            Self::MicrosecondBucket { start_nanos, phase } => {
                let first = *start_nanos;
                if first.rem_euclid(1_000) != 0 {
                    return Err(BAD);
                }
                if let Some(proof) = phase {
                    check_refs([&proof.cut_identity, &proof.source_ref])?;
                }
                let last = first.checked_add(999).ok_or(BAD)?;
                let period = &window.context().period;
                let limit = window.cutoff();
                let anchor = phase.as_ref().and_then(|proof| {
                    [
                        (&period.start.identity, period.start.key.unix_nanos),
                        (&period.end.identity, period.end.key.unix_nanos),
                        (&limit.identity, limit.unix_nanos),
                    ]
                    .into_iter()
                    .find_map(|(id, nanos)| (&proof.cut_identity == id).then_some((nanos, proof)))
                });
                match anchor {
                    Some((nanos, proof)) if (first..=last).contains(&nanos) => Ok(ObservedRange {
                        first: if proof.order == Ordering::Less {
                            first
                        } else {
                            nanos
                        },
                        last: if proof.order == Ordering::Greater {
                            last
                        } else {
                            nanos
                        },
                        anchor: Some(RecordedSourceMoment {
                            unix_nanos: nanos,
                            phase: Some(proof.clone()),
                        }),
                    }),
                    Some(_) => Err(BAD),
                    None => Ok(ObservedRange {
                        first,
                        last,
                        anchor: None,
                    }),
                }
            }
        }
    }

    fn record(&self) -> Value {
        match self {
            Self::Exact(moment) => json!(["exact", moment_record(moment)]),
            Self::MicrosecondBucket { start_nanos, phase } => json!([
                "truncated-microsecond",
                start_nanos.to_string(),
                phase_record(phase.as_ref())
            ]),
        }
    }
}

impl ObservedRange {
    fn proves_late_at(&self, cut_identity: &str, unix_nanos: i128) -> bool {
        self.first > unix_nanos
            || self.anchor.as_ref().is_some_and(|anchor| {
                anchor.unix_nanos == unix_nanos
                    && anchor.phase.as_ref().is_some_and(|phase| {
                        phase.cut_identity == cut_identity && phase.order == Ordering::Greater
                    })
            })
    }

    fn proved_after(&self, other: &Self, window: &Csi300Window) -> bool {
        self.first > other.last
            || self
                .anchor
                .as_ref()
                .zip(other.anchor.as_ref())
                .is_some_and(|(left, right)| {
                    left.unix_nanos == right.unix_nanos && window.proved_after(left, right)
                })
    }

    fn projection(&self, window: &Csi300Window, latest: bool) -> Result<SourceMoment> {
        let open = window.context().period.start.key.unix_nanos;
        let bound = if latest { self.last } else { self.first };
        if let Some(anchor) = &self.anchor {
            if self.first == self.last {
                return window.moment(anchor);
            }
            if anchor.unix_nanos == open {
                return if bound == open {
                    window.moment(anchor)
                } else {
                    Ok(unphased(bound))
                };
            }
        }
        Ok(unphased(if (self.first..=self.last).contains(&open) {
            open
        } else {
            bound
        }))
    }
}

fn unphased(unix_nanos: i128) -> SourceMoment {
    SourceMoment {
        unix_nanos,
        opening: None,
        closing: None,
        cutoff: None,
    }
}

fn check_refs<'a>(values: impl IntoIterator<Item = &'a String>) -> Result<()> {
    if values
        .into_iter()
        .any(|value| value.is_empty() || value.len() > 256 || value.trim() != value)
    {
        Err(BAD)
    } else {
        Ok(())
    }
}

fn valid_sha(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn phase_record(phase: Option<&RecordedSourcePhase>) -> Option<Value> {
    phase.map(|phase| json!([phase.cut_identity, phase.order as i8, phase.source_ref]))
}

fn moment_record(moment: &RecordedSourceMoment) -> Value {
    json!([
        moment.unix_nanos.to_string(),
        phase_record(moment.phase.as_ref())
    ])
}

fn evidence_sha(receipt: &BenchmarkWeightReceipt) -> String {
    let coverage = receipt.coverage.as_ref().map(|coverage| {
        let mut members: Vec<_> = coverage.members.iter().map(ToString::to_string).collect();
        members.sort_unstable();
        json!([coverage.source_ref, members])
    });
    let precision = receipt.precision.as_ref().map(|precision| {
        let convention = match precision.convention {
            WeightPrecisionConvention::Exact => "exact",
            WeightPrecisionConvention::PublisherDesignated => "publisher-designated",
        };
        json!([precision.source_ref, convention, precision.decimal_places])
    });
    archive_sha256(&onlyalpha_json::compact_bytes(&json!([
        "tushare-csi300-weight-receipt@1",
        receipt.selection.source_id,
        receipt.selection.capture,
        receipt.selection.revision,
        receipt.index_id,
        receipt.edition,
        receipt.calendar_fingerprints,
        receipt.original_ref,
        receipt.response_ref,
        receipt.request,
        receipt.raw_sha256,
        moment_record(&receipt.valued_at),
        receipt.rule.source_ref,
        moment_record(&receipt.rule.effective_at),
        receipt.rule.effective_until.as_ref().map(moment_record),
        receipt.published_at.record(),
        receipt.received_at.as_ref().map(WeightObservation::record),
        receipt.complete_at.as_ref().map(WeightObservation::record),
        coverage,
        precision,
        receipt.zero_cash_ref,
    ])))
}

#[cfg(test)]
#[path = "tests/benchmark_weights_tests.rs"]
mod tests;
