//! Offline composition of retained A-share closes and corporate-action proof.

use crate::{
    attribution_window::{Csi300Window, RecordedSourceMoment, RecordedSourcePhase},
    industry_archive::industry_raw_sha256,
    industry_attribution::snapshot_pin,
    wasm::DailyArchive,
};
use jiff::civil::Date;
use onlyalpha_backtest_analysis::{
    AssetReturnBasis, AssetReturnFact, AttributionSourceReader, SourceBinding, SourceContext,
    SourceFacts, SourceIssue, SourceKind, SourceMoment, SourcePin, SourceReadError, SourceSnapshot,
};
use onlyalpha_domain::{
    identifiers::OnlyInstrumentId,
    numeric::{ONLY_NUMERIC_POLICY, OnlyDecimal, only_divide, only_subtract},
    time::{OnlyTimeZone, OnlyTimestamp, OnlyUtcDateTime},
};
use onlyalpha_wasm_host::{
    Error as WasmError,
    source_plugin::{DailyEvidenceBinding, WasmSourceSession, types},
};
use serde_json::{Value, json};
use std::{
    cmp::Ordering,
    collections::{BTreeMap, HashSet},
};

const PROJECTION: &str = "tushare-simple-ashare-total-return@1";
const MAX_INSTRUMENTS: usize = 301;

type ReadResult<T> = Result<T, SourceReadError>;

/// Select an immutable receipt for exactly the required opening instruments.
/// The configured receipt reader chooses the authority; this value is a selector.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssetReturnArchiveSelection {
    pub source_id: String,
    pub capture: String,
    pub revision: String,
    pub instruments: HashSet<OnlyInstrumentId>,
}

/// Original custody reference, exact typed projection digest and observed times.
/// Publication may precede the current report, while acquisition may be unknown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComponentReceipt {
    pub reference: String,
    pub content_sha256: String,
    pub published_at: RecordedSourceMoment,
    pub acquired_at: Option<RecordedSourceMoment>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssetReturnRowReceipt {
    pub instrument: OnlyInstrumentId,
    pub closes: Option<ComponentReceipt>,
    pub action: Option<ComponentReceipt>,
    /// The original confirmation that this row is publishable, references both
    /// required parts, and covers the complete interval of corporate actions.
    pub known_at: RecordedSourceMoment,
    /// Receipt of the complete realized input, including both required parts.
    pub acquired_at: Option<RecordedSourceMoment>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssetReturnArchiveReceipt {
    pub selection: AssetReturnArchiveSelection,
    pub dates: [Date; 2],
    pub calendar_fingerprints: [String; 2],
    pub original_ref: String,
    pub rows: Vec<AssetReturnRowReceipt>,
}

/// Installed by authorized composition. Independently verify custody and source
/// authorization, RAW ordinary cash equity in CNY, both closes, issuer and venue
/// action authority, exact action coverage, phase relations and original timing.
/// Retrieve this confirmation independently from the store of original payloads.
pub trait AssetReturnReceiptReader {
    fn read_receipt(
        &self,
        selection: &AssetReturnArchiveSelection,
    ) -> ReadResult<Option<AssetReturnArchiveReceipt>>;
}

/// Retrieve the exact retained typed outputs. For existing Tushare daily
/// captures, use `RawAssetCloses::replay` with the original confirmed binding.
/// An altered payload cannot authorize itself by calculating a new digest.
pub trait AssetReturnOriginalReader {
    fn read_closes(&self, reference: &str) -> ReadResult<Option<RawAssetCloses>>;
    fn read_action(&self, reference: &str) -> ReadResult<Option<RetainedCorporateAction>>;
}

/// RAW closing prices with official close and product identity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawAssetCloses {
    pub instrument: OnlyInstrumentId,
    pub dates: [Date; 2],
    pub close_nanos: [i128; 2],
    pub currency: String,
    /// Digest of the original confirmed RAW price delivery, retained separately.
    pub original_sha256: String,
    pub closes: [OnlyDecimal; 2],
}

