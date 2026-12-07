//! Read-only projection of a confirmed industry archive into Callback Backtest.

use crate::industry_archive::{
    IndustryArchiveError, IndustryArchiveSelection, IndustryMoment, IndustryOriginalReader,
    IndustryPhaseWitness, IndustryReceiptReader, IndustryTaxonomyWitness, ReportCutRelation,
    VerifiedIndustryRow, industry_calendar_fingerprint, industry_raw_sha256,
    verify_industry_archive_with_cutoff,
};
use onlyalpha_analytics::{
    AttributionCut, AttributionPeriod, AttributionPortfolioScope, CycleEventKey,
};
use onlyalpha_backtest_analysis::{
    AttributionSourceReader, IndustryFact, IndustrySnapshot, OpeningTiming, PhaseProof,
    SourceBinding, SourceContext, SourceCutoff, SourceFacts, SourceKind, SourceMoment, SourcePin,
    SourceReadError, SourceSnapshot,
};
use onlyalpha_domain::{calendar::OnlyTradingCalendar, time::OnlyTimestamp};
use onlyalpha_runtime::trading::backtest::{
    VerifiedBacktestAttribution, VerifiedBacktestAttributionCut,
};
use serde_json::json;
use std::cmp::Ordering;

/// Installed by the trusted composition boundary for one verified Backtest window.
/// The archive selector and receipt reader are chosen by that boundary.
pub struct IndustryAttributionReader<'a> {
    selection: IndustryArchiveSelection,
    calendar: &'a OnlyTradingCalendar,
    receipts: &'a dyn IndustryReceiptReader,
    originals: &'a dyn IndustryOriginalReader,
    context: SourceContext,
    cutoff: SourceCutoff,
    other_sources: Option<&'a dyn AttributionSourceReader>,
}

impl<'a> IndustryAttributionReader<'a> {
    /// Bind the original delivery selection to Runtime's verified run, instrument,
    /// calendar and exact close cuts. The trusted composition boundary verifies
    /// the provenance of a cutoff's phase witness before installing the reader.
    pub fn new(
        run: &VerifiedBacktestAttribution,
        calendar: &'a OnlyTradingCalendar,
        cutoff: SourceCutoff,
        selection: IndustryArchiveSelection,
        receipts: &'a dyn IndustryReceiptReader,
        originals: &'a dyn IndustryOriginalReader,
    ) -> Result<Self, SourceReadError> {
        let period = AttributionPeriod {
            start: cut(run.start()),
            end: cut(run.end()),
            currency: run.currency().clone(),
        };
        if run.start().instrument() != &selection.instrument
            || run.end().instrument() != &selection.instrument
            || run.calendar_fingerprint() != industry_calendar_fingerprint(calendar)
        {
            return Err(SourceReadError::Mismatch);
        }
        cutoff
            .validate_for(&period)
            .map_err(|_| SourceReadError::Mismatch)?;
        Ok(Self {
            selection,
            calendar,
            receipts,
            originals,
            context: SourceContext {
                run: run.run_fingerprint().into(),
                portfolio: AttributionPortfolioScope {
                    portfolio_id: run.account_id().into(),
                    source_ref: run.run_fingerprint().into(),
                },
                period,
            },
            cutoff,
            other_sources: None,
        })
    }

    pub fn with_other_sources(mut self, reader: &'a dyn AttributionSourceReader) -> Self {
        self.other_sources = Some(reader);
        self
    }

    /// Freeze the projection while the selected original revision can be verified.
    /// A subsequent read re-verifies that revision from the independent receipt.
    pub fn pin(&self) -> Result<Option<SourcePin>, SourceReadError> {
        Ok(self.snapshot(None)?.as_ref().map(snapshot_pin))
    }

