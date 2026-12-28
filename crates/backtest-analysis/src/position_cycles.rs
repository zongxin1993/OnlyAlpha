use crate::{
    SourceReadError,
    sources::{digest, reference, sha256},
};
use onlyalpha_analytics::{
    AnalyticsError, ClosedPositionCycle, CycleEventKey, ExcursionCoverage, ExcursionObservation,
    ExcursionPath, ExcursionReport, PositionCycle, PositionCycleOwner, PositionCycleScope,
    TradeStatisticsReport, TradeStatisticsSettings, analyze_closed_trades, analyze_excursions,
};
use onlyalpha_domain::{
    base::OnlyDomainModel,
    calendar::OnlyTradingCalendar,
    errors::OnlyDomainError,
    identifiers::OnlyInstrumentId,
    market::{OnlyBarAlignment, OnlyBarFormation, OnlyBarSemantic},
    numeric::{OnlyDecimal, only_add, only_multiply, only_subtract},
    time::{OnlyTimestamp, OnlyTradingDay},
    value::OnlyCurrency,
};
use onlyalpha_market_data_construction::only_construction_expected_ends;
use onlyalpha_runtime::trading::backtest::{
    VerifiedBacktestCycleClose, VerifiedBacktestPositionCycles,
};
use serde_json::json;
use std::collections::BTreeSet;

/// Exact scope of the original proof that market closes and Position use the
/// same economic basis throughout a held cycle, including its fill anchors.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PositionCyclePriceScope {
    pub run_fingerprint: String,
    pub input_pin: String,
    pub calendar_fingerprint: String,
    pub instrument: OnlyInstrumentId,
    pub currency: OnlyCurrency,
    pub market_source: String,
    pub data_version: String,
    pub opened: CycleEventKey,
    pub closed: CycleEventKey,
}

/// Immutable selector for an authorized market and corporate-action archive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PositionCyclePricePin {
    pub source_ref: String,
    pub revision: String,
    pub sha256: String,
}