impl RawAssetCloses {
    pub fn content_sha256(&self) -> String {
        fingerprint(&json!([
            "raw-close-pair@1",
            self.instrument.to_string(),
            self.dates.map(|day| day.to_string()),
            self.close_nanos.map(|time| time.to_string()),
            self.currency,
            self.original_sha256,
            self.closes.each_ref().map(ToString::to_string),
        ]))
    }

    /// Re-read a RAW two-date Tushare batch via the existing native dual
    /// verifier. Publication and acquisition are checked independently on the
    /// asset return receipt. Bar initialization time is the market close here.
    pub fn replay(
        session: &mut WasmSourceSession,
        archive: &mut DailyArchive,
        binding: &DailyEvidenceBinding,
        replay_at: &str,
    ) -> Result<Self, WasmError> {
        let request = &binding.request;
        let invalid = || WasmError::InvalidHostInput("TUSHARE_ASSET_RETURN_RAW_CLOSE".into());
        if request.asset != types::DayAsset::Equity
            || request.currency.code != "CNY"
            || request.semantic.adjustment != types::Adjustment::Raw
            || request.anchor.is_some()
        {
            return Err(invalid());
        }
        let instrument = request.instrument.parse().map_err(|_| invalid())?;
        let result = session.replay_day(request, replay_at, binding, archive)?;
        let [opening, closing] = result.bars.as_slice() else {
            return Err(invalid());
        };
        if result.factor_basis.is_some() || result.bar_query.api != "daily" {
            return Err(invalid());
        }
        let close_date =
            |bar: &onlyalpha_wasm_host::source_plugin::Bar| bar.day.parse().map_err(|_| invalid());
        let close_nanos = |bar: &onlyalpha_wasm_host::source_plugin::Bar| {
            if bar.adjustment != types::Adjustment::Raw || bar.end != bar.event_at {
                return Err(invalid());
            }
            bar.end
                .parse::<OnlyUtcDateTime>()
                .map(|time| time.timestamp().total_nanoseconds())
                .map_err(|_| invalid())
        };
        let close = |bar: &onlyalpha_wasm_host::source_plugin::Bar| {
            bar.close.0.parse().map_err(|_| invalid())
        };
        Ok(Self {
            instrument,
            dates: [close_date(opening)?, close_date(closing)?],
            close_nanos: [close_nanos(opening)?, close_nanos(closing)?],
            currency: request.currency.code.clone(),
            original_sha256: binding.confirmation.sha256.clone(),
            closes: [close(opening)?, close(closing)?],
        })
    }
}

/// Authentic issuer/venue evidence, normalized by the owning composition port.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RetainedCorporateAction {
    pub instrument: OnlyInstrumentId,
    pub dates: [Date; 2],
    pub currency: String,
    pub original_sha256: String,
    /// Original confirmation of exact interval coverage, including empty results.
    pub coverage_ref: String,
    pub action: OrdinaryAction,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OrdinaryAction {
    NoActions,
    /// One implemented cash dividend of the original share. The frozen rule
    /// fixes gross reinvestment at the official ex-dividend reference price.
    CashDistribution {
        gross_per_original_share: OnlyDecimal,
        reference_price: OnlyDecimal,
        effective: RecordedSourceMoment,
        ex_date: Date,
        record_date: Date,
        payment_date: Date,
        rule_ref: String,
    },
    /// Kept with its authority's evidence, such as a differential dividend,
    /// other cash basis, stock split, rights event or unimplemented event.
    Unsupported {
        reason: String,
    },
}

