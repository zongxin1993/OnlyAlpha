use crate::{
    day,
    lookup_wire::{self, Lookup},
    wire::*,
};
use jiff::{Span, civil::Date};
use onlyalpha_data_source_tushare::{
    daily,
    protocol::{self, Asset, Query, Table},
};
use onlyalpha_domain::{
    identifiers::OnlyInstrumentId,
    time::{OnlyTimeZone, OnlyTimestamp},
};
use onlyalpha_wasm_guest::source::onlyalpha::provider::authority as io;
use std::cell::RefCell;

struct Provider;
struct SessionState(TushareDayConfig);
struct Work(RefCell<Option<State>>);
enum Job {
    Lookup(String, Lookup),
    Fetch(DailyQuery),
    Probe(String),
}
enum State {
    New(Job),
    Clock(String),
    Reading(Job),
    ProbeRead {
        target: String,
        start: i64,
        first: Date,
        last: Date,
    },
    ProbeEnd {
        target: String,
        start: i64,
        checks: Vec<(ProbeCheckKind, Option<&'static str>)>,
    },
}
fn error(kind: ErrorKind, code: &str) -> SourceError {
    SourceError {
        kind,
        code: code.into(),
    }
}
fn unsupported() -> SourceError {
    error(ErrorKind::Unsupported, "TUSHARE_OPERATION_UNSUPPORTED")
}
fn invalid() -> SourceError {
    error(ErrorKind::Invalid, "TUSHARE_CONFIG_INVALID")
}
fn evidence() -> SourceError {
    error(ErrorKind::Evidence, "TUSHARE_EVIDENCE_INVALID")
}
fn capabilities() -> Vec<Capability> {
    vec![Capability::HistoricalDay, Capability::Probe]
}
fn profile(c: &TushareDayConfig) -> Result<SourceProfile, SourceError> {
    if !matches!(c.venue.as_str(), "XSHG" | "XSHE" | "XBSE") {
        return Err(invalid());
    }
    Ok(SourceProfile {
        identity: Identity {
            provider: "tushare".into(),
            venue: c.venue.clone(),
            market: "CN_EQUITY".into(),
            environment: "CN".into(),
            source_id: format!("tushare.daily.{}", c.venue.to_ascii_lowercase()),
        },
        normalizer: "tushare.daily.wasm".into(),
        capabilities: capabilities(),
        resume_max_bars: 0,
        constructions: vec![],
    })
}
impl Guest for Provider {
    type SourceSession = SessionState;
    type Operation = Work;
    fn metadata() -> Declaration {
        Declaration {
            plugin_id: "tushare.daily.market_data".into(),
            implementation: "tushare-wasm".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            capabilities: capabilities(),
            probe: Some(ProbeDeclaration {
                version: 2,
                defaults: ProbeDefault::ByVenue(DefaultsByVenue {
                    default: "600000.XSHG".into(),
                    instruments: vec![
                        ("XSHG".into(), "600000.XSHG".into()),
                        ("XSHE".into(), "000001.XSHE".into()),
                        ("XBSE".into(), "430047.XBSE".into()),
                    ],
                }),
                user_selectable: true,
                required_checks: vec![
                    ProbeCheckKind::Authentication,
                    ProbeCheckKind::Connectivity,
                    ProbeCheckKind::HistoricalData,
                ],
            }),
        }
    }
    fn validate_config(input: Configuration) -> Result<SourceProfile, SourceError> {
        let Configuration::HistoricalDay(c) = input else {
            return Err(unsupported());
        };
        profile(&c)
    }
    fn create(input: Configuration) -> Result<SourceSession, SourceError> {
        let Configuration::HistoricalDay(c) = input else {
            return Err(unsupported());
        };
        profile(&c)?;
        Ok(SourceSession::new(SessionState(c)))
    }
    fn normalize_reference(_: ReferenceInput) -> Result<CapturedReference, SourceError> {
        Err(unsupported())
    }
    fn normalize_usdm_source_row(_: UsdmSourceInput) -> Result<SourceCutRow, SourceError> {
        Err(unsupported())
    }
}
impl GuestSourceSession for SessionState {
    fn profile(&self) -> SourceProfile {
        profile(&self.0).expect("validated session")
    }
    fn trading_calendar(&self) -> Option<Calendar> {
        None
    }
    fn historical_day_semantic(&self) -> Option<(BarSemantic, HistoryPolicy)> {
        Some((
            BarSemantic {
                formation: Formation::Day("SESSION_START".into()),
                price: PriceKind::Trade,
                adjustment: self.0.adjustment,
            },
            self.0.history_policy,
        ))
    }
    fn day_queries(&self, input: DayHistory) -> Result<Vec<DailyQuery>, SourceError> {
        day::queries(&self.0, &input).ok_or_else(invalid)
    }
    fn replay_day(
        &self,
        input: DayHistory,
        observations: Vec<DailyObservation>,
        at: Instant,
    ) -> Result<DailyResult, SourceError> {
        day::replay(&self.0, &input, observations, &at).ok_or_else(evidence)
    }
    fn start(
        &self,
        input: OperationRequest,
        _read: &io::SourceRead,
    ) -> Result<Operation, SourceError> {
        let job = match input {
            OperationRequest::HistoricalSecurities(scope) => {
                Job::Lookup(self.0.venue.clone(), Lookup::Securities(scope))
            }
            OperationRequest::HistoricalCalendar(input) => {
                Job::Lookup(self.0.venue.clone(), Lookup::Calendar(input))
            }
            OperationRequest::FetchDay(_)
                if matches!(self.0.history_policy, HistoryPolicy::CacheOnly) =>
            {
                return Err(error(ErrorKind::Unavailable, "TUSHARE_CACHE_MISS"));
            }
            OperationRequest::FetchDay(query) => Job::Fetch(query),
            OperationRequest::Probe(ProbeTarget::Instrument(id))
                if id
                    .rsplit_once('.')
                    .is_some_and(|(_, venue)| venue == self.0.venue)
                    && protocol::symbol(&id).is_ok() =>
            {
                Job::Probe(id)
            }
            _ => return Err(unsupported()),
        };
        Ok(Operation::new(Work(RefCell::new(Some(State::New(job))))))
    }
}
fn transport(id: u32, effect: io::TransportEffect) -> Progress {
    Progress::Transport(io::Request { id, effect })
}
fn post(id: u32, query: Query) -> Progress {
    transport(
        id,
        io::TransportEffect::Http(io::HttpRequest {
            route: "tushare-daily".into(),
            method: io::Method::Post,
            query: vec![],
            body: query.public_body(),
        }),
    )
}
fn instant(ns: i64) -> Result<String, SourceError> {
    OnlyTimestamp::from_unix_nanos(ns.into())
        .to_datetime()
        .map(|t| t.to_string())
        .map_err(|_| evidence())
}

impl GuestOperation for Work {
    fn step(
        &self,
        input: StepInput,
        _read: &io::SourceRead,
        _record: Option<&io::SourceRecord>,
    ) -> Result<Progress, SourceError> {
        let mut cursor = self.0.borrow_mut();
        let state = cursor.take().ok_or_else(evidence)?;
        let (next, output) = match (state, input) {
            (State::New(Job::Probe(id)), StepInput::Next) => (
                Some(State::Clock(id)),
                transport(1, io::TransportEffect::Clock),
            ),
            (State::New(job), StepInput::Next) => {
                let query = match &job {
                    Job::Lookup(venue, input) => input.query(venue).ok_or_else(invalid)?,
                    Job::Fetch(q) => {
                        let parameters = q
                            .parameters
                            .iter()
                            .cloned()
                            .collect::<std::collections::BTreeMap<_, _>>();
                        if parameters.len() != q.parameters.len() {
                            return Err(invalid());
                        }
                        Query::new(&q.api, parameters, &q.fields).map_err(|_| invalid())?
                    }
                    Job::Probe(_) => return Err(invalid()),
                };
                (Some(State::Reading(job)), post(1, query))
            }
            (
                State::Clock(target),
                StepInput::Transport(io::Completion {
                    id: 1,
                    outcome: io::TransportResult::Clock(start),
                }),
            ) => {
                let instrument: OnlyInstrumentId = target.parse().map_err(|_| invalid())?;
                let today = OnlyTimeZone::new("Asia/Shanghai")
                    .and_then(|z| {
                        z.to_civil(OnlyTimestamp::from_unix_nanos(start.into()).to_datetime()?)
                    })
                    .map_err(|_| invalid())?
                    .date();
                let last = today.yesterday().map_err(|_| invalid())?;
                let first = last
                    .checked_sub(Span::new().days(14))
                    .map_err(|_| invalid())?;
                let q = daily::price_queries(
                    &instrument,
                    Asset::Equity,
                    daily::Adjustment::None,
                    first,
                    last,
                    None,
                )
                .map_err(|_| invalid())?
                .remove(0);
                (
                    Some(State::ProbeRead {
                        target,
                        start,
                        first,
                        last,
                    }),
                    post(2, q),
                )
            }
            (
                State::Reading(job),
                StepInput::Transport(io::Completion {
                    id: 1,
                    outcome: io::TransportResult::Http(response),
                }),
            ) => {
                if !(200..300).contains(&response.status) {
                    return Err(error(ErrorKind::Unavailable, "TUSHARE_HTTP_STATUS"));
                }
                let result = match job {
                    Job::Fetch(query) => {
                        let received_at = instant(response.received_at_ns)?;
                        OperationResult::RawDay(DailyObservation {
                            query,
                            producer_started: received_at.clone(),
                            received_at,
                            original_sha256: day::digest(&response.bytes),
                            bytes: response.bytes,
                        })
                    }
                    Job::Lookup(venue, Lookup::Securities(scope)) => {
                        OperationResult::HistoricalSecurities(
                            lookup_wire::securities(&venue, scope, &response.bytes)
                                .ok_or_else(evidence)?,
                        )
                    }
                    Job::Lookup(venue, Lookup::Calendar(input)) => {
                        OperationResult::HistoricalCalendar(
                            lookup_wire::calendar(&venue, &input, response.bytes)
                                .ok_or_else(evidence)?,
                        )
                    }
                    Job::Probe(_) => return Err(evidence()),
                };
                (None, Progress::Done(result))
            }
            (
                State::ProbeRead {
                    target,
                    start,
                    first,
                    last,
                },
                StepInput::Transport(io::Completion { id: 2, outcome }),
            ) => {
                let table = match outcome {
                    io::TransportResult::Http(r) if (200..300).contains(&r.status) => {
                        Table::decode(&r.bytes)
                    }
                    io::TransportResult::Http(_) => Err(protocol::Error::Status),
                    io::TransportResult::Failed(io::TransportError::TimedOut) => {
                        Err(protocol::Error::Deadline)
                    }
                    io::TransportResult::Failed(io::TransportError::Unavailable) => {
                        Err(protocol::Error::Request)
                    }
                    _ => return Err(evidence()),
                };
                let code = protocol::symbol(&target).map_err(|_| invalid())?;
                let err = table.as_ref().err().map(|e| e.code());
                let history = match &table {
                    Ok(t) if daily::probe_bars(t, &code, first, last, ()).is_err() => {
                        Some("TUSHARE_EMPTY_RESPONSE")
                    }
                    _ => err,
                };
                let connectivity = if matches!(table, Err(protocol::Error::Permission)) {
                    None
                } else {
                    err
                };
                let checks = vec![
                    (ProbeCheckKind::Authentication, err),
                    (ProbeCheckKind::Connectivity, connectivity),
                    (ProbeCheckKind::HistoricalData, history),
                ];
                (
                    Some(State::ProbeEnd {
                        target,
                        start,
                        checks,
                    }),
                    transport(3, io::TransportEffect::Clock),
                )
            }
            (
                State::ProbeEnd {
                    target,
                    start,
                    checks,
                },
                StepInput::Transport(io::Completion {
                    id: 3,
                    outcome: io::TransportResult::Clock(end),
                }),
            ) if end >= start => {
                let checks = checks
                    .into_iter()
                    .map(|(check, code)| ProbeCheck {
                        check,
                        started_ns: start,
                        completed_ns: end,
                        status: if code.is_none() {
                            ProbeStatus::Ready
                        } else {
                            ProbeStatus::Failed
                        },
                        code: code.map(str::to_string),
                    })
                    .collect();
                (
                    None,
                    Progress::Done(OperationResult::Probe(ProbeResult {
                        target: ProbeTarget::Instrument(target),
                        started_ns: start,
                        completed_ns: end,
                        status: None,
                        checks,
                    })),
                )
            }
            (
                _,
                StepInput::Transport(io::Completion {
                    outcome: io::TransportResult::Failed(_),
                    ..
                }),
            ) => return Err(error(ErrorKind::Unavailable, "TUSHARE_REQUEST_FAILED")),
            _ => return Err(evidence()),
        };
        *cursor = next;
        Ok(output)
    }
}
onlyalpha_wasm_guest::source::export!(Provider with_types_in onlyalpha_wasm_guest::source);