/// Receipt binding an independently verified original to the requested cycle scope.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PositionCyclePriceEvidence {
    pub scope: PositionCyclePriceScope,
    pub source_ref: String,
    pub revision: String,
    pub sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PositionCyclePriceEvidenceRead {
    Missing,
    /// The original also proves economic-basis coverage throughout the exact cycle.
    Verified(PositionCyclePriceEvidence),
    /// The original was verified, but economic-basis coverage is undetermined.
    UnprovedCoverage(PositionCyclePriceEvidence),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PositionCyclePriceEvidenceIssue {
    Unselected,
    Missing,
    Unreadable,
    UnprovedCoverage(Box<PositionCyclePriceEvidence>),
}

/// Installed by a trusted composition boundary. The reader must verify the
/// authority and immutable original against the supplied selector and scope.
/// Return `Mismatch` for any conflict, including a known incompatible economic basis.
pub trait PositionCyclePriceEvidenceReader {
    fn read(
        &self,
        pin: &PositionCyclePricePin,
        scope: &PositionCyclePriceScope,
    ) -> Result<PositionCyclePriceEvidenceRead, SourceReadError>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BacktestClosedPositionCycle {
    pub sample: ClosedPositionCycle,
    pub excursion: ExcursionReport,
    pub price_evidence: Result<PositionCyclePriceEvidence, PositionCyclePriceEvidenceIssue>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BacktestOpenPositionCycle {
    pub cycle_id: String,
    pub opened: CycleEventKey,
    pub quantity: OnlyDecimal,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BacktestPositionCycleReport {
    pub run_fingerprint: String,
    pub execution_fingerprint: String,
    pub input_pin: String,
    pub calendar_fingerprint: String,
    pub market_source: String,
    pub data_version: String,
    pub statistics: TradeStatisticsReport,
    pub closed_cycles: Vec<BacktestClosedPositionCycle>,
    /// A cycle still open at the end of the verified run, irrespective of the
    /// requested window of closing events.
    pub open_cycle: Option<BacktestOpenPositionCycle>,
}

/// Analyze every verified cycle with its final fill inside `[start_ns, end_ns)`.
/// Excursions use only eligible RAW fixed-grid close observations.
pub fn analyze_backtest_position_cycles(
    run: &VerifiedBacktestPositionCycles,
    start_ns: i128,
    end_ns: i128,
    price_evidence: Option<(
        &PositionCyclePricePin,
        &dyn PositionCyclePriceEvidenceReader,
    )>,
) -> Result<BacktestPositionCycleReport, AnalyticsError> {
    if start_ns < run.sample_start_ns() || end_ns > run.sample_end_ns() || start_ns >= end_ns {
        return Err(AnalyticsError::InvalidInput(
            "position cycle window outside the verified sample",
        ));
    }
    if let Some((pin, _)) = price_evidence {
        reference(&pin.source_ref).map_err(|_| invalid_price_evidence())?;
        reference(&pin.revision).map_err(|_| invalid_price_evidence())?;
        if !sha256(&pin.sha256) {
            return Err(invalid_price_evidence());
        }
    }

    let settings = TradeStatisticsSettings {
        scope: PositionCycleScope {
            source_ref: run.run_fingerprint().into(),
            owner: PositionCycleOwner::StrategyAllocation(run.cluster().to_owned()),
            currency: run.currency().clone(),
        },
        start_ns,
        end_ns,
    };
    let (cycles, open_cycle) = closed_cycles(run, &settings)?;
    let statistics = analyze_closed_trades(
        &cycles
            .iter()
            .map(|cycle| cycle.sample.clone())
            .collect::<Vec<_>>(),
        &settings,
    )?;
    let closes = close_points(run)?;
    let closed_cycles = cycles
        .into_iter()
        .map(|cycle| project_cycle(run, cycle, &closes, price_evidence))
        .collect::<Result<_, _>>()?;

    Ok(BacktestPositionCycleReport {
        run_fingerprint: run.run_fingerprint().into(),
        execution_fingerprint: run.execution_fingerprint().into(),
        input_pin: run.input_pin().into(),
        calendar_fingerprint: run.calendar_fingerprint().into(),
        market_source: run.market_source().into(),
        data_version: run.data_version().into(),
        statistics,
        closed_cycles,
        open_cycle,
    })
}

struct OpenCycle<'a> {
    book: &'a str,
    cycle_id: String,
    opened: CycleEventKey,
    opening_prefix: u64,
    realized_at_open: &'a OnlyDecimal,
    charges: OnlyDecimal,
    rebates: OnlyDecimal,
}

struct CycleSample<'a> {
    sample: ClosedPositionCycle,
    book: &'a str,
    opening_prefix: u64,
    closing_prefix: u64,
    realized_at_open: &'a OnlyDecimal,
}

fn closed_cycles<'a>(
    run: &'a VerifiedBacktestPositionCycles,
    settings: &TradeStatisticsSettings,
) -> Result<(Vec<CycleSample<'a>>, Option<BacktestOpenPositionCycle>), AnalyticsError> {
    let mut cycles = Vec::new();
    let mut active = None;
    let mut last = None;
    let mut seen_trades = BTreeSet::new();
    let mut seen_books = BTreeSet::new();
    let cluster = run.cluster();
    for fill in run.fills() {
        let execution = &fill.execution;
        let key = CycleEventKey {
            unix_nanos: i128::from(execution.time_ns),
            sequence: fill.ordinal,
        };
        if execution.cluster != cluster
            || execution.instrument != *run.instrument()
            || execution.currency != *run.currency()
            || execution.after.quantity.is_negative()
            || execution.charges.is_negative()
            || execution.rebates.is_negative()
            || !seen_trades.insert(execution.trade.as_str())
        {
            return Err(invalid_position_cycle());
        }
        let previous = if let Some((prior_key, prior_prefix, prior_book)) = last {
            if key <= prior_key || execution.execution_prefix <= prior_prefix {
                return Err(invalid_position_cycle());
            }
            Some(prior_book)
        } else {
            None
        };
        if previous != execution.before.as_ref() {
            return Err(invalid_position_cycle());
        }
        last = Some((key, execution.execution_prefix, &execution.after));

        let cycle = match &mut active {
            Some(cycle) => cycle,
            None => {
                if execution.after.quantity.is_zero()
                    || !seen_books.insert(execution.after.id.as_str())
                {
                    return Err(invalid_position_cycle());
                }
                active.insert(OpenCycle {
                    book: &execution.after.id,
                    cycle_id: digest(&json!([
                        "backtest-position-cycle@1",
                        run.run_fingerprint(),
                        cluster,
                        run.revision(),
                        run.instrument().to_record(),
                        execution.after.id,
                    ])),
                    opened: key,
                    opening_prefix: execution.execution_prefix,
                    realized_at_open: &execution.after.realized_exact,
                    charges: "0".parse().expect("zero is a valid decimal"),
                    rebates: "0".parse().expect("zero is a valid decimal"),
                })
            }
        };
        if cycle.book != execution.after.id || execution.after.remaining_cost.is_negative() {
            return Err(invalid_position_cycle());
        }
        cycle.charges = only_add(&cycle.charges, &execution.charges).map_err(|_| numeric())?;
        cycle.rebates = only_add(&cycle.rebates, &execution.rebates).map_err(|_| numeric())?;
        if execution.after.quantity.is_zero() {
            if !execution.after.remaining_cost.is_zero() {
                return Err(invalid_position_cycle());
            }
            let cycle = active.take().expect("active verified cycle");
            if (settings.start_ns..settings.end_ns).contains(&key.unix_nanos) {
                let gross = only_subtract(&execution.after.realized_exact, cycle.realized_at_open)
                    .map_err(|_| numeric())?;
                cycles.push(CycleSample {
                    sample: ClosedPositionCycle {
                        cycle: PositionCycle {
                            scope: settings.scope.clone(),
                            instrument: run.instrument().clone(),
                            cycle_id: cycle.cycle_id,
                            opened: cycle.opened,
                            closed: key,
                        },
                        gross_realized_pnl: Some(gross),
                        charges: Some(cycle.charges),
                        rebates: Some(cycle.rebates),
                    },
                    book: cycle.book,
                    opening_prefix: cycle.opening_prefix,
                    closing_prefix: execution.execution_prefix,
                    realized_at_open: cycle.realized_at_open,
                });
            }
        }
    }

    let open_cycle = active
        .zip(last)
        .map(|(cycle, (_, _, book))| BacktestOpenPositionCycle {
            cycle_id: cycle.cycle_id,
            opened: cycle.opened,
            quantity: book.quantity.clone(),
        });
    Ok((cycles, open_cycle))
}

struct ClosePoint<'a> {
    key: CycleEventKey,
    close: &'a VerifiedBacktestCycleClose,
}

