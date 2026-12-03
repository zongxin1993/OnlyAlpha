//! Host observations used to verify a Source's probe report.
use super::*;
use crate::provider::broker::onlyalpha::provider::authority::{Completion, TransportEffect};

#[path = "source_probe_day.rs"]
mod day;
#[path = "source_probe_spot.rs"]
mod spot;

pub(super) struct ProbeObservation {
    id: u32,
    request: TransportRequest,
    outcome: TransportResult,
    opened_by: Option<u32>,
    started_ns: i64,
    completed_ns: i64,
    monotonic: (u64, u64),
}

#[derive(Debug, PartialEq, Eq)]
enum CheckVerdict {
    Ready,
    Failed(&'static str),
}

pub(super) struct ProbeEvidence<'a> {
    declaration: &'a wit::ProbeDeclaration,
    target: ProbeTarget,
    day_route: Option<&'a str>,
    configuration: &'a Configuration,
    started_ns: i64,
    opened_monotonic_ns: u64,
    observations: Vec<ProbeObservation>,
}

pub(super) fn target(
    installation: &SourceInstallation,
    requested: Option<&ProbeTarget>,
) -> Result<ProbeTarget> {
    let invalid = || source_failure("WASM_SOURCE_PROBE_TARGET");
    let declaration = installation
        .declaration
        .probe
        .as_ref()
        .ok_or_else(invalid)?;
    let default = match (&installation.configuration, &declaration.defaults) {
        (Configuration::Spot(_), wit::ProbeDefault::Fixed(ProbeTarget::SpotSymbol(symbol))) => {
            ProbeTarget::SpotSymbol(symbol.clone())
        }
        (Configuration::HistoricalDay(config), wit::ProbeDefault::ByVenue(defaults)) => {
            let mut values = defaults
                .instruments
                .iter()
                .filter(|(venue, _)| venue == &config.venue);
            let value = values.next().map(|(_, value)| value).ok_or_else(invalid)?;
            if values.next().is_some() {
                return Err(invalid());
            }
            ProbeTarget::Instrument(value.clone())
        }
        _ => return Err(invalid()),
    };
    let selected = requested.unwrap_or(&default);
    if selected != &default && !declaration.user_selectable {
        return Err(invalid());
    }
    match (&installation.configuration, selected) {
        (Configuration::Spot(_), ProbeTarget::SpotSymbol(symbol))
            if market_facts::valid_binance_symbol(symbol) => {}
        (Configuration::HistoricalDay(config), ProbeTarget::Instrument(instrument))
            if instrument
                .parse::<onlyalpha_domain::identifiers::OnlyInstrumentId>()
                .is_ok_and(|id| {
                    id.venue().value() == config.venue && id.to_string() == *instrument
                }) => {}
        _ => return Err(invalid()),
    }
    Ok(selected.clone())
}

impl<'a> ProbeEvidence<'a> {
    pub(super) fn open(
        installation: &'a SourceInstallation,
        selected: &ProbeTarget,
        clock: &impl IoClock,
    ) -> Result<Self> {
        let selected = target(installation, Some(selected))?;
        let declaration = installation
            .declaration
            .probe
            .as_ref()
            .ok_or_else(|| source_failure("WASM_SOURCE_PROBE_TARGET"))?;
        if declaration.required_checks.is_empty()
            || declaration
                .required_checks
                .iter()
                .enumerate()
                .any(|(i, kind)| declaration.required_checks[..i].contains(kind))
        {
            return Err(source_failure("WASM_SOURCE_PROBE_RELATION"));
        }
        let day_route = match installation.configuration {
            Configuration::HistoricalDay(_) => Some(
                installation
                    .routes
                    .unique_http_route(RouteUse::SourceRead, crate::io::Method::Post)
                    .ok_or_else(|| source_failure("WASM_SOURCE_DAY_ROUTE"))?,
            ),
            _ => None,
        };
        Ok(Self {
            declaration,
            target: selected,
            day_route,
            configuration: &installation.configuration,
            started_ns: clock.received_at_ns(),
            opened_monotonic_ns: clock.monotonic_ns(),
            observations: Vec::new(),
        })
    }

    pub(super) fn opening_request(&self, effect: &TransportEffect) -> Option<u32> {
        let stream = match effect {
            TransportEffect::ReceiveStream(stream)
            | TransportEffect::CloseStream(stream)
            | TransportEffect::SendStream((stream, _)) => stream,
            _ => return None,
        };
        self.observations
            .iter()
            .rev()
            .find(|row| matches!(row.outcome, TransportResult::Opened(id) if id == *stream))
            .map(|row| row.id)
    }

