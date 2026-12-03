use onlyalpha_data_source_binance::{
    reference_capture::original_sha256,
    wire::{lookup_parameters, spot_host},
};
use onlyalpha_wasm_guest::source::{
    exports::onlyalpha::provider::source::*, onlyalpha::provider::authority as io,
};
use std::cell::RefCell;
#[path = "../../src/component_lookup.rs"]
mod lookup;
#[path = "../../src/component_reference.rs"]
mod reference;
#[path = "usdm_row.rs"]
mod usdm_row;
struct Provider;
struct InstalledSource(Configuration);
struct Pending {
    input: OperationRequest,
    scope: Option<ReferenceScope>,
    reads: Vec<(String, Vec<(String, String)>)>,
    parts: Vec<ReferencePart>,
    index: usize,
    waiting: bool,
    limit: usize,
}
enum Op {
    Lookup(RefCell<Pending>),
    History(RefCell<history::History>),
    FormalBars(RefCell<formal_bars::Bars>),
    TradeStream(RefCell<trade_stream::Stream>),
    Probe(RefCell<probe::Probe>),
    Temporary(RefCell<bar_stream::Temporary>),
    Facts(RefCell<facts::Facts>),
    Trades(RefCell<trade_pages::Pages>),
}
#[path = "bar_stream.rs"]
mod bar_stream;
#[path = "facts.rs"]
mod facts;
#[path = "formal_bars.rs"]
mod formal_bars;
#[path = "history.rs"]
mod history;
#[path = "probe.rs"]
mod probe;
#[path = "trade_pages.rs"]
mod trade_pages;
#[path = "trade_stream.rs"]
mod trade_stream;
type Result<T> = std::result::Result<T, SourceError>;
fn invalid() -> SourceError {
    SourceError {
        kind: ErrorKind::Invalid,
        code: "BINANCE_SOURCE_INPUT_INVALID".into(),
    }
}
fn unsupported() -> SourceError {
    SourceError {
        kind: ErrorKind::Unsupported,
        code: "BINANCE_SOURCE_UNSUPPORTED".into(),
    }
}
fn profile(c: &Configuration) -> Result<SourceProfile> {
    let (market, environment, source_id, normalizer, resume, capabilities) = match c {
        Configuration::Spot(c) => {
            spot_host(&c.environment, &c.endpoint_profile).ok_or_else(invalid)?;
            if !(1..=30_000_000_000).contains(&c.timeout_ns)
                || c.max_response_bytes == 0
                || c.max_message_bytes == 0
                || !(1..=1000).contains(&c.rest_page_size)
                || !(1..=1000).contains(&c.resume_max_bars)
                || c.reconnect_initial_ns == 0
                || c.reconnect_initial_ns > c.reconnect_max_ns
                || c.reconnect_max_ns > 300_000_000_000
                || c.recovery_buffer_events == 0
            {
                return Err(invalid());
            }
            let id = match c.environment.as_str() {
                "GLOBAL" => "binance.spot.market_data.live",
                "US" => "binance.spot.market_data.us",
                "SPOT_TESTNET" => "binance.spot.market_data.spot_testnet",
                _ => return Err(invalid()),
            };
            let mut caps = vec![
                Capability::Instruments,
                Capability::Quotes,
                Capability::Probe,
                Capability::Calendars,
                Capability::History,
                Capability::TemporaryHistory,
                Capability::TemporaryStream,
                Capability::StreamBars,
                Capability::LiveReconnect,
            ];
            caps.push(Capability::SpotTrades);
            caps.push(Capability::SpotReferencePrice);
            if allows_reference(c) {
                caps.push(Capability::ReferenceCapture)
            }
            (
                "SPOT",
                c.environment.clone(),
                id,
                "binance.spot.native",
                c.resume_max_bars,
                caps,
            )
        }
        Configuration::Usdm(c) => {
            if !valid_usdm_base(&c.rest_base_url)
                || !(1..=30_000_000_000).contains(&c.timeout_ns)
                || c.max_response_bytes == 0
                || !(1..=1500).contains(&c.rest_page_size)
            {
                return Err(invalid());
            }
            (
                "USD_M",
                "GLOBAL".into(),
                "BINANCE_USDM",
                "binance.usdm.native",
                0,
                vec![Capability::UsdmReference, Capability::UsdmHistory],
            )
        }
        _ => return Err(unsupported()),
    };
    Ok(SourceProfile {
        identity: Identity {
            provider: "binance".into(),
            venue: "BINANCE".into(),
            market: market.into(),
            environment,
            source_id: source_id.into(),
        },
        normalizer: normalizer.into(),
        capabilities,
        resume_max_bars: resume,
        constructions: if matches!(c, Configuration::Spot(_)) {
            constructions()
        } else {
            vec![]
        },
    })
}
fn constructions() -> Vec<Construction> {
    onlyalpha_data_source_binance::wire::NATIVE_MINUTES
        .into_iter()
        .map(|minutes| Construction {
            semantic: BarSemantic {
                formation: Formation::Minutes(minutes),
                price: PriceKind::Trade,
                adjustment: Adjustment::Raw,
            },
            historical: true,
            realtime: true,
            calendar_id: "BINANCE-SPOT-24X7".into(),
            origin_ns: Some("0".into()),
        })
        .collect()
}
fn allows_reference(c: &BinanceSpotConfig) -> bool {
    c.environment == "SPOT_TESTNET"
        || (c.environment == "GLOBAL" && c.endpoint_profile != "PUBLIC_MARKET_DATA")
}
fn valid_usdm_base(base: &str) -> bool {
    let Ok(uri) = base.parse::<http::Uri>() else {
        return false;
    };
    uri.scheme_str() == Some("https")
        && uri
            .authority()
            .is_some_and(|a| !a.host().is_empty() && !a.as_str().contains(['@', '%']))
        && uri.query().is_none()
        && !base.contains('#')
        && uri
            .authority()
            .is_some_and(|a| a.as_str() == a.host() || a.port_u16().is_some_and(|p| p > 0))
}
impl Guest for Provider {
    type SourceSession = InstalledSource;
    type Operation = Op;
    fn metadata() -> Declaration {
        Declaration {
            plugin_id: "onlyalpha-data-source-binance".into(),
            implementation: "rust-component".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            capabilities: vec![
                Capability::Instruments,
                Capability::Quotes,
                Capability::Probe,
                Capability::Calendars,
                Capability::History,
                Capability::TemporaryHistory,
                Capability::TemporaryStream,
                Capability::StreamBars,
                Capability::LiveReconnect,
                Capability::SpotTrades,
                Capability::SpotReferencePrice,
                Capability::ReferenceCapture,
                Capability::UsdmReference,
                Capability::UsdmHistory,
            ],
            probe: Some(probe::declaration()),
        }
    }
    fn validate_config(c: Configuration) -> Result<SourceProfile> {
        profile(&c)
    }
    fn create(c: Configuration) -> Result<SourceSession> {
        profile(&c)?;
        Ok(SourceSession::new(InstalledSource(c)))
    }
    fn normalize_reference(input: ReferenceInput) -> Result<CapturedReference> {
        reference::normalize(input).ok_or_else(invalid)
    }
    fn normalize_usdm_source_row(input: UsdmSourceInput) -> Result<SourceCutRow> {
        usdm_row::normalize(input)
    }
}
impl GuestSourceSession for InstalledSource {
    fn profile(&self) -> SourceProfile {
        profile(&self.0).expect("validated configuration")
    }
    fn trading_calendar(&self) -> Option<Calendar> {
        if !matches!(self.0, Configuration::Spot(_)) {
            return None;
        }
        Some(Calendar {
            id: "BINANCE-SPOT-24X7".into(),
            venue: "BINANCE".into(),
            timezone: "UTC".into(),
            profile: None,
            sessions: vec![Session {
                name: "continuous".into(),
                opens_at: "00:00:00".into(),
                closes_at: "00:00:00".into(),
                kind: "CONTINUOUS".into(),
                trading_day_offset: 0,
                orders: true,
                market_data: true,
            }],
            holidays: vec![],
            weekend: vec![],
            special: vec![],
            version: "1".into(),
            effective_from: None,
            effective_to: None,
        })
    }
    fn historical_day_semantic(&self) -> Option<(BarSemantic, HistoryPolicy)> {
        None
    }
    fn day_queries(&self, _: DayHistory) -> Result<Vec<DailyQuery>> {
        Err(unsupported())
    }
    fn replay_day(
        &self,
        _: DayHistory,
        _: Vec<DailyObservation>,
        _: String,
    ) -> Result<DailyResult> {
        Err(unsupported())
    }
    fn start(&self, input: OperationRequest, _: &io::SourceRead) -> Result<Operation> {
        if let (Configuration::Usdm(c), OperationRequest::UsdmHistory(h)) = (&self.0, &input) {
            return Ok(Operation::new(Op::History(RefCell::new(
                history::History::usdm(h.clone(), c)?,
            ))));
        }
        if let Configuration::Spot(c) = &self.0 {
            if let OperationRequest::StreamBars((h, last)) = &input {
                return Ok(Operation::new(Op::FormalBars(RefCell::new(
                    formal_bars::Bars::new(h, *last, c)?,
                ))));
            }
            if let OperationRequest::SpotTradeStream(t) = &input {
                return Ok(Operation::new(Op::TradeStream(RefCell::new(
                    trade_stream::Stream::new(t, c)?,
                ))));
            }
            if let OperationRequest::Probe(t) = &input {
                return Ok(Operation::new(Op::Probe(RefCell::new(probe::Probe::new(
                    t.clone(),
                    c,
                )?))));
            }
            if let OperationRequest::TemporaryStream((h, b)) = &input {
                return Ok(Operation::new(Op::Temporary(RefCell::new(
                    bar_stream::Temporary::new(h, b, c)?,
                ))));
            }
            if matches!(
                &input,
                OperationRequest::SpotTradeHistory(_) | OperationRequest::SpotTradeSuffix(_)
            ) {
                return Ok(Operation::new(Op::Trades(RefCell::new(
                    trade_pages::Pages::new(&input, c)?,
                ))));
            }
            let fact = match &input {
                OperationRequest::SpotFacts((a, SpotFactFamily::Trades)) => Some((a, true, true)),
                OperationRequest::SpotReferencePrice(a)
                    if c.environment == "GLOBAL" && c.endpoint_profile != "PUBLIC_MARKET_DATA" =>
                {
                    Some((a, false, false))
                }
                OperationRequest::SpotFacts((a, SpotFactFamily::ReferencePrices)) => {
                    Some((a, true, false))
                }
                _ => None,
            };
            if let Some((a, stream, trades)) = fact {
                return Ok(Operation::new(Op::Facts(RefCell::new(facts::Facts::new(
                    a, stream, trades,
                )?))));
            }

            let history = match &input {
                OperationRequest::History(h) => Some((h, false)),
                OperationRequest::TemporaryHistory(h) => Some((h, true)),
                _ => None,
            };
            if let Some((h, temporary)) = history {
                return Ok(Operation::new(Op::History(RefCell::new(
                    history::History::new(h.clone(), c, temporary)?,
                ))));
            }
        }
        let (mut reads, mut scope) = (Vec::new(), None);
        let limit = match (&self.0, &input) {
            (
                Configuration::Spot(c),
                OperationRequest::Instruments(symbols) | OperationRequest::Quotes(symbols),
            ) => {
                let instruments = matches!(input, OperationRequest::Instruments(_));
                reads.push((
                    if instruments {
                        "exchange-info"
                    } else {
                        "ticker"
                    }
                    .into(),
                    lookup_parameters(instruments, symbols).ok_or_else(invalid)?,
                ));
                c.max_response_bytes
            }
            (Configuration::Spot(c), OperationRequest::CaptureSpotReference(r))
                if allows_reference(c) =>
            {
                if r.symbols.is_empty()
                    || r.symbols.windows(2).any(|p| p[0] >= p[1])
                    || r.symbols
                        .iter()
                        .any(|s| !onlyalpha_data_source_binance::wire::symbol(s))
                {
                    return Err(invalid());
                }
                let params = vec![(
                    "symbols".into(),
                    serde_json::to_string(&r.symbols).map_err(|_| invalid())?,
                )];
                reads.extend(
                    ["exchange-info", "spot-execution-rules"]
                        .map(|route| (route.into(), params.clone())),
                );
                scope = Some(ReferenceScope::Spot(SpotReferenceScope {
                    environment: c.environment.clone(),
                    request: r.clone(),
                }));
                c.max_response_bytes
            }
            (Configuration::Usdm(c), OperationRequest::FetchUsdmPublicReference) => {
                reads.extend(
                    ["usdm-exchange-info", "usdm-funding-info"].map(|r| (r.into(), vec![])),
                );
                c.max_response_bytes
            }
            _ => return Err(unsupported()),
        };
        Ok(Operation::new(Op::Lookup(RefCell::new(Pending {
            input,
            scope,
            reads,
            parts: vec![],
            index: 0,
            waiting: false,
            limit: limit as usize,
        }))))
    }
}
impl GuestOperation for Op {
    fn step(
        &self,
        input: StepInput,
        _: &io::SourceRead,
        recorder: Option<&io::SourceRecord>,
    ) -> Result<Progress> {
        let mut p = match self {
            Op::Trades(p) => return p.borrow_mut().step(input, recorder.is_some()),
            Op::Facts(f) => return f.borrow_mut().step(input, recorder.is_some()),
            Op::Temporary(t) if recorder.is_none() => return t.borrow_mut().step(input),
            Op::Temporary(_) => return Err(invalid()),
            Op::Probe(p) if recorder.is_none() => return p.borrow_mut().step(input),
            Op::Probe(_) => return Err(invalid()),
            Op::FormalBars(b) => return b.borrow_mut().step(input, recorder.is_some()),
            Op::TradeStream(t) => return t.borrow_mut().step(input, recorder.is_some()),
            Op::History(h) => return h.borrow_mut().step(input, recorder.is_some()),
            Op::Lookup(p) => p.borrow_mut(),
        };
        let index = p.index;
        let (route, query) = p.reads.get(index).cloned().ok_or_else(invalid)?;
        if !p.waiting && matches!(input, StepInput::Next) {
            p.waiting = true;
            return Ok(Progress::Transport(io::Request {
                id: index as u32 + 1,
                effect: io::TransportEffect::Http(io::HttpRequest {
                    route,
                    method: io::Method::Get,
                    query,
                    body: vec![],
                }),
            }));
        }
        let StepInput::Transport(completion) = input else {
            return Err(invalid());
        };
        if !p.waiting || completion.id != index as u32 + 1 {
            return Err(invalid());
        }
        p.waiting = false;
        p.index += 1;
        let io::TransportResult::Http(r) = completion.outcome else {
            return Err(SourceError {
                kind: ErrorKind::Unavailable,
                code: "BINANCE_PUBLIC_REQUEST_FAILED".into(),
            });
        };
        if r.status != 200 || r.received_at_ns <= 0 || r.bytes.len() > p.limit {
            return Err(invalid());
        }
        let result = match &p.input {
            OperationRequest::Instruments(s) => {
                OperationResult::Instruments(lookup::instruments(&r.bytes, s).ok_or_else(invalid)?)
            }
            OperationRequest::Quotes(s) => {
                OperationResult::Quotes(lookup::quotes(&r.bytes, s).ok_or_else(invalid)?)
            }
            _ => {
                let (role, path) = match route.as_str() {
                    "exchange-info" => (ReferenceRole::SpotExchangeInfo, "/api/v3/exchangeInfo"),
                    "spot-execution-rules" => {
                        (ReferenceRole::SpotExecutionRules, "/api/v3/executionRules")
                    }
                    "usdm-exchange-info" => {
                        (ReferenceRole::UsdmExchangeInfo, "/fapi/v1/exchangeInfo")
                    }
                    "usdm-funding-info" => (ReferenceRole::UsdmFundingInfo, "/fapi/v1/fundingInfo"),
                    _ => return Err(invalid()),
                };
                p.parts.push(ReferencePart {
                    role,
                    source_ref: path.into(),
                    request_parameters: query,
                    original_sha256: original_sha256(&r.bytes),
                    bytes: r.bytes,
                });
                if let Some((route, query)) = p.reads.get(p.index).cloned() {
                    p.waiting = true;
                    return Ok(Progress::Transport(io::Request {
                        id: p.index as u32 + 1,
                        effect: io::TransportEffect::Http(io::HttpRequest {
                            route,
                            method: io::Method::Get,
                            query,
                            body: vec![],
                        }),
                    }));
                }
                let inputs = std::mem::take(&mut p.parts);
                if let Some(scope) = p.scope.take() {
                    OperationResult::Reference(
                        reference::normalize(ReferenceInput { scope, inputs })
                            .ok_or_else(invalid)?,
                    )
                } else {
                    OperationResult::RawReference(inputs)
                }
            }
        };
        Ok(Progress::Done(result))
    }
}
onlyalpha_wasm_guest::source::export!(Provider with_types_in onlyalpha_wasm_guest::source);
onlyalpha_wasm_guest::retain_source_authority_types!();