fn close_points(
    run: &VerifiedBacktestPositionCycles,
) -> Result<Vec<ClosePoint<'_>>, AnalyticsError> {
    let mut points = Vec::with_capacity(run.closes().len());
    let mut previous = None;
    for close in run.closes() {
        let bar = close.input.bar();
        let key = CycleEventKey {
            unix_nanos: i128::try_from(close.input.event_ns()).map_err(|_| numeric())?,
            sequence: close.ordinal,
        };
        let calendar = run.calendar();
        let day = OnlyTradingDay::new(*bar.trading_day()).map_err(|_| invalid_position_cycle())?;
        let intervals = calendar
            .session_intervals_for_trading_day(day)
            .map_err(|_| invalid_position_cycle())?;
        let valid_session = calendar
            .sessions_for_trading_day(day)
            .iter()
            .zip(intervals)
            .any(|(session, (start, end))| {
                *session.allows_market_data()
                    && session.session_type() == bar.session_type()
                    && start <= *bar.bar_start()
                    && *bar.bar_end() <= end
            });
        if previous.is_some_and(|previous| previous >= key)
            || close.input.source() != run.market_source()
            || close.input.data_version() != run.data_version()
            || bar.instrument_id() != run.instrument()
            || !calendar.is_effective_on(day)
            || !valid_session
        {
            return Err(invalid_position_cycle());
        }
        previous = Some(key);
        points.push(ClosePoint { key, close });
    }
    Ok(points)
}