    fn snapshot(
        &self,
        pinned: Option<&SourcePin>,
    ) -> Result<Option<SourceSnapshot>, SourceReadError> {
        let relation = self.cutoff.closing.as_ref().map(|proof| ReportCutRelation {
            closing: &proof.boundary,
            cutoff: &self.cutoff.identity,
            unix_nanos: self.cutoff.unix_nanos,
            order: proof.order,
        });
        let archive = match verify_industry_archive_with_cutoff(
            &self.selection,
            self.calendar,
            self.receipts,
            self.originals,
            relation.as_ref(),
        ) {
            Ok(archive) => archive,
            Err(IndustryArchiveError::Missing) => return Ok(None),
            Err(IndustryArchiveError::Unreadable) => return Err(SourceReadError::Unreadable),
            Err(_) => return Err(SourceReadError::Mismatch),
        };
        let period = &self.context.period;
        for (identity, nanos) in [
            (&period.start.identity, period.start.key.unix_nanos),
            (&period.end.identity, period.end.key.unix_nanos),
            (&self.cutoff.identity, self.cutoff.unix_nanos),
        ] {
            archive
                .verify_cut_timestamp(identity, nanos)
                .map_err(|_| SourceReadError::Mismatch)?;
        }
        let opening = OnlyTimestamp::from_unix_nanos(period.start.key.unix_nanos.into())
            .to_datetime_exact()
            .map_err(|_| SourceReadError::Mismatch)?;
        if !archive
            .instrument()
            .specification()
            .is_effective_at(opening)
        {
            return Err(SourceReadError::Mismatch);
        }
        let snapshot = industry_raw_sha256(&onlyalpha_json::compact_bytes(&json!([
            "tushare-sw2021-l1-backtest@1",
            archive.evidence_ref(),
            self.context.run,
            period.start.identity,
            period.end.identity,
            self.cutoff.identity,
            self.cutoff.unix_nanos.to_string(),
            self.cutoff.closing.as_ref().map(|proof| json!([
                proof.boundary,
                proof.order as i8,
                proof.source_ref,
            ])),
        ])));
        if pinned.is_some_and(|pin| pin.snapshot != snapshot) {
            return Err(SourceReadError::Mismatch);
        }
        let rows: Vec<_> = archive
            .rows()
            .iter()
            .filter_map(|row| versioned_interval(row, archive.taxonomy(), &period.start))
            .collect();
        let Some(row) = select_opening(&rows, &period.start)? else {
            return Ok(None);
        };
        let binding = SourceBinding {
            kind: SourceKind::Industry,
            source_id: self.selection.source_id.clone(),
            revision: self.selection.revision.clone(),
            snapshot,
            cutoff: self.cutoff.clone(),
            context: self.context.clone(),
        };
        let fact = IndustryFact {
            instrument: self.selection.instrument.clone(),
            industry: row.industry_code.clone(),
            source_ref: row.source_ref.clone(),
            timing: OpeningTiming {
                effective_at: moment(&row.effective_at, &binding),
                known_at: moment(&row.published_at, &binding),
                acquired_at: row.acquired_at.as_ref().map(|time| moment(time, &binding)),
                effective_until: row
                    .effective_until
                    .as_ref()
                    .map(|time| moment(time, &binding)),
            },
        };
        Ok(Some(SourceSnapshot {
            binding,
            facts: SourceFacts::Industry(IndustrySnapshot {
                taxonomy: "SW".into(),
                version: "SW2021".into(),
                level: "L1".into(),
                classifications: vec![fact],
            }),
        }))
    }
}

impl AttributionSourceReader for IndustryAttributionReader<'_> {
    fn read(
        &self,
        pin: &SourcePin,
        context: &SourceContext,
    ) -> Result<Option<SourceSnapshot>, SourceReadError> {
        if pin.kind != SourceKind::Industry {
            return match self.other_sources {
                Some(reader) => reader.read(pin, context),
                None => Ok(None),
            };
        }
        if context != &self.context
            || pin.source_id != self.selection.source_id
            || pin.revision != self.selection.revision
            || pin.cutoff != self.cutoff
        {
            return Err(SourceReadError::Mismatch);
        }
        let snapshot = self.snapshot(Some(pin))?;
        if snapshot
            .as_ref()
            .is_some_and(|snapshot| &snapshot_pin(snapshot) != pin)
        {
            return Err(SourceReadError::Mismatch);
        }
        Ok(snapshot)
    }
}

pub(crate) fn cut(row: &VerifiedBacktestAttributionCut) -> AttributionCut {
    AttributionCut {
        key: CycleEventKey {
            unix_nanos: row.time_nanos(),
            sequence: row.event_ordinal(),
        },
        identity: row.identity().into(),
    }
}

pub(crate) fn snapshot_pin(snapshot: &SourceSnapshot) -> SourcePin {
    let binding = &snapshot.binding;
    SourcePin {
        kind: binding.kind,
        source_id: binding.source_id.clone(),
        revision: binding.revision.clone(),
        snapshot: binding.snapshot.clone(),
        content_sha256: snapshot.content_sha256(),
        cutoff: binding.cutoff.clone(),
    }
}