impl RetainedCorporateAction {
    pub fn content_sha256(&self) -> String {
        let action = match &self.action {
            OrdinaryAction::NoActions => json!(["no-actions"]),
            OrdinaryAction::CashDistribution {
                gross_per_original_share,
                reference_price,
                effective,
                ex_date,
                record_date,
                payment_date,
                rule_ref,
            } => json!([
                "one-implemented-gross-cash-dividend",
                gross_per_original_share.to_string(),
                reference_price.to_string(),
                moment_record(effective),
                ex_date.to_string(),
                record_date.to_string(),
                payment_date.to_string(),
                rule_ref,
            ]),
            OrdinaryAction::Unsupported { reason } => json!(["unsupported", reason]),
        };
        fingerprint(&json!([
            "retained-issuer-action@1",
            self.instrument.to_string(),
            self.dates.map(|day| day.to_string()),
            self.currency,
            self.original_sha256,
            self.coverage_ref,
            action,
        ]))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AssetReturnGap {
    MissingInstrumentReceipt,
    MissingRawCloses,
    MissingActionCoverage,
    Timing(SourceIssue),
    UnprovedEffectivePhase,
    UnsupportedAction { reference: String, reason: String },
}

pub struct AssetReturnArchiveReader<'a> {
    window: &'a Csi300Window,
    selection: AssetReturnArchiveSelection,
    confirmations: &'a dyn AssetReturnReceiptReader,
    originals: &'a dyn AssetReturnOriginalReader,
    other_sources: Option<&'a dyn AttributionSourceReader>,
}

struct ResolvedAssetReturns {
    snapshot: SourceSnapshot,
    gaps: BTreeMap<String, AssetReturnGap>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssetReturnDiagnostics {
    pub pin: SourcePin,
    /// Canonical instrument IDs in deterministic order.
    pub gaps: BTreeMap<String, AssetReturnGap>,
}

impl<'a> AssetReturnArchiveReader<'a> {
    pub fn new(
        window: &'a Csi300Window,
        selection: AssetReturnArchiveSelection,
        confirmations: &'a dyn AssetReturnReceiptReader,
        originals: &'a dyn AssetReturnOriginalReader,
    ) -> ReadResult<Self> {
        references([
            &selection.source_id,
            &selection.capture,
            &selection.revision,
        ])?;
        if selection.instruments.is_empty()
            || selection.instruments.len() > MAX_INSTRUMENTS
            || selection
                .instruments
                .iter()
                .any(|instrument| !matches!(instrument.venue().value(), "XSHG" | "XSHE"))
        {
            return Err(SourceReadError::Mismatch);
        }
        Ok(Self {
            window,
            selection,
            confirmations,
            originals,
            other_sources: None,
        })
    }

    pub fn with_other_sources(mut self, reader: &'a dyn AttributionSourceReader) -> Self {
        self.other_sources = Some(reader);
        self
    }

    pub fn pin(&self) -> ReadResult<Option<SourcePin>> {
        Ok(self
            .resolve(None)?
            .map(|resolved| snapshot_pin(&resolved.snapshot)))
    }

    /// Re-read the exact selected archive and return per-instrument gaps from
    /// its projection. Backtest Analysis reports acquisition and cutoff omissions.
    pub fn diagnostics(&self) -> ReadResult<Option<AssetReturnDiagnostics>> {
        Ok(self.resolve(None)?.map(|resolved| AssetReturnDiagnostics {
            pin: snapshot_pin(&resolved.snapshot),
            gaps: resolved.gaps,
        }))
    }