    pub(super) fn verify_request(
        &self,
        effect: &TransportRequest,
        opening: Option<u32>,
    ) -> Result<()> {
        let denied = || source_failure("WASM_SOURCE_PROBE_REQUEST_SCOPE");
        match (&self.target, self.configuration) {
            (ProbeTarget::Instrument(target), Configuration::HistoricalDay(_))
                if self.observations.is_empty() =>
            {
                day::verify_request(
                    target,
                    self.day_route.ok_or_else(denied)?,
                    self.started_ns,
                    effect,
                )
            }
            (ProbeTarget::SpotSymbol(target), Configuration::Spot(config))
                if spot::permits(
                    &self.declaration.required_checks,
                    target,
                    config.rest_page_size,
                    &self.observations,
                    effect,
                    opening,
                ) =>
            {
                Ok(())
            }
            _ => Err(denied()),
        }
    }

    pub(super) fn record(
        &mut self,
        request: TransportRequest,
        completion: &Completion,
        opened_by: Option<u32>,
        started_ns: i64,
        completed_ns: i64,
        monotonic: (u64, u64),
    ) -> Result<()> {
        let received = match &completion.outcome {
            TransportResult::Http(response) => Some(response.received_at_ns),
            TransportResult::StreamMessage(frame) => Some(frame.received_at_ns),
            _ => None,
        };
        let previous = self.observations.last();
        if started_ns < previous.map_or(self.started_ns, |row| row.completed_ns)
            || completed_ns < started_ns
            || monotonic.0 < previous.map_or(self.opened_monotonic_ns, |row| row.monotonic.1)
            || monotonic.1 < monotonic.0
            || received.is_some_and(|at| !(started_ns..=completed_ns).contains(&at))
        {
            return Err(source_failure("WASM_SOURCE_PROBE_TIME"));
        }
        self.observations.push(ProbeObservation {
            id: completion.id,
            request,
            outcome: completion.outcome.clone(),
            opened_by,
            started_ns,
            completed_ns,
            monotonic,
        });
        Ok(())
    }

    pub(super) fn verify(
        &self,
        report: &wit::ProbeResult,
        now: i64,
        monotonic_now: u64,
    ) -> Result<()> {
        let invalid = || source_failure("WASM_SOURCE_PROBE_RELATION");
        if self.observations.is_empty()
            || report.target != self.target
            || report.started_ns < self.started_ns
            || report.completed_ns < report.started_ns
            || report.completed_ns > now
            || report.checks.len() != self.declaration.required_checks.len()
        {
            return Err(invalid());
        }
        if self
            .observations
            .first()
            .is_some_and(|row| row.started_ns < report.started_ns)
            || self.observations.last().is_some_and(|row| {
                row.completed_ns > report.completed_ns || row.monotonic.1 > monotonic_now
            })
        {
            return Err(invalid());
        }
        for kind in &self.declaration.required_checks {
            let check = report
                .checks
                .iter()
                .find(|check| &check.check == kind)
                .ok_or_else(invalid)?;
            if check.started_ns < report.started_ns
                || check.completed_ns > report.completed_ns
                || check.started_ns > check.completed_ns
            {
                return Err(invalid());
            }
            let current: Vec<_> = self
                .observations
                .iter()
                .filter(|row| self.day_route.is_some() || spot::belongs(*kind, row))
                .collect();
            if current.iter().any(|row| {
                row.started_ns < check.started_ns || row.completed_ns > check.completed_ns
            }) {
                return Err(invalid());
            }
            let verdict = match (&self.target, self.day_route) {
                (ProbeTarget::SpotSymbol(symbol), None) => {
                    let count = self
                        .observations
                        .partition_point(|row| row.completed_ns <= check.completed_ns);
                    let result = spot::ready(*kind, symbol, &self.observations[..count], &current);
                    match (result, current.first(), current.last()) {
                        (Some(CheckVerdict::Ready), Some(first), Some(last))
                            if last.monotonic.1 - first.monotonic.0 >= 5_000_000_000 =>
                        {
                            Some(CheckVerdict::Failed("MARKET_DATA_SOURCE_TIMEOUT"))
                        }
                        (verdict, _, _) => verdict,
                    }
                }
                (ProbeTarget::Instrument(instrument), Some(route)) => {
                    day::ready(*kind, instrument, route, self.started_ns, &current)
                }
                _ => return Err(invalid()),
            }
            .ok_or_else(invalid)?;
            let (status, code) = match verdict {
                CheckVerdict::Ready => (wit::ProbeStatus::Ready, None),
                CheckVerdict::Failed(code) if self.day_route.is_some() => {
                    (wit::ProbeStatus::Failed, Some(code))
                }
                CheckVerdict::Failed(code) => (wit::ProbeStatus::Unavailable, Some(code)),
            };
            if check.status != status || check.code.as_deref() != code {
                return Err(invalid());
            }
        }
        let expected = self.day_route.is_none().then(|| {
            if report
                .checks
                .iter()
                .all(|c| c.status == wit::ProbeStatus::Ready)
            {
                wit::ProbeStatus::Ready
            } else {
                wit::ProbeStatus::Unavailable
            }
        });
        if report.status != expected {
            return Err(invalid());
        }
        if expected == Some(wit::ProbeStatus::Ready)
            && monotonic_now - self.opened_monotonic_ns >= 15_000_000_000
        {
            return Err(source_failure("WASM_IO_TIMEOUT"));
        }
        Ok(())
    }
}
