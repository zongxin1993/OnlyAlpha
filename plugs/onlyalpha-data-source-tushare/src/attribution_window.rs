//! A CSI 300 attribution window checked against both frozen trading calendars.

use crate::{industry_archive::ReportCutRelation, industry_attribution::cut};
use jiff::civil::Date;
use onlyalpha_analytics::{AttributionPeriod, AttributionPortfolioScope};
use onlyalpha_backtest_analysis::{
    PhaseProof, SourceBinding, SourceContext, SourceCutoff, SourceIssue, SourceKind, SourceMoment,
    SourceReadError, VerifiedDailyComparisonWindow,
};
use onlyalpha_domain::{
    calendar::OnlyTradingCalendar, identifiers::OnlyInstrumentId, numeric::OnlyDecimal,
};
use onlyalpha_runtime::trading::backtest::{MarketInput, VerifiedBacktestAttribution};
use serde_json::json;

pub use crate::industry_archive::{
    IndustryMoment as RecordedSourceMoment, IndustryPhaseWitness as RecordedSourcePhase,
    industry_raw_sha256 as archive_sha256,
};

/// Re-opened Runtime closing inputs and the two owner-verified venue calendars.
/// Field construction is restricted to a verified Callback Backtest window.
pub struct Csi300Window {
    context: SourceContext,
    cutoff: SourceCutoff,
    daily_closes: VerifiedDailyComparisonWindow,
    instrument: OnlyInstrumentId,
    held_closes: [OnlyDecimal; 2],
}

impl Csi300Window {
    /// The trusted composition owner authenticates the Shanghai and Shenzhen
    /// calendars and the report cutoff witness before supplying them.
    /// Market inputs are checked by the complete identity retained by Runtime.
    pub fn new(
        run: &VerifiedBacktestAttribution,
        inputs: [&MarketInput; 2],
        shanghai: &OnlyTradingCalendar,
        shenzhen: &OnlyTradingCalendar,
        cutoff: SourceCutoff,
    ) -> Result<Self, SourceIssue> {
        if shanghai.venue_id().value() != "XSHG"
            || shenzhen.venue_id().value() != "XSHE"
            || run.currency().code() != "CNY"
        {
            return Err(SourceIssue::ContextMismatch);
        }
        let calendars = [shanghai, shenzhen];
        if calendars
            .iter()
            .any(|calendar| calendar.timezone().name() != "Asia/Shanghai")
        {
            return Err(SourceIssue::ContextMismatch);
        }
        let daily_closes = VerifiedDailyComparisonWindow::new(run, inputs, calendars)?;
        let period = AttributionPeriod {
            start: cut(run.start()),
            end: cut(run.end()),
            currency: run.currency().clone(),
        };
        cutoff.validate_for(&period)?;
        Ok(Self {
            context: SourceContext {
                run: run.run_fingerprint().into(),
                portfolio: AttributionPortfolioScope {
                    portfolio_id: run.account_id().into(),
                    source_ref: run.run_fingerprint().into(),
                },
                period,
            },
            cutoff,
            daily_closes,
            instrument: run.start().instrument().clone(),
            held_closes: inputs.map(|input| input.bar().close().value().clone()),
        })
    }

    pub fn context(&self) -> &SourceContext {
        &self.context
    }

    pub fn cutoff(&self) -> &SourceCutoff {
        &self.cutoff
    }

    pub fn dates(&self) -> [Date; 2] {
        self.daily_closes
            .dates()
            .map(onlyalpha_domain::time::OnlyTradingDay::value)
    }

    /// Ordered Shanghai, Shenzhen.
    pub fn calendar_fingerprints(&self) -> &[String; 2] {
        self.daily_closes.calendar_fingerprints()
    }

    pub fn daily_closes(&self) -> &VerifiedDailyComparisonWindow {
        &self.daily_closes
    }

    pub fn instrument(&self) -> &OnlyInstrumentId {
        &self.instrument
    }

    pub fn held_closes(&self) -> &[OnlyDecimal; 2] {
        &self.held_closes
    }

    pub(crate) fn moment(
        &self,
        archived: &RecordedSourceMoment,
    ) -> Result<SourceMoment, SourceReadError> {
        archived.validate().map_err(|_| SourceReadError::Mismatch)?;
        let proof = |identity: &str, nanos| {
            let matching = archived
                .phase
                .as_ref()
                .filter(|phase| phase.cut_identity == identity);
            if matching.is_some() && archived.unix_nanos != nanos {
                return Err(SourceReadError::Mismatch);
            }
            Ok(matching.map(|phase| PhaseProof {
                boundary: phase.cut_identity.clone(),
                order: phase.order,
                source_ref: phase.source_ref.clone(),
            }))
        };
        let period = &self.context.period;
        Ok(SourceMoment {
            unix_nanos: archived.unix_nanos,
            opening: proof(&period.start.identity, period.start.key.unix_nanos)?,
            closing: proof(&period.end.identity, period.end.key.unix_nanos)?,
            cutoff: proof(&self.cutoff.identity, self.cutoff.unix_nanos)?,
        })
    }

    /// Compare archived events after validating each through `moment`.
    pub(crate) fn proved_after(
        &self,
        left: &RecordedSourceMoment,
        right: &RecordedSourceMoment,
    ) -> bool {
        let relation = self.cutoff.closing.as_ref().map(|proof| ReportCutRelation {
            closing: &proof.boundary,
            cutoff: &self.cutoff.identity,
            unix_nanos: self.cutoff.unix_nanos,
            order: proof.order,
        });
        left.proved_after(right, relation.as_ref())
    }

    pub(crate) fn snapshot_id(
        &self,
        kind: SourceKind,
        source_id: &str,
        revision: &str,
        namespace: &str,
        evidence: &str,
    ) -> String {
        let origin = archive_sha256(&onlyalpha_json::compact_bytes(&json!([
            namespace,
            evidence,
            self.calendar_fingerprints(),
        ])));
        SourceBinding {
            kind,
            source_id: source_id.into(),
            revision: revision.into(),
            snapshot: origin,
            cutoff: self.cutoff.clone(),
            context: self.context.clone(),
        }
        .evidence_ref("tushare-csi300-projection@1")
    }
}