    fn resolve(&self, expected: Option<&SourcePin>) -> ReadResult<Option<ResolvedAssetReturns>> {
        let Some(mut receipt) = self.confirmations.read_receipt(&self.selection)? else {
            return Ok(None);
        };
        if receipt.selection != self.selection
            || receipt.dates != self.window.dates()
            || &receipt.calendar_fingerprints != self.window.calendar_fingerprints()
            || receipt.rows.len() > self.selection.instruments.len()
        {
            return Err(SourceReadError::Mismatch);
        }
        references([&receipt.original_ref])?;
        receipt
            .rows
            .sort_by_cached_key(|row| row.instrument.to_string());
        let mut keys = HashSet::new();
        for row in &receipt.rows {
            if !self.selection.instruments.contains(&row.instrument)
                || !keys.insert(row.instrument.clone())
            {
                return Err(SourceReadError::Mismatch);
            }
            self.validate_timing(row)?;
        }
        let revision = &receipt.selection.revision;
        let source_id = &receipt.selection.source_id;
        let snapshot = self.window.snapshot_id(
            SourceKind::AssetReturns,
            source_id,
            revision,
            PROJECTION,
            &receipt_fingerprint(&receipt),
        );
        if expected.is_some_and(|pin| pin.snapshot != snapshot) {
            return Err(SourceReadError::Mismatch);
        }

        let binding = SourceBinding {
            kind: SourceKind::AssetReturns,
            source_id: source_id.clone(),
            revision: revision.clone(),
            snapshot,
            cutoff: self.window.cutoff().clone(),
            context: self.window.context().clone(),
        };
        let mut facts = Vec::new();
        let mut unreadable = false;
        let mut gaps = self
            .selection
            .instruments
            .difference(&keys)
            .map(|instrument| {
                (
                    instrument.to_string(),
                    AssetReturnGap::MissingInstrumentReceipt,
                )
            })
            .collect::<BTreeMap<_, _>>();
        for row in &receipt.rows {
            match self.project(row, &binding) {
                Ok(Ok(fact)) => facts.push(fact),
                Ok(Err(gap)) => {
                    gaps.insert(row.instrument.to_string(), gap);
                }
                Err(SourceReadError::Unreadable) => unreadable = true,
                Err(SourceReadError::Mismatch) => return Err(SourceReadError::Mismatch),
            }
        }
        if unreadable {
            return Err(SourceReadError::Unreadable);
        }
        Ok(Some(ResolvedAssetReturns {
            snapshot: SourceSnapshot {
                binding,
                facts: SourceFacts::AssetReturns(facts),
            },
            gaps,
        }))
    }

    fn validate_timing(&self, row: &AssetReturnRowReceipt) -> ReadResult<()> {
        self.window.moment(&row.known_at)?;
        let close = &self.window.context().period.end;
        let closing_anchor = RecordedSourceMoment {
            unix_nanos: close.key.unix_nanos,
            phase: Some(RecordedSourcePhase {
                cut_identity: close.identity.clone(),
                order: Ordering::Equal,
                source_ref: close.identity.clone(),
            }),
        };
        if self.window.proved_after(&closing_anchor, &row.known_at)
            || row.closes.as_ref().is_some_and(|part| {
                self.window
                    .proved_after(&closing_anchor, &part.published_at)
            })
        {
            return Err(SourceReadError::Mismatch);
        }
        if let Some(acquired) = &row.acquired_at {
            self.window.moment(acquired)?;
            if self.window.proved_after(&row.known_at, acquired) {
                return Err(SourceReadError::Mismatch);
            }
        }
        for part in [row.closes.as_ref(), row.action.as_ref()]
            .into_iter()
            .flatten()
        {
            references([&part.reference])?;
            if !valid_sha256(&part.content_sha256) {
                return Err(SourceReadError::Mismatch);
            }
            self.window.moment(&part.published_at)?;
            if self.window.proved_after(&part.published_at, &row.known_at) {
                return Err(SourceReadError::Mismatch);
            }
            if let Some(observed) = &part.acquired_at {
                self.window.moment(observed)?;
                if self.window.proved_after(&part.published_at, observed)
                    || row
                        .acquired_at
                        .as_ref()
                        .is_some_and(|a| self.window.proved_after(observed, a))
                {
                    return Err(SourceReadError::Mismatch);
                }
            }
        }
        Ok(())
    }