fn moment(time: &IndustryMoment, binding: &SourceBinding) -> SourceMoment {
    let period = &binding.context.period;
    let for_boundary = |identity: &str| {
        time.phase
            .as_ref()
            .filter(|proof| proof.cut_identity == identity)
            .map(|proof| PhaseProof {
                boundary: proof.cut_identity.clone(),
                order: proof.order,
                source_ref: proof.source_ref.clone(),
            })
    };
    SourceMoment {
        unix_nanos: time.unix_nanos,
        opening: for_boundary(&period.start.identity),
        closing: for_boundary(&period.end.identity),
        cutoff: for_boundary(&binding.cutoff.identity),
    }
}

fn relation(moment: &IndustryMoment, start: &AttributionCut) -> Option<Ordering> {
    match moment.unix_nanos.cmp(&start.key.unix_nanos) {
        Ordering::Equal => moment
            .phase
            .as_ref()
            .filter(|proof| proof.cut_identity == start.identity)
            .map(|proof| proof.order),
        order => Some(order),
    }
}

fn versioned_interval(
    row: &VerifiedIndustryRow,
    taxonomy: &IndustryTaxonomyWitness,
    start: &AttributionCut,
) -> Option<VerifiedIndustryRow> {
    let mut row = row.clone();
    row.effective_at = tighten(
        &row.effective_at,
        &taxonomy.effective_from,
        Ordering::Greater,
        start,
    );
    row.published_at = tighten(
        &row.published_at,
        &taxonomy.published_at,
        Ordering::Greater,
        start,
    );
    if let Some(until) = &taxonomy.effective_until {
        row.effective_until = Some(row.effective_until.as_ref().map_or_else(
            || until.clone(),
            |end| tighten(end, until, Ordering::Less, start),
        ));
    }
    if row.effective_until.as_ref().is_some_and(|until| {
        row.effective_at.unix_nanos > until.unix_nanos
            || (row.effective_at.unix_nanos == until.unix_nanos
                && row
                    .effective_at
                    .phase
                    .as_ref()
                    .zip(until.phase.as_ref())
                    .is_some_and(|(from, to)| {
                        from.cut_identity == to.cut_identity && from.order >= to.order
                    }))
    }) {
        return None;
    }
    Some(row)
}

fn tighten(
    left: &IndustryMoment,
    right: &IndustryMoment,
    direction: Ordering,
    start: &AttributionCut,
) -> IndustryMoment {
    match left.unix_nanos.cmp(&right.unix_nanos) {
        Ordering::Equal => IndustryMoment {
            unix_nanos: left.unix_nanos,
            phase: tighten_phase(
                left.phase.as_ref(),
                right.phase.as_ref(),
                direction,
                &start.identity,
            ),
        },
        order if order == direction => left.clone(),
        _ => right.clone(),
    }
}

fn tighten_phase(
    left: Option<&IndustryPhaseWitness>,
    right: Option<&IndustryPhaseWitness>,
    direction: Ordering,
    cut_identity: &str,
) -> Option<IndustryPhaseWitness> {
    let left = left.filter(|proof| proof.cut_identity == cut_identity);
    let right = right.filter(|proof| proof.cut_identity == cut_identity);
    match (left, right) {
        (Some(a), Some(b)) => Some(
            if a.order.cmp(&b.order) == direction {
                a
            } else {
                b
            }
            .clone(),
        ),
        (Some(proof), None) | (None, Some(proof)) if proof.order == direction => {
            Some(proof.clone())
        }
        _ => None,
    }
}

fn select_opening<'a>(
    rows: &'a [VerifiedIndustryRow],
    start: &AttributionCut,
) -> Result<Option<&'a VerifiedIndustryRow>, SourceReadError> {
    let mut active = None;
    let mut uncertain = None;
    let mut inactive = None;
    for row in rows {
        let from = relation(&row.effective_at, start);
        let until = row
            .effective_until
            .as_ref()
            .map_or(Some(Ordering::Greater), |time| relation(time, start));
        if from == Some(Ordering::Greater) || until.is_some_and(|order| order != Ordering::Greater)
        {
            inactive = Some(row);
        } else if from.is_none() || until.is_none() {
            uncertain = Some(row);
        } else if active.replace(row).is_some() {
            return Err(SourceReadError::Mismatch);
        }
    }
    // A phase-ambiguous interval can change which classification is applicable.
    // Let OpeningTiming report the omission for its original evidence.
    Ok(uncertain.or(active).or(inactive))
}

#[cfg(test)]
#[path = "tests/industry_attribution_tests.rs"]
mod tests;