fn project_cycle(
    run: &VerifiedBacktestPositionCycles,
    cycle: CycleSample<'_>,
    closes: &[ClosePoint<'_>],
    evidence: Option<(
        &PositionCyclePricePin,
        &dyn PositionCyclePriceEvidenceReader,
    )>,
) -> Result<BacktestClosedPositionCycle, AnalyticsError> {
    let period = &cycle.sample.cycle;
    let start = closes.partition_point(|point| point.key <= period.opened);
    let end = closes.partition_point(|point| point.key < period.closed);
    let held = &closes[start..end];
    for point in held {
        let book = point
            .close
            .allocation
            .as_ref()
            .ok_or_else(invalid_position_cycle)?;
        if book.id != cycle.book
            || book.quantity.is_zero()
            || book.quantity.is_negative()
            || book.remaining_cost.is_negative()
            || point.close.execution_prefix < cycle.opening_prefix
            || point.close.execution_prefix >= cycle.closing_prefix
        {
            return Err(invalid_position_cycle());
        }
    }

    let price_evidence = read_price_evidence(run, period, evidence)?;
    let excursion = match (&price_evidence, held.first()) {
        (Ok(receipt), Some(first)) => {
            let semantic = first.close.input.bar().bar_type().semantic();
            let observations = held
                .iter()
                .map(|point| {
                    let book = point
                        .close
                        .allocation
                        .as_ref()
                        .expect("verified held close");
                    let close = point.close.input.bar().close().value();
                    let realized = only_subtract(&book.realized_exact, cycle.realized_at_open)?;
                    let value = only_multiply(&book.quantity, close)?;
                    let unrealized = only_subtract(&value, &book.remaining_cost)?;
                    let pnl = only_add(&realized, &unrealized)?;
                    Ok(ExcursionObservation {
                        start: point.key,
                        end: point.key,
                        low: pnl.clone(),
                        high: pnl,
                    })
                })
                .collect::<Result<Vec<_>, OnlyDomainError>>()
                .map_err(|_| numeric())?;
            let price_kind = semantic.price_type().as_str();
            let sampling_basis = match semantic.window_minutes() {
                Ok(minutes) => format!("RAW {price_kind} Bar close ({minutes} minutes)"),
                Err(_) => format!("RAW {price_kind} Bar close (unverified spacing)"),
            };
            let path_ref = digest(&json!([
                "backtest-position-cycle-prices@1",
                period.cycle_id,
                run.input_pin(),
                run.calendar_fingerprint(),
                receipt.source_ref,
                receipt.revision,
                receipt.sha256,
            ]));
            let path = ExcursionPath {
                cycle: period,
                source_ref: &path_ref,
                sampling_basis: &sampling_basis,
                coverage: if full_close_coverage(run.calendar(), period, semantic, held) {
                    ExcursionCoverage::Verified
                } else {
                    ExcursionCoverage::Unverified
                },
                observations: &observations,
            };
            analyze_excursions(
                period,
                cycle.sample.gross_realized_pnl.as_ref(),
                Some(&path),
            )?
        }
        _ => analyze_excursions(period, cycle.sample.gross_realized_pnl.as_ref(), None)?,
    };

    Ok(BacktestClosedPositionCycle {
        sample: cycle.sample,
        excursion,
        price_evidence,
    })
}

fn read_price_evidence(
    run: &VerifiedBacktestPositionCycles,
    cycle: &PositionCycle,
    evidence: Option<(
        &PositionCyclePricePin,
        &dyn PositionCyclePriceEvidenceReader,
    )>,
) -> Result<Result<PositionCyclePriceEvidence, PositionCyclePriceEvidenceIssue>, AnalyticsError> {
    let Some((pin, reader)) = evidence else {
        return Ok(Err(PositionCyclePriceEvidenceIssue::Unselected));
    };
    let scope = PositionCyclePriceScope {
        run_fingerprint: run.run_fingerprint().into(),
        input_pin: run.input_pin().into(),
        calendar_fingerprint: run.calendar_fingerprint().into(),
        instrument: cycle.instrument.clone(),
        currency: cycle.scope.currency.clone(),
        market_source: run.market_source().into(),
        data_version: run.data_version().into(),
        opened: cycle.opened,
        closed: cycle.closed,
    };
    let (receipt, covered) = match reader.read(pin, &scope) {
        Ok(PositionCyclePriceEvidenceRead::Verified(receipt)) => (receipt, true),
        Ok(PositionCyclePriceEvidenceRead::UnprovedCoverage(receipt)) => (receipt, false),
        Ok(PositionCyclePriceEvidenceRead::Missing) => {
            return Ok(Err(PositionCyclePriceEvidenceIssue::Missing));
        }
        Err(SourceReadError::Unreadable) => {
            return Ok(Err(PositionCyclePriceEvidenceIssue::Unreadable));
        }
        Err(SourceReadError::Mismatch) => return Err(invalid_price_evidence()),
    };
    if receipt.scope != scope
        || receipt.source_ref != pin.source_ref
        || receipt.revision != pin.revision
        || receipt.sha256 != pin.sha256
    {
        return Err(invalid_price_evidence());
    }
    Ok(if covered {
        Ok(receipt)
    } else {
        Err(PositionCyclePriceEvidenceIssue::UnprovedCoverage(Box::new(
            receipt,
        )))
    })
}

fn full_close_coverage(
    calendar: &OnlyTradingCalendar,
    cycle: &PositionCycle,
    semantic: &OnlyBarSemantic,
    points: &[ClosePoint<'_>],
) -> bool {
    let OnlyBarFormation::FixedDuration(formation) = semantic.formation() else {
        return false;
    };
    if formation.alignment() != &OnlyBarAlignment::SessionStart
        || formation.window_minutes() != formation.stride_minutes()
    {
        return false;
    }
    let Some(step) = i128::try_from(formation.window_minutes().clone())
        .ok()
        .and_then(|minutes| minutes.checked_mul(60_000_000_000))
        .filter(|step| *step > 0)
    else {
        return false;
    };
    if !points.iter().all(|point| {
        let bar = point.close.input.bar();
        let duration = OnlyTimestamp::from_datetime(*bar.bar_end()).to_unix_nanos()
            - OnlyTimestamp::from_datetime(*bar.bar_start()).to_unix_nanos();
        bar.bar_type().semantic() == semantic
            && i128::try_from(duration).is_ok_and(|duration| duration == step)
    }) {
        return false;
    }
    expected_closes(calendar, cycle, semantic, step, points.len()).is_some_and(|expected| {
        expected
            .into_iter()
            .eq(points.iter().map(|point| point.key.unix_nanos))
    })
}

fn expected_closes(
    calendar: &OnlyTradingCalendar,
    cycle: &PositionCycle,
    semantic: &OnlyBarSemantic,
    step: i128,
    limit: usize,
) -> Option<Vec<i128>> {
    let opened = cycle.opened.unix_nanos;
    let closed = cycle.closed.unix_nanos;
    let open_dt = OnlyTimestamp::from_unix_nanos(opened.into())
        .to_datetime_exact()
        .ok()?;
    let close_dt = OnlyTimestamp::from_unix_nanos(closed.into())
        .to_datetime_exact()
        .ok()?;
    // The opening civil date can include an overnight session anchored one
    // day earlier and attributed to the trading day before that anchor.
    let mut date = calendar
        .timezone()
        .to_civil(open_dt)
        .ok()?
        .date()
        .yesterday()
        .ok()?
        .yesterday()
        .ok()?;
    let last = calendar
        .timezone()
        .to_civil(close_dt)
        .ok()?
        .date()
        .tomorrow()
        .ok()?;
    let mut expected = Vec::new();
    loop {
        let day = OnlyTradingDay::new(date).ok()?;
        let sessions = calendar.sessions_for_trading_day(day);
        let intervals = calendar.session_intervals_for_trading_day(day).ok()?;
        for (session, (start, end)) in sessions.iter().zip(intervals) {
            if !*session.allows_market_data() {
                continue;
            }
            let start = i128::try_from(OnlyTimestamp::from_datetime(start).to_unix_nanos()).ok()?;
            let end = i128::try_from(OnlyTimestamp::from_datetime(end).to_unix_nanos()).ok()?;
            if end <= opened || start >= closed {
                continue;
            }
            if !calendar.is_effective_on(day) {
                return None;
            }
            // A previous Bar closes before the next opening fill at the same
            // nanosecond. Include closing times in (opened, closed], including
            // expected points missing entirely from the replay input.
            let first_start = start + ((opened - start).max(0) / step) * step;
            let last_end = start + ((end.min(closed) - start) / step) * step;
            if first_start < last_end {
                let ends = only_construction_expected_ends(
                    semantic,
                    first_start.into(),
                    last_end.into(),
                    start.into(),
                    limit - expected.len(),
                )
                .ok()?;
                for value in ends {
                    expected.push(i128::try_from(value).ok()?);
                }
            }
        }
        if date == last {
            break;
        }
        date = date.tomorrow().ok()?;
    }
    expected.sort_unstable();
    Some(expected)
}

fn invalid_position_cycle() -> AnalyticsError {
    AnalyticsError::InvalidInput("inconsistent verified position cycle")
}

fn invalid_price_evidence() -> AnalyticsError {
    AnalyticsError::InvalidInput("position cycle price evidence mismatch")
}

fn numeric() -> AnalyticsError {
    AnalyticsError::Numeric("position cycle arithmetic")
}