    fn project(
        &self,
        row: &AssetReturnRowReceipt,
        binding: &SourceBinding,
    ) -> ReadResult<Result<AssetReturnFact, AssetReturnGap>> {
        let (closes, action) = match (self.closes(row), self.action(row)) {
            (Err(SourceReadError::Mismatch), _) | (_, Err(SourceReadError::Mismatch)) => {
                return Err(SourceReadError::Mismatch);
            }
            (Err(SourceReadError::Unreadable), _) | (_, Err(SourceReadError::Unreadable)) => {
                return Err(SourceReadError::Unreadable);
            }
            (Ok(closes), Ok(action)) => (closes, action),
        };
        let Some((action, action_receipt, effective_proven)) = action else {
            return Ok(Err(AssetReturnGap::MissingActionCoverage));
        };
        if let OrdinaryAction::Unsupported { reason } = &action.action {
            return Ok(Err(self.visible_action_gap(
                binding,
                row,
                action_receipt,
                AssetReturnGap::UnsupportedAction {
                    reference: action_receipt.reference.clone(),
                    reason: reason.clone(),
                },
            )?));
        }
        let Some(closes) = closes else {
            return Ok(Err(AssetReturnGap::MissingRawCloses));
        };
        let [start, end] = &closes.closes;
        let denominator = match &action.action {
            OrdinaryAction::NoActions => start,
            OrdinaryAction::CashDistribution {
                gross_per_original_share,
                reference_price,
                ..
            } => {
                if &only_subtract(start, gross_per_original_share)
                    .map_err(|_| SourceReadError::Mismatch)?
                    != reference_price
                {
                    return Err(SourceReadError::Mismatch);
                }
                if !effective_proven {
                    return Ok(Err(self.visible_action_gap(
                        binding,
                        row,
                        action_receipt,
                        AssetReturnGap::UnprovedEffectivePhase,
                    )?));
                }
                reference_price
            }
            OrdinaryAction::Unsupported { .. } => unreachable!("handled unsupported action"),
        };
        let value = simple_change(end, denominator)?;
        Ok(Ok(AssetReturnFact {
            instrument: row.instrument.clone(),
            source_ref: fingerprint(&row_record(row)),
            value,
            known_at: self.window.moment(&row.known_at)?,
            acquired_at: self.acquired_moment(row, binding)?,
            basis: AssetReturnBasis::TotalReturnExcludingAccountFees,
        }))
    }

    fn acquired_moment(
        &self,
        row: &AssetReturnRowReceipt,
        binding: &SourceBinding,
    ) -> ReadResult<Option<SourceMoment>> {
        let Some(time) = &row.acquired_at else {
            return Ok(None);
        };
        let acquired = self.window.moment(time)?;
        // A confirmed late completion explains the omission even when a part's
        // acquisition is missing. An in-window completion still requires all
        // retained parts to have acquisition evidence.
        let late = acquired
            .relative_to_report_cutoff(binding)
            .map_err(|_| SourceReadError::Mismatch)?
            == Some(Ordering::Greater);
        let complete = row
            .closes
            .as_ref()
            .is_none_or(|close| close.acquired_at.is_some())
            && row
                .action
                .as_ref()
                .is_some_and(|action| action.acquired_at.is_some());
        Ok((late || complete).then_some(acquired))
    }

    fn visible_action_gap(
        &self,
        binding: &SourceBinding,
        row: &AssetReturnRowReceipt,
        action: &ComponentReceipt,
        visible: AssetReturnGap,
    ) -> ReadResult<AssetReturnGap> {
        let row_acquired = self.acquired_moment(row, binding)?;
        let row_visibility = self
            .window
            .moment(&row.known_at)?
            .validate_realized_visibility(binding, row_acquired.as_ref());
        if !matches!(
            row_visibility,
            Ok(())
                | Err(SourceIssue::OutsideCutoff
                    | SourceIssue::MissingAcquisition
                    | SourceIssue::UnprovedPhase)
        ) {
            return Err(SourceReadError::Mismatch);
        }
        let published = self
            .window
            .moment(&action.published_at)?
            .relative_to_report_cutoff(binding)
            .map_err(|_| SourceReadError::Mismatch)?;
        let acquired = action
            .acquired_at
            .as_ref()
            .map(|time| {
                self.window
                    .moment(time)?
                    .relative_to_report_cutoff(binding)
                    .map_err(|_| SourceReadError::Mismatch)
            })
            .transpose()?;
        let reason = if row_visibility == Err(SourceIssue::OutsideCutoff)
            || published == Some(Ordering::Greater)
            || acquired == Some(Some(Ordering::Greater))
        {
            Some(SourceIssue::OutsideCutoff)
        } else if row_visibility == Err(SourceIssue::MissingAcquisition) || acquired.is_none() {
            Some(SourceIssue::MissingAcquisition)
        } else if row_visibility == Err(SourceIssue::UnprovedPhase)
            || published.is_none()
            || acquired == Some(None)
        {
            Some(SourceIssue::UnprovedPhase)
        } else {
            None
        };
        Ok(reason.map_or(visible, AssetReturnGap::Timing))
    }

