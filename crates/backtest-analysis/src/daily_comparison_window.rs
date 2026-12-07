//! Common daily-close evidence for a two-venue benchmark.

use crate::{SourceIssue, sources::digest};
use onlyalpha_domain::{
    base::OnlyDomainModel,
    calendar::OnlyTradingCalendar,
    identifiers::OnlyVenueId,
    time::{OnlyTradingDay, OnlyUtcDateTime},
};
use onlyalpha_runtime::trading::backtest::{MarketInput, VerifiedBacktestAttribution};

/// Proof that the selected Runtime events are adjacent final closes on both
/// frozen venue calendars. The publisher receipt separately authenticates
/// which ordered venue calendars govern the selected benchmark.
pub struct VerifiedDailyComparisonWindow {
    run: String,
    cuts: [String; 2],
    dates: [OnlyTradingDay; 2],
    venues: [OnlyVenueId; 2],
    calendar_fingerprints: [String; 2],
}

impl VerifiedDailyComparisonWindow {
    /// Calendars come from the trusted composition boundary. The holding venue
    /// calendar must match Runtime's frozen calendar and both supplied Bars
    /// must match the exact market event identities proven during playback.
    pub fn new(
        run: &VerifiedBacktestAttribution,
        inputs: [&MarketInput; 2],
        calendars: [&OnlyTradingCalendar; 2],
    ) -> Result<Self, SourceIssue> {
        let calendar_fingerprints = calendars.map(|calendar| digest(&calendar.to_record()));
        let instrument = run.start().instrument();
        if calendars[0].venue_id() == calendars[1].venue_id()
            || run.end().instrument() != instrument
            || !calendars
                .iter()
                .zip(&calendar_fingerprints)
                .any(|(calendar, fingerprint)| {
                    calendar.venue_id() == instrument.venue()
                        && fingerprint == run.calendar_fingerprint()
                })
        {
            return Err(SourceIssue::ContextMismatch);
        }
        let expected = [run.start(), run.end()];
        for (input, witness) in inputs.iter().zip(expected) {
            if input.identity() != witness.market_identity()
                || input.bar().instrument_id() != instrument
                || i128::try_from(input.event_ns()).ok() != Some(witness.time_nanos())
            {
                return Err(SourceIssue::Mismatch);
            }
        }
        let day = |input: &MarketInput| {
            OnlyTradingDay::new(*input.bar().trading_day()).map_err(|_| SourceIssue::Missing)
        };
        let dates = [day(inputs[0])?, day(inputs[1])?];
        let closes = inputs.map(|input| *input.bar().bar_end());
        for calendar in calendars {
            validate_daily_closes(calendar, dates, closes)?;
        }
        Ok(Self {
            run: run.run_fingerprint().into(),
            cuts: expected.map(|cut| cut.identity().to_owned()),
            dates,
            venues: calendars.map(|calendar| calendar.venue_id().clone()),
            calendar_fingerprints,
        })
    }

    pub fn dates(&self) -> [OnlyTradingDay; 2] {
        self.dates
    }

    pub fn calendar_fingerprints(&self) -> &[String; 2] {
        &self.calendar_fingerprints
    }

    /// Venue identifiers in the same order as the frozen calendar fingerprints.
    pub fn venue_ids(&self) -> &[OnlyVenueId; 2] {
        &self.venues
    }

    pub(crate) fn matches(&self, run: &VerifiedBacktestAttribution) -> bool {
        self.run == run.run_fingerprint()
            && self.cuts.each_ref().map(String::as_str)
                == [run.start().identity(), run.end().identity()]
    }
}

fn validate_daily_closes(
    calendar: &OnlyTradingCalendar,
    dates: [OnlyTradingDay; 2],
    closes: [OnlyUtcDateTime; 2],
) -> Result<(), SourceIssue> {
    for (date, expected) in dates.into_iter().zip(closes) {
        if !calendar.is_effective_on(date) || !calendar.is_trading_day(date) {
            return Err(SourceIssue::Missing);
        }
        let sessions = calendar
            .session_intervals_for_trading_day(date)
            .map_err(|_| SourceIssue::Missing)?;
        if sessions.iter().map(|&(_, close)| close).max() != Some(expected) {
            return Err(SourceIssue::InapplicableAtOpening);
        }
    }
    let next_close = calendar
        .next_close(closes[0])
        .map_err(|_| SourceIssue::Missing)?;
    let next_date = calendar
        .timezone()
        .to_civil(next_close)
        .map_err(|_| SourceIssue::Missing)?
        .date();
    if next_date != dates[1].value() {
        return Err(SourceIssue::Missing);
    }
    Ok(())
}