    fn closes(&self, row: &AssetReturnRowReceipt) -> ReadResult<Option<RawAssetCloses>> {
        let Some(receipt) = row.closes.as_ref() else {
            return Ok(None);
        };
        let closes = self
            .originals
            .read_closes(&receipt.reference)?
            .ok_or(SourceReadError::Unreadable)?;
        let period = &self.window.context().period;
        if closes.instrument != row.instrument
            || closes.dates != self.window.dates()
            || closes.close_nanos != [period.start.key.unix_nanos, period.end.key.unix_nanos]
            || closes.currency != "CNY"
            || !valid_sha256(&closes.original_sha256)
            || closes.content_sha256() != receipt.content_sha256
            || !closes.closes.iter().all(bounded_positive)
            || (&row.instrument == self.window.instrument()
                && &closes.closes != self.window.held_closes())
        {
            return Err(SourceReadError::Mismatch);
        }
        Ok(Some(closes))
    }

    fn action<'b>(
        &self,
        row: &'b AssetReturnRowReceipt,
    ) -> ReadResult<Option<(RetainedCorporateAction, &'b ComponentReceipt, bool)>> {
        let Some(receipt) = row.action.as_ref() else {
            return Ok(None);
        };
        let action = self
            .originals
            .read_action(&receipt.reference)?
            .ok_or(SourceReadError::Unreadable)?;
        references([&action.coverage_ref])?;
        if action.instrument != row.instrument
            || action.dates != self.window.dates()
            || action.currency != "CNY"
            || !valid_sha256(&action.original_sha256)
            || action.content_sha256() != receipt.content_sha256
        {
            return Err(SourceReadError::Mismatch);
        }
        let effective_proven = match &action.action {
            OrdinaryAction::CashDistribution {
                gross_per_original_share,
                reference_price,
                effective,
                ex_date,
                record_date,
                payment_date,
                rule_ref,
            } => {
                references([rule_ref])?;
                self.window.moment(effective)?;
                let exchange_day = OnlyTimeZone::new("Asia/Shanghai")
                    .and_then(|zone| {
                        let instant = OnlyTimestamp::from_unix_nanos(effective.unix_nanos.into())
                            .to_datetime()?;
                        zone.to_civil(instant)
                    })
                    .map_err(|_| SourceReadError::Mismatch)?
                    .date();
                if *ex_date != self.window.dates()[1]
                    || *ex_date != exchange_day
                    || record_date >= ex_date
                    || payment_date < ex_date
                    || !bounded_positive(gross_per_original_share)
                    || !bounded_positive(reference_price)
                {
                    return Err(SourceReadError::Mismatch);
                }
                effective_in_window(self.window, effective)?
            }
            OrdinaryAction::Unsupported { reason } => {
                references([reason])?;
                false
            }
            OrdinaryAction::NoActions => true,
        };
        Ok(Some((action, receipt, effective_proven)))
    }
}

impl AttributionSourceReader for AssetReturnArchiveReader<'_> {
    fn read(&self, pin: &SourcePin, context: &SourceContext) -> ReadResult<Option<SourceSnapshot>> {
        if pin.kind != SourceKind::AssetReturns {
            return match self.other_sources {
                Some(reader) => reader.read(pin, context),
                None => Ok(None),
            };
        }
        if context != self.window.context()
            || &pin.cutoff != self.window.cutoff()
            || pin.source_id != self.selection.source_id
            || pin.revision != self.selection.revision
        {
            return Err(SourceReadError::Mismatch);
        }
        let Some(resolved) = self.resolve(Some(pin))? else {
            return Ok(None);
        };
        if &snapshot_pin(&resolved.snapshot) != pin {
            return Err(SourceReadError::Mismatch);
        }
        Ok(Some(resolved.snapshot))
    }
}

fn effective_in_window(window: &Csi300Window, at: &RecordedSourceMoment) -> ReadResult<bool> {
    let moment = window.moment(at)?;
    let period = &window.context().period;
    let opening = match at.unix_nanos.cmp(&period.start.key.unix_nanos) {
        Ordering::Equal => moment.opening.as_ref().map(|proof| proof.order),
        order => Some(order),
    };
    let closing = match at.unix_nanos.cmp(&period.end.key.unix_nanos) {
        Ordering::Equal => moment
            .closing
            .as_ref()
            .map(|proof| proof.order)
            .or_else(|| {
                let position = moment.cutoff.as_ref()?.order;
                match window.cutoff().closing.as_ref()?.order {
                    Ordering::Equal => Some(position),
                    Ordering::Greater if position != Ordering::Less => Some(Ordering::Greater),
                    _ => None,
                }
            }),
        order => Some(order),
    };
    use std::cmp::Ordering::{Equal, Greater, Less};
    if matches!(opening, Some(Less | Equal)) || closing == Some(Greater) {
        Err(SourceReadError::Mismatch)
    } else {
        Ok(opening.is_some() && closing.is_some())
    }
}

fn bounded_positive(value: &OnlyDecimal) -> bool {
    !value.is_negative() && !value.is_zero() && value.to_bounded_plain_string(28, 18).is_some()
}

fn simple_change(closing: &OnlyDecimal, denominator: &OnlyDecimal) -> ReadResult<OnlyDecimal> {
    if !bounded_positive(closing) || !bounded_positive(denominator) {
        return Err(SourceReadError::Mismatch);
    }
    let difference = only_subtract(closing, denominator).map_err(|_| SourceReadError::Mismatch)?;
    only_divide(&difference, denominator).map_err(|_| SourceReadError::Mismatch)
}

fn references<const N: usize>(values: [&String; N]) -> ReadResult<()> {
    if values
        .into_iter()
        .any(|value| value.is_empty() || value.trim() != value || value.len() > 256)
    {
        Err(SourceReadError::Mismatch)
    } else {
        Ok(())
    }
}

fn valid_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn fingerprint(record: &Value) -> String {
    industry_raw_sha256(&onlyalpha_json::compact_bytes(record))
}

fn moment_record(moment: &RecordedSourceMoment) -> Value {
    json!([
        moment.unix_nanos.to_string(),
        moment.phase.as_ref().map(|phase| json!([
            phase.cut_identity,
            phase.order as i8,
            phase.source_ref
        ])),
    ])
}

fn row_record(row: &AssetReturnRowReceipt) -> Value {
    let part = |item: &ComponentReceipt| {
        json!([
            item.reference,
            item.content_sha256,
            moment_record(&item.published_at),
            item.acquired_at.as_ref().map(moment_record)
        ])
    };
    json!([
        row.instrument.to_string(),
        row.closes.as_ref().map(part),
        row.action.as_ref().map(part),
        moment_record(&row.known_at),
        row.acquired_at.as_ref().map(moment_record),
    ])
}

fn receipt_fingerprint(receipt: &AssetReturnArchiveReceipt) -> String {
    let mut instruments: Vec<_> = receipt
        .selection
        .instruments
        .iter()
        .map(ToString::to_string)
        .collect();
    instruments.sort_unstable();
    fingerprint(&json!([
        PROJECTION,
        ONLY_NUMERIC_POLICY,
        receipt.selection.source_id,
        receipt.selection.capture,
        receipt.selection.revision,
        receipt.calendar_fingerprints,
        receipt.dates.map(|day| day.to_string()),
        receipt.original_ref,
        instruments,
        receipt.rows.iter().map(row_record).collect::<Vec<_>>(),
    ]))
}

#[cfg(test)]
#[path = "tests/asset_return_archive_tests.rs"]
mod tests;
