//! Recorded Source operations through a generated v3 data-source component.
use super::*;
use crate::{
    ResourceBudget, Result, WasmPluginManager,
    io::{
        AuthenticationFields, IoBudget, Method, Receipt, Response, Route, RouteProtocol, RouteUse,
        Routes, TransportDriver, TransportQueue, TransportRequest, TransportResponse,
    },
    provider::source::exports::onlyalpha::provider::source as wit,
    source_plugin::{
        SourceInstallation, SourceObservation, SourceOutput, SourceRaw, SourceRecorder,
    },
};
use std::collections::VecDeque;
use std::future::{Ready, ready};

#[path = "source_daily_replay_tests.rs"]
mod daily_replay_tests;
#[path = "source_day_tests.rs"]
mod day_tests;
#[path = "source_lookup_tests.rs"]
mod lookup_tests;
#[path = "source_probe_tests.rs"]
mod probe_tests;
#[path = "source_raw_fact_tests.rs"]
mod raw_fact_tests;
#[path = "source_reference_price_tests.rs"]
mod reference_price_tests;
#[path = "source_reference_tests.rs"]
mod reference_tests;
#[path = "source_temporary_tests.rs"]
mod temporary_tests;
#[path = "source_trade_transport_tests.rs"]
mod trade_transport_tests;
#[path = "source_usdm_history_tests.rs"]
mod usdm_history_tests;

#[derive(Clone, Copy, PartialEq, Eq)]
enum FixtureKind {
    Quotes,
    Instruments,
    History,
    BarStream,
    TemporaryHistory,
    TemporaryStream,
    ReferencePrice,
    PublicReferencePrice,
    SpotReferenceCapture,
    UsdmReferenceCapture,
    Trades,
    PublicTrades,
    ForeignVenueTrades,
    Day,
    Usdm,
    SpotProbe,
    SpotHistoryProbe,
    DayProbe,
}

impl FixtureKind {
    fn capability(self) -> (&'static str, wit::Capability) {
        match self {
            Self::Quotes => ("quotes", wit::Capability::Quotes),
            Self::Instruments => ("instruments", wit::Capability::Instruments),
            Self::History => ("history", wit::Capability::History),
            Self::BarStream => ("stream-bars", wit::Capability::StreamBars),
            Self::TemporaryHistory => ("temporary-history", wit::Capability::TemporaryHistory),
            Self::TemporaryStream => ("temporary-stream", wit::Capability::TemporaryStream),
            Self::ReferencePrice | Self::PublicReferencePrice => {
                ("spot-reference-price", wit::Capability::SpotReferencePrice)
            }
            Self::SpotReferenceCapture => ("reference-capture", wit::Capability::ReferenceCapture),
            Self::UsdmReferenceCapture => ("usdm-reference", wit::Capability::UsdmReference),
            Self::Trades | Self::PublicTrades | Self::ForeignVenueTrades => {
                ("spot-trades", wit::Capability::SpotTrades)
            }
            Self::Day => ("historical-day", wit::Capability::HistoricalDay),
            Self::Usdm => ("usdm-history", wit::Capability::UsdmHistory),
            Self::SpotProbe | Self::SpotHistoryProbe | Self::DayProbe => {
                ("probe", wit::Capability::Probe)
            }
        }
    }

    fn source_id(self) -> &'static str {
        if matches!(self, Self::Usdm | Self::UsdmReferenceCapture) {
            "BINANCE_USDM"
        } else {
            "fixture-source"
        }
    }

    fn environment(self) -> &'static str {
        if matches!(
            self,
            Self::Trades
                | Self::Quotes
                | Self::Instruments
                | Self::ForeignVenueTrades
                | Self::PublicTrades
                | Self::History
                | Self::BarStream
                | Self::TemporaryHistory
                | Self::TemporaryStream
                | Self::ReferencePrice
                | Self::PublicReferencePrice
                | Self::SpotReferenceCapture
        ) {
            "GLOBAL"
        } else {
            "test"
        }
    }

    fn identity(self) -> wit::Identity {
        let spot = self.environment() == "GLOBAL";
        wit::Identity {
            provider: if spot { "binance" } else { "fixture" }.into(),
            venue: if spot && self != Self::ForeignVenueTrades {
                "BINANCE"
            } else {
                "XSHG"
            }
            .into(),
            market: if spot { "SPOT" } else { "spot" }.into(),
            environment: self.environment().into(),
            source_id: self.source_id().into(),
        }
    }
}

#[derive(Clone, Copy)]
struct TradeCase {
    claim: i64,
    sequence: i64,
    next_trade: Option<i64>,
    provider_sequence: Option<i64>,
    checkpoint: i64,
    next_checkpoint: i64,
    raw: &'static [u8],
}

fn trade_fact(id: i64, sequence: i64) -> Value {
    json!({"trade": {
        "instrument": "BTCUSDT.BINANCE", "trade-id": id.to_string(), "source": "BINANCE_SPOT",
        "sequence": sequence.to_string(), "event-at": "1970-01-01T00:00:01Z", "initialized-at": "1970-01-01T00:00:01Z",
        "price": ["10", 2], "quantity": ["1", 0], "aggressor": "BUY"
    }})
}

fn fixture_steps(skip_finish: bool, trade: Option<TradeCase>) -> Vec<Value> {
    let transport = if trade.is_some() {
        rest_read(7, "history", &[("symbol", "BTCUSDT"), ("limit", "2")])
    } else {
        kline_page(7, "0", "59999")
    };
    let facts = trade.map_or_else(Vec::new, |test| {
        let mut facts = vec![trade_fact(test.claim, test.sequence)];
        if let Some(next) = test.next_trade {
            facts.push(trade_fact(next, next));
        }
        facts
    });
    let observation = json!({"record-observation": {
        "request-id": 7, "stream-id": if trade.is_some() {"source"} else {"rest"},
        "event-type": if trade.is_some() {"page"} else {"/api/v3/klines"}, "facts": facts,
        "provider-sequence": trade.and_then(|test| test.provider_sequence),
    }});
    let (finish, complete) = if let Some(test) = trade {
        let first = json!({"trade-event": {"state": "ready", "checkpoint-id": test.checkpoint,
            "observed": { "receipts": [{"sequence": 1, "sha256": receipt().sha256},
                                      {"sequence": 2, "sha256": page_receipt(2).sha256}], "facts": facts } }});
        let later = json!({"trade-event": {"state": "lost", "checkpoint-id": test.next_checkpoint,
            "observed": { "receipts": [], "facts": [] } } });
        (first, later)
    } else {
        (
            json!({"finish-recording": null}),
            json!({"done": {"bars": []}}),
        )
    };
    let mut steps = vec![transport, observation];
    if trade.is_some() {
        steps.extend([
            json!({"transport":{"id":8,"effect":{"open-stream":["ws",TOPIC]}}}),
            json!({"transport":{"id":9,"effect":{"receive-stream":0}}}),
            observe(9, &[]),
        ]);
    }
    if !skip_finish {
        steps.push(finish);
    }
    steps.push(complete);
    steps
}

fn artifact(kind: FixtureKind, steps: &[Value], normalized: Option<&Value>) -> Vec<u8> {
    let (resolve, package) = contract();
    let world = resolve.packages[package].worlds["data-source-provider"];
    let (key, WorldItem::Interface { id, .. }) =
        resolve.worlds[world].exports.iter().next().unwrap()
    else {
        unreachable!()
    };
    let source = &resolve.interfaces[*id];
    let authority = &resolve.interfaces[resolve.packages[package].interfaces["authority"]];
    let authority_key = resolve.worlds[world].imports.keys().next().unwrap();
    let mut module = String::from("(module\n");
    for resource in authority
        .types
        .values()
        .filter(|resource| matches!(resolve.types[**resource].kind, TypeDefKind::Resource))
    {
        let (namespace, intrinsic) = resolve.wasm_import_name(
            ABI,
            WasmImport::ResourceIntrinsic {
                interface: Some(authority_key),
                resource: *resource,
                intrinsic: ResourceIntrinsic::ImportedDrop,
            },
        );
        let name = resolve.types[*resource].name.as_deref().unwrap();
        writeln!(
            module,
            "(import {namespace:?} {intrinsic:?} (func ${name}-drop (param i32)))"
        )
        .unwrap();
    }
    for name in ["source-session", "operation"] {
        guest_resource_new(&mut module, &resolve, key, source.types[name]);
    }
    module.push_str(&memory(
        &resolve.wasm_export_name(ABI, WasmExport::Memory),
        &resolve.wasm_export_name(ABI, WasmExport::Realloc),
    ));
    module.push_str("(global $step (mut i32) (i32.const 0))\n");
    let mut image = Image::new(&resolve);
    let capabilities = [kind.capability().0];
    let probe = probe_tests::guest_declaration(kind);
    let metadata = image.put(
        source.functions["metadata"].result.unwrap(),
        &json!({
            "plugin-id": "integration-source", "implementation": "fixture", "version": "1",
            "capabilities": capabilities, "probe":probe,
        }),
    );
    let identity = kind.identity();
    let profile_value = json!({"identity": {"provider": identity.provider, "venue": identity.venue, "market": identity.market, "environment": identity.environment, "source-id": identity.source_id},
        "normalizer": "fixture", "capabilities": capabilities, "resume-max-bars": 5, "constructions": []});
    let profile = image.put(
        source.functions["[method]source-session.profile"]
            .result
            .unwrap(),
        &profile_value,
    );
    let validated = image.put(
        source.functions["validate-config"].result.unwrap(),
        &profile_value,
    );
    let create_type = source.functions["create"].result.unwrap();
    let create = image.put(create_type, &Value::Null);
    let session = create + image.payload(create_type);
    let start_func = &source.functions["[method]source-session.start"];
    let start_type = start_func.result.unwrap();
    let started = image.put(start_type, &Value::Null);
    let operation = started + image.payload(start_type);
    let start_sig = resolve.wasm_signature(ABI.export_variant(), start_func);
    assert!(start_sig.indirect_params);
    let start_offsets = image
        .layout
        .field_offsets(start_func.params.iter().map(|param| &param.ty));
    let start_read = start_offsets[2].0.size_wasm32();
    let step_func = &source.functions["[method]operation.step"];
    let step_type = step_func.result.unwrap();
    let mut returns = String::new();
    for (index, value) in steps.iter().enumerate() {
        let address = image.put(step_type, value);
        writeln!(
            returns,
            "(if (i32.eq (global.get $step) (i32.const {})) (then (return (i32.const {address}))))",
            index + 1
        )
        .unwrap();
    }
    let step_sig = resolve.wasm_signature(ABI.export_variant(), step_func);
    let (step_read, step_record) = if step_sig.indirect_params {
        let offsets = image
            .layout
            .field_offsets(step_func.params.iter().map(|param| &param.ty));
        let read = offsets[2].0.size_wasm32();
        let record = offsets[3].0.size_wasm32() + image.payload(step_func.params[3].ty);
        (
            format!("(i32.load offset={read} (local.get 0))"),
            format!("(i32.load offset={record} (local.get 0))"),
        )
    } else {
        let read = step_sig.params.len() - 3;
        let record = step_sig.params.len() - 1;
        (
            format!("(local.get {read})"),
            format!("(local.get {record})"),
        )
    };
    let record_drop = if matches!(
        kind,
        FixtureKind::History
            | FixtureKind::Trades
            | FixtureKind::PublicTrades
            | FixtureKind::ForeignVenueTrades
            | FixtureKind::BarStream
            | FixtureKind::Usdm
            | FixtureKind::ReferencePrice
            | FixtureKind::PublicReferencePrice
    ) {
        format!("(call $source-record-drop {step_record})")
    } else {
        String::new()
    };
    for func in source.functions.values() {
        let export = resolve.wasm_export_name(
            ABI,
            WasmExport::Func {
                interface: Some(key),
                func,
                kind: WasmExportKind::Normal,
            },
        );
        let body = match func.name.as_str() {
            "metadata" => format!("(i32.const {metadata})"),
            "validate-config" => format!("(i32.const {validated})"),
            "normalize-reference"
                if normalized.is_some()
                    && matches!(
                        kind,
                        FixtureKind::SpotReferenceCapture | FixtureKind::UsdmReferenceCapture
                    ) =>
            {
                format!(
                    "(i32.const {})",
                    image.put(func.result.unwrap(), normalized.unwrap())
                )
            }
            "normalize-usdm-source-row" if normalized.is_some() && kind == FixtureKind::Usdm => {
                format!(
                    "(i32.const {})",
                    image.put(func.result.unwrap(), normalized.unwrap())
                )
            }
            "[method]source-session.day-queries" | "[method]source-session.replay-day"
                if kind == FixtureKind::Day && normalized.is_some() =>
            {
                let method = func.name.rsplit('.').next().unwrap();
                format!(
                    "(i32.const {})",
                    image.put(func.result.unwrap(), &normalized.unwrap()[method])
                )
            }
            "[method]source-session.profile" => format!("(i32.const {profile})"),
            "create" => format!(
                "(i32.store (i32.const {session}) (call $source-session-new (i32.const 81))) (i32.const {create})"
            ),
            "[method]source-session.start" => format!(
                "(call $source-read-drop (i32.load offset={start_read} (local.get 0))) (i32.store (i32.const {operation}) (call $operation-new (i32.const 82))) (i32.const {started})"
            ),
            "[method]operation.step" => format!(
                r#"
                (call $source-read-drop {step_read})
                {record_drop}
                (global.set $step (i32.add (global.get $step) (i32.const 1)))
                {returns}
                unreachable
            "#
            ),
            _ => "unreachable".into(),
        };
        core_function(&mut module, &resolve, func, &export, &body);
        let post = resolve.wasm_export_name(
            ABI,
            WasmExport::Func {
                interface: Some(key),
                func,
                kind: WasmExportKind::PostReturn,
            },
        );
        let sig = resolve.wasm_signature(ABI.export_variant(), func);
        writeln!(
            module,
            "(func (export {post:?}) (param {}))",
            flats(&sig.results)
        )
        .unwrap();
    }
    for name in ["source-session", "operation"] {
        let destructor = resolve.wasm_export_name(
            ABI,
            WasmExport::ResourceDtor {
                interface: key,
                resource: source.types[name],
            },
        );
        writeln!(module, "(func (export {destructor:?}) (param i32))").unwrap();
    }
    let initialize = resolve.wasm_export_name(ABI, WasmExport::Initialize);
    writeln!(module, "(func (export {initialize:?}))\n{})", image.data()).unwrap();
    let mut module = wat::parse_str(module).unwrap();
    embed_component_metadata(&mut module, &resolve, world, StringEncoding::UTF8, true).unwrap();
    ComponentEncoder::default()
        .module(&module)
        .unwrap()
        .validate(true)
        .encode()
        .unwrap()
}

fn source_verifier_fixture(
    world_name: &str,
    mut body: impl FnMut(&str, &wit_parser::Function, &mut Image<'_>, &wit_parser::Resolve) -> String,
) -> Vec<u8> {
    let (resolve, package) = contract();
    let world = resolve.packages[package].worlds[world_name];
    let mut module = String::from("(module\n");
    module.push_str(&memory(
        &resolve.wasm_export_name(ABI, WasmExport::Memory),
        &resolve.wasm_export_name(ABI, WasmExport::Realloc),
    ));
    let mut image = Image::new(&resolve);
    module.push_str(
        r#"
        (func $equals (param $actual i32) (param $expected i32) (param $len i32) (result i32)
            (local $i i32)
            (block $done
                (loop $loop
                    (br_if $done (i32.eq (local.get $i) (local.get $len)))
                    (if (i32.ne
                        (i32.load8_u (i32.add (local.get $actual) (local.get $i)))
                        (i32.load8_u (i32.add (local.get $expected) (local.get $i))))
                        (then (return (i32.const 0))))
                    (local.set $i (i32.add (local.get $i) (i32.const 1)))
                    (br $loop)))
            (i32.const 1))
    "#,
    );
    let (key, WorldItem::Interface { id, .. }) =
        resolve.worlds[world].exports.iter().next().unwrap()
    else {
        panic!("expected a verifier interface");
    };
    for function in resolve.interfaces[*id].functions.values() {
        let abi_name = |kind| {
            resolve.wasm_export_name(
                ABI,
                WasmExport::Func {
                    interface: Some(key),
                    func: function,
                    kind,
                },
            )
        };
        let code = body(&function.name, function, &mut image, &resolve);
        core_function(
            &mut module,
            &resolve,
            function,
            &abi_name(WasmExportKind::Normal),
            &code,
        );
        let post = abi_name(WasmExportKind::PostReturn);
        let signature = resolve.wasm_signature(ABI.export_variant(), function);
        writeln!(
            module,
            "(func (export {post:?}) (param {}))",
            flats(&signature.results)
        )
        .unwrap();
    }
    let initialize = resolve.wasm_export_name(ABI, WasmExport::Initialize);
    writeln!(module, "(func (export {initialize:?}))\n{})", image.data()).unwrap();
    let mut module = wat::parse_str(module).unwrap();
    embed_component_metadata(&mut module, &resolve, world, StringEncoding::UTF8, true).unwrap();
    ComponentEncoder::default()
        .module(&module)
        .unwrap()
        .validate(true)
        .encode()
        .unwrap()
}

struct Driver {
    calls: usize,
    replies: VecDeque<TransportResponse>,
}

impl TransportDriver for Driver {
    type Response = Ready<TransportResponse>;

    fn start_read(
        &mut self,
        request: &TransportRequest,
        _: u64,
        _: usize,
    ) -> Result<Self::Response> {
        let reply = self.replies.pop_front().expect("unexpected Source read");
        match (request, &reply) {
            (
                TransportRequest::Http(_),
                TransportResponse::Http(_)
                | TransportResponse::Unavailable
                | TransportResponse::TimedOut
                | TransportResponse::OutcomeUnknown,
            ) => {}
            (TransportRequest::Open { subscribe, route }, TransportResponse::Opened(42)) => {
                assert_eq!(
                    subscribe,
                    match route.key.as_str() {
                        "depth" => DEPTH_TOPIC,
                        "kline-stream" => KLINE_TOPIC,
                        "reference-stream" => REFERENCE_TOPIC,
                        _ => TOPIC,
                    }
                )
            }
            (
                TransportRequest::Receive { stream: 42 },
                TransportResponse::Message(_)
                | TransportResponse::Ended
                | TransportResponse::Unavailable
                | TransportResponse::TimedOut
                | TransportResponse::OutcomeUnknown,
            ) => {}
            _ => panic!("unexpected Source transport {request:?}"),
        }
        self.calls += 1;
        Ok(ready(reply))
    }

    fn release_stream(&mut self, stream: u64) {
        assert_eq!(stream, 42);
    }
}

#[derive(Default)]
struct Capture {
    rows: Vec<SourceObservation>,
    reads: usize,
    fail_append: bool,
    fail_read: bool,
    missing_page: bool,
    finished: bool,
}

fn receipt() -> Receipt {
    page_receipt(1)
}

fn page_receipt(sequence: u64) -> Receipt {
    Receipt {
        sequence,
        sha256: format!("{sequence:064x}"),
    }
}

impl SourceRecorder for Capture {
    fn capture_id(&self) -> &str {
        "capture"
    }

    fn append(&mut self, observation: &SourceObservation) -> Result<Receipt> {
        if self.fail_append {
            return Err(crate::broker_plugin::failure("FIXTURE_WRITE_UNKNOWN"));
        }
        self.rows.push(observation.clone());
        Ok(page_receipt(self.rows.len() as u64))
    }

    fn read_confirmed(&mut self, requested: &Receipt) -> Result<SourceObservation> {
        self.reads += 1;
        if self.fail_read {
            return Err(crate::broker_plugin::failure("FIXTURE_READ_UNKNOWN"));
        }
        assert_eq!(*requested, page_receipt(requested.sequence));
        Ok(self.rows[requested.sequence as usize - 1].clone())
    }

    fn finish(&mut self, request: &wit::OperationRequest, receipts: &[Receipt]) -> Result<()> {
        assert!(self.rows.iter().all(|row| &row.operation == request));
        assert_eq!(
            receipts,
            (1..=self.rows.len() as u64)
                .map(page_receipt)
                .collect::<Vec<_>>()
        );
        if self.missing_page {
            return Err(crate::broker_plugin::failure("FIXTURE_HISTORY_GAP"));
        }
        self.finished = true;
        Ok(())
    }

    fn confirm_stream_ready(
        &mut self,
        input: &wit::OperationRequest,
        receipts: &[Receipt],
        checkpoint: Option<i64>,
    ) -> Result<()> {
        if matches!(input, wit::OperationRequest::StreamBars(_)) {
            let rows = &self.rows;
            let last = rows.last().expect("Ready needs the current REST baseline");
            assert!(matches!(last.raw, SourceRaw::Http(_)));
            assert_eq!(receipts.last(), Some(&page_receipt(rows.len() as u64)));
            assert_eq!(checkpoint, None);
            self.finished = true;
            return Ok(());
        }
        assert!(matches!(input, wit::OperationRequest::SpotTradeStream(_)));
        assert_eq!(receipts, &[receipt(), page_receipt(2)]);
        assert!(matches!(&self.rows[1].raw, SourceRaw::Frame(f) if f.bytes == TRADE_ACK));
        let row = &self.rows[0];
        assert_eq!(checkpoint, row.value.provider_sequence);
        assert_eq!(row.value.event_ns, Some(1_000_000_000));
        self.finished = true;
        Ok(())
    }
}

fn instrument() -> wit::Instrument {
    let currency = |code: &str| wit::Currency {
        code: code.into(),
        precision: 2,
        kind: "CRYPTO".into(),
    };
    wit::Instrument {
        id: "BTCUSDT.BINANCE".into(),
        raw_symbol: "BTCUSDT".into(),
        asset_class: "CRYPTOCURRENCY".into(),
        instrument_type: "CRYPTO_SPOT".into(),
        market_type: "CASH".into(),
        quote_currency: currency("USDT"),
        settlement_currency: currency("USDT"),
        base_currency: Some(currency("BTC")),
        margin_currency: None,
        price_precision: 2,
        quantity_precision: 0,
        tick_size: ("0.01".into(), 2),
        step_size: ("1".into(), 0),
        multiplier: "1".into(),
        minimum_quantity: None,
        maximum_quantity: None,
        minimum_notional: None,
        maximum_notional: None,
        minimum_price: None,
        maximum_price: None,
        lot_size: None,
        version: "1".into(),
        activation: None,
        effective_from: None,
        effective_to: None,
        timezone: "Etc/UTC".into(),
        calendar_id: None,
        session_profile: None,
        status: "ACTIVE".into(),
    }
}

fn exercise(skip_finish: bool, status: u16, recorder: &mut Capture) -> Result<SourceOutput> {
    execute(skip_finish, status, recorder, None, false)
}

const TOPIC: &[u8] = br#"{"method":"SUBSCRIBE","params":["btcusdt@trade"],"id":1}"#;
const TRADE_ACK: &[u8] = br#"{"result":null,"id":1}"#;
const KLINE_TOPIC: &[u8] = br#"{"method":"SUBSCRIBE","params":["btcusdt@kline_1m"],"id":1}"#;
const DEPTH_TOPIC: &[u8] = br#"{"method":"SUBSCRIBE","params":["600000@depth5@100ms"],"id":1}"#;
const REFERENCE_TOPIC: &[u8] =
    br#"{"method":"SUBSCRIBE","params":["btcusdt@referencePrice"],"id":1}"#;

fn http_route(key: &str, path: &str, query_keys: &[&str]) -> Route {
    Route {
        key: key.into(),
        host: "fixture.invalid".into(),
        port: 443,
        path: path.into(),
        purpose: RouteUse::SourceRead,
        protocol: RouteProtocol::Https {
            method: Method::Get,
            query_keys: query_keys.iter().map(|s| (*s).to_owned()).collect(),
        },
        credential: None,
        authentication: AuthenticationFields::default(),
    }
}

fn load_fixture(spot: bool, steps: &[Value]) -> crate::source_plugin::WasmSourceSession {
    let kind = if spot {
        FixtureKind::Trades
    } else {
        FixtureKind::History
    };
    load_source_fixture(kind, steps, None)
}

fn daily_route() -> Route {
    Route {
        protocol: RouteProtocol::Https {
            method: Method::Post,
            query_keys: vec![],
        },
        ..http_route("daily", "/", &[])
    }
}

fn load_day_fixture(steps: &[Value]) -> crate::source_plugin::WasmSourceSession {
    load_source_fixture(FixtureKind::Day, steps, None)
}

fn load_usdm_fixture(result: Value) -> crate::source_plugin::WasmSourceSession {
    load_source_fixture(FixtureKind::Usdm, &[], Some(&result))
}

fn load_source_fixture(
    kind: FixtureKind,
    steps: &[Value],
    normalized: Option<&Value>,
) -> crate::source_plugin::WasmSourceSession {
    load_source_fixture_with_verifier(kind, steps, normalized, None)
}

fn load_source_fixture_with_verifier(
    kind: FixtureKind,
    steps: &[Value],
    normalized: Option<&Value>,
    verifier: Option<&[u8]>,
) -> crate::source_plugin::WasmSourceSession {
    try_load_source_fixture(
        kind,
        steps,
        normalized,
        verifier,
        verifier.map(crate::sha256_hex),
    )
    .unwrap()
}

fn try_load_source_fixture(
    kind: FixtureKind,
    steps: &[Value],
    normalized: Option<&Value>,
    verifier: Option<&[u8]>,
    verifier_sha256: Option<String>,
) -> Result<crate::source_plugin::WasmSourceSession> {
    let manager = WasmPluginManager::new(ResourceBudget::default()).unwrap();
    load_source_fixture_in(&manager, kind, steps, normalized, verifier, verifier_sha256)
}

fn load_source_fixture_in(
    manager: &WasmPluginManager,
    kind: FixtureKind,
    steps: &[Value],
    normalized: Option<&Value>,
    verifier: Option<&[u8]>,
    verifier_sha256: Option<String>,
) -> Result<crate::source_plugin::WasmSourceSession> {
    load_source_fixture_at_day_route(
        manager,
        kind,
        steps,
        normalized,
        verifier,
        verifier_sha256,
        daily_route(),
    )
}

fn load_source_fixture_at_day_route(
    manager: &WasmPluginManager,
    kind: FixtureKind,
    steps: &[Value],
    normalized: Option<&Value>,
    verifier: Option<&[u8]>,
    verifier_sha256: Option<String>,
    daily_route: Route,
) -> Result<crate::source_plugin::WasmSourceSession> {
    use crate::source_plugin::{SourceVerifierInstallation, SourceVerifierWorld};
    let world = match kind {
        FixtureKind::Day if normalized.is_some() => SourceVerifierWorld::Daily,
        FixtureKind::SpotReferenceCapture | FixtureKind::UsdmReferenceCapture => {
            SourceVerifierWorld::Reference
        }
        _ => SourceVerifierWorld::Lookup,
    };
    let verifiers = match (verifier, verifier_sha256.as_deref()) {
        (Some(bytes), Some(artifact_sha256)) => vec![SourceVerifierInstallation {
            world,
            bytes,
            artifact_sha256,
        }],
        (None, None) => Vec::new(),
        _ => panic!("fixture must provide original bytes and a separate digest"),
    };
    load_source_fixture_with_installations(
        manager,
        kind,
        steps,
        normalized,
        &verifiers,
        daily_route,
    )
}

fn load_source_fixture_with_installations(
    manager: &WasmPluginManager,
    kind: FixtureKind,
    steps: &[Value],
    normalized: Option<&Value>,
    verifiers: &[crate::source_plugin::SourceVerifierInstallation<'_>],
    daily_route: Route,
) -> Result<crate::source_plugin::WasmSourceSession> {
    let wasm = artifact(kind, steps, normalized);
    let capabilities = vec![kind.capability().1];
    let probe = probe_tests::host_declaration(kind);
    manager.load_source(
        &wasm,
        verifiers,
        SourceInstallation {
            artifact_sha256: crate::sha256_hex(&wasm),
            declaration: wit::Declaration {
                plugin_id: "integration-source".into(),
                implementation: "fixture".into(),
                version: "1".into(),
                capabilities: capabilities.clone(),
                probe,
            },
            configuration: match kind {
                FixtureKind::Day | FixtureKind::DayProbe => {
                    wit::Configuration::HistoricalDay(wit::TushareDayConfig {
                        venue: "XSHG".into(),
                        adjustment: match normalized.and_then(|value| value["adjustment"].as_str())
                        {
                            Some("forward") => wit::Adjustment::Forward,
                            Some("backward") => wit::Adjustment::Backward,
                            _ => wit::Adjustment::Raw,
                        },
                        history_policy: wit::HistoryPolicy::PreferCache,
                    })
                }
                FixtureKind::Usdm | FixtureKind::UsdmReferenceCapture => {
                    wit::Configuration::Usdm(wit::BinanceUsdmConfig {
                        rest_base_url: "https://fixture.invalid".into(),
                        timeout_ns: 100,
                        max_response_bytes: 2048,
                        rest_page_size: 2,
                    })
                }
                _ => wit::Configuration::Spot(wit::BinanceSpotConfig {
                    environment: kind.environment().into(),
                    endpoint_profile: match kind {
                        FixtureKind::ReferencePrice
                        | FixtureKind::Quotes
                        | FixtureKind::Instruments
                        | FixtureKind::SpotReferenceCapture
                        | FixtureKind::Trades
                        | FixtureKind::ForeignVenueTrades
                        | FixtureKind::History
                        | FixtureKind::BarStream
                        | FixtureKind::TemporaryHistory
                        | FixtureKind::TemporaryStream => "STANDARD",
                        FixtureKind::PublicReferencePrice | FixtureKind::PublicTrades => {
                            "PUBLIC_MARKET_DATA"
                        }
                        _ => "fixture",
                    }
                    .into(),
                    timeout_ns: 100,
                    max_response_bytes: 2048,
                    max_message_bytes: 2048,
                    rest_page_size: 2,
                    resume_max_bars: 5,
                    reconnect_initial_ns: 1,
                    reconnect_max_ns: 2,
                    recovery_buffer_events: 1,
                }),
            },
            profile: wit::SourceProfile {
                identity: kind.identity(),
                normalizer: "fixture".into(),
                capabilities,
                resume_max_bars: 5,
                constructions: vec![],
            },
            routes: Routes::new([
                http_route(
                    "spot-execution-rules",
                    "/api/v3/executionRules",
                    &["symbols"],
                ),
                http_route("ticker", "/api/v3/ticker/24hr", &["symbols"]),
                http_route("usdm-exchange-info", "/fapi/v1/exchangeInfo", &[]),
                http_route("usdm-funding-info", "/fapi/v1/fundingInfo", &[]),
                http_route("usdm-leverage-brackets", "/fapi/v1/leverageBracket", &[]),
                http_route(
                    "usdm-contract",
                    "/fapi/v1/klines",
                    &["symbol", "interval", "startTime", "endTime", "limit"],
                ),
                http_route(
                    "usdm-mark",
                    "/fapi/v1/markPriceKlines",
                    &["symbol", "interval", "startTime", "endTime", "limit"],
                ),
                http_route(
                    "usdm-index",
                    "/fapi/v1/indexPriceKlines",
                    &["pair", "interval", "startTime", "endTime", "limit"],
                ),
                http_route(
                    "usdm-funding",
                    "/fapi/v1/fundingRate",
                    &["symbol", "startTime", "endTime", "limit"],
                ),
                http_route(
                    "history",
                    if kind == FixtureKind::Trades {
                        "/api/v3/trades"
                    } else {
                        "/history"
                    },
                    &["symbol", "limit"],
                ),
                http_route(
                    "locate",
                    "/api/v3/aggTrades",
                    &["symbol", "startTime", "endTime", "limit"],
                ),
                http_route(
                    "trades",
                    "/api/v3/historicalTrades",
                    &["symbol", "fromId", "limit"],
                ),
                daily_route,
                http_route("ping", "/api/v3/ping", &[]),
                http_route("time", "/api/v3/time", &[]),
                http_route("reference-price", "/api/v3/referencePrice", &["symbol"]),
                Route {
                    protocol: RouteProtocol::Wss {
                        subscribe: REFERENCE_TOPIC.to_vec(),
                        control: None,
                    },
                    ..http_route("reference-stream", "/ws", &[])
                },
                http_route(
                    "exchange-info",
                    "/api/v3/exchangeInfo",
                    &["symbols", "showPermissionSets", "permissions"],
                ),
                http_route(
                    "klines",
                    "/api/v3/klines",
                    &["symbol", "interval", "startTime", "endTime", "limit"],
                ),
                Route {
                    protocol: RouteProtocol::Wss {
                        subscribe: KLINE_TOPIC.to_vec(),
                        control: None,
                    },
                    ..http_route("kline-stream", "/ws", &[])
                },
                Route {
                    protocol: RouteProtocol::Wss {
                        subscribe: TOPIC.to_vec(),
                        control: None,
                    },
                    ..http_route("ws", "/ws", &[])
                },
                Route {
                    protocol: RouteProtocol::Wss {
                        subscribe: DEPTH_TOPIC.to_vec(),
                        control: None,
                    },
                    ..http_route("depth", "/ws", &[])
                },
            ])
            .unwrap(),
            queue: TransportQueue::new(1, 1).unwrap(),
            io_budget: IoBudget {
                timeout_ns: 100,
                requests: 8,
                request_bytes: 256,
                response_bytes: 2048,
                output_bytes: 8192,
                streams: 1,
            },
            component_handles: 16,
            reference_routes: match kind {
                FixtureKind::SpotReferenceCapture => vec![
                    (wit::ReferenceRole::SpotExchangeInfo, "exchange-info".into()),
                    (
                        wit::ReferenceRole::SpotExecutionRules,
                        "spot-execution-rules".into(),
                    ),
                ],
                FixtureKind::UsdmReferenceCapture => vec![
                    (
                        wit::ReferenceRole::UsdmExchangeInfo,
                        "usdm-exchange-info".into(),
                    ),
                    (
                        wit::ReferenceRole::UsdmFundingInfo,
                        "usdm-funding-info".into(),
                    ),
                ],
                _ => vec![],
            },
        },
        None,
    )
}

fn execute(
    skip_finish: bool,
    status: u16,
    recorder: &mut Capture,
    trade: Option<TradeCase>,
    consume_next: bool,
) -> Result<SourceOutput> {
    let mut session = load_fixture(trade.is_some(), &fixture_steps(skip_finish, trade));
    let mut driver = Driver {
        calls: 0,
        replies: [TransportResponse::Http(Response {
            status,
            received_at_ns: if trade.is_some() { 30 } else { 60_000_000_001 },
            retry_after_ms: None,
            bytes: trade.map_or(&b"[]"[..], |test| test.raw).to_vec(),
        })]
        .into(),
    };
    let mut operation_input = wit::OperationRequest::History(spot_bar_history(60_000));
    if trade.is_some() {
        driver.replies.extend([
            TransportResponse::Opened(42),
            TransportResponse::Message(crate::io::StreamFrame {
                kind: crate::io::FrameKind::Text,
                received_at_ns: 31,
                bytes: TRADE_ACK.to_vec(),
            }),
        ]);
        operation_input = wit::OperationRequest::SpotTradeStream(wit::SpotTradeStream {
            instrument: instrument(),
            baseline: wit::TradeBaseline::Required,
        });
    }
    let output = {
        let mut operation = session
            .start(
                operation_input,
                &mut driver,
                &super::super::Clock,
                Some(recorder),
            )
            .unwrap();
        let first = super::super::immediately(operation.next());
        if consume_next {
            assert!(
                matches!(first.unwrap(), SourceOutput::Trades(event) if event.checkpoint_id == Some(7))
            );
            super::super::immediately(operation.next())
        } else {
            first
        }
    };
    assert_eq!(
        driver.calls,
        if trade.is_some() && !recorder.rows.is_empty() {
            3
        } else {
            1
        }
    );
    output
}

#[test]
fn trade_stream_derives_the_checkpoint_from_exact_confirmed_raw_trades() {
    let original = TradeCase {
        claim: 7,
        sequence: 7,
        next_trade: None,
        provider_sequence: None,
        checkpoint: 7,
        next_checkpoint: 7,
        raw: br#"[{"id":7,"price":"10.000000","qty":"1.000000","time":1000,"isBuyerMaker":false}]"#,
    };
    let mut recorder = Capture::default();
    let stopped = execute(false, 200, &mut recorder, Some(original), true).unwrap();
    assert!(
        matches!(stopped, SourceOutput::Trades(event) if event.state == wit::TradeContinuity::Lost && event.checkpoint_id == Some(7))
    );
    assert!(recorder.finished);
    assert_eq!(
        recorder.rows[0].value.provider_event_id.as_deref(),
        Some("7")
    );

    for (case, next, code) in [
        (
            TradeCase {
                next_trade: Some(9),
                raw: br#"[{"id":7,"price":"10.00","qty":"1","time":1000,"isBuyerMaker":false},{"id":9,"price":"10.00","qty":"1","time":1000,"isBuyerMaker":false}]"#,
                ..original
            },
            false,
            "WASM_SOURCE_TRADE_GAP",
        ),
        (
            TradeCase { provider_sequence: Some(8), ..original },
            false,
            "WASM_SOURCE_TRADE_METADATA",
        ),
        (
            TradeCase {
                claim: 8,
                ..original
            },
            false,
            "WASM_SOURCE_TRADE_FACT",
        ),
        (
            TradeCase {
                sequence: 8,
                ..original
            },
            false,
            "WASM_SOURCE_TRADE_FACT",
        ),
        (
            TradeCase {
                checkpoint: 8,
                ..original
            },
            false,
            "WASM_SOURCE_TRADE_CHECKPOINT",
        ),
        (
            TradeCase {
                next_checkpoint: 8,
                ..original
            },
            true,
            "WASM_SOURCE_TRADE_CHECKPOINT",
        ),
    ] {
        let mut capture = Capture::default();
        let error = execute(false, 200, &mut capture, Some(case), next)
            .unwrap_err()
            .to_string();
        assert!(error.contains(code), "{error}");
        if matches!(code, "WASM_SOURCE_TRADE_FACT" | "WASM_SOURCE_TRADE_GAP" | "WASM_SOURCE_TRADE_METADATA") {
            assert!(capture.rows.is_empty());
        }
    }
}

#[test]
fn recorded_empty_history_requires_the_original_successful_page_and_finish() {
    let mut capture = Capture::default();
    assert!(
        matches!(exercise(false, 200, &mut capture).unwrap(), SourceOutput::Finished(wit::OperationResult::Bars(bars)) if bars.is_empty())
    );
    assert!(capture.finished);
    assert!(matches!(&capture.rows[0].raw, SourceRaw::Http(raw) if raw.bytes == b"[]"));
    for (skip_finish, status, mut capture, expected) in [
        (true, 200, Capture::default(), "WASM_SOURCE_FINISH_RELATION"),
        (
            false,
            503,
            Capture::default(),
            "MARKET_DATA_SOURCE_UNAVAILABLE",
        ),
        (
            false,
            200,
            Capture {
                missing_page: true,
                ..Capture::default()
            },
            "FIXTURE_HISTORY_GAP",
        ),
        (
            false,
            200,
            Capture {
                fail_append: true,
                ..Capture::default()
            },
            "FIXTURE_WRITE_UNKNOWN",
        ),
    ] {
        let error = exercise(skip_finish, status, &mut capture)
            .unwrap_err()
            .to_string();
        assert!(error.contains(expected), "{error}");
        assert!(!capture.finished);
        if status == 503 {
            assert_eq!(capture.reads, 1);
            assert!(
                matches!(capture.rows.as_slice(), [row] if row.value.facts.is_empty()
                && matches!(&row.raw, SourceRaw::Http(r) if r.status == 503 && r.bytes == b"[]"))
            );
        }
    }
}

fn rest_read(id: u32, route: &str, query: &[(&str, &str)]) -> Value {
    json!({"transport":{"id":id,"effect":{"http":{"route":route,"method":"get","query":query,"body":[]}}}})
}

fn spot_bar_history(end_ms: i64) -> wit::MarketHistory {
    wit::MarketHistory {
        instrument: instrument(),
        minutes: 1,
        start_ms: 0,
        end_ms,
    }
}

fn kline_page(id: u32, start: &str, end: &str) -> Value {
    rest_read(
        id,
        "klines",
        &[
            ("symbol", "BTCUSDT"),
            ("interval", "1m"),
            ("startTime", start),
            ("endTime", end),
            ("limit", "2"),
        ],
    )
}

fn trade_page(id: u32, from: &str, limit: &str) -> Value {
    rest_read(
        id,
        "trades",
        &[("symbol", "BTCUSDT"), ("fromId", from), ("limit", limit)],
    )
}

fn observe(id: u32, facts: &[Value]) -> Value {
    json!({"record-observation":{"request-id":id, "stream-id":"source", "event-type":"trade", "facts":facts}})
}

fn finite_result(coverage: Value, facts: &[Value], pages: u64) -> Value {
    let receipts: Vec<_> = (1..=pages)
        .map(|sequence| json!({"sequence":sequence, "sha256":page_receipt(sequence).sha256}))
        .collect();
    let trades: Vec<_> = facts.iter().map(|fact| &fact["trade"]).collect();
    json!({"done":{"trades":{"coverage":coverage, "receipts":receipts, "trades":trades}}})
}

fn raw_trade(id: i64, time: i64) -> Value {
    json!({"id":id,"time":time,"price":"10.00","qty":"1","isBuyerMaker":false})
}

fn http_response(page: Value) -> TransportResponse {
    TransportResponse::Http(Response {
        status: 200,
        received_at_ns: 30,
        retry_after_ms: None,
        bytes: serde_json::to_vec(&page).unwrap(),
    })
}

fn run_spot(
    input: wit::OperationRequest,
    steps: &[Value],
    replies: Vec<TransportResponse>,
    capture: &mut Capture,
) -> Result<SourceOutput> {
    let mut session = load_fixture(true, steps);
    let mut driver = Driver {
        calls: 0,
        replies: replies.into(),
    };
    let mut op = session.start(input, &mut driver, &super::super::Clock, Some(capture))?;
    super::super::immediately(op.next())
}

fn trade_requests(asset: &wit::Instrument) -> [wit::OperationRequest; 4] {
    [
        wit::OperationRequest::SpotTradeHistory(wit::SpotTradeWindow {
            instrument: asset.clone(),
            start_ms: 1000,
            end_ms: 1001,
        }),
        wit::OperationRequest::SpotTradeSuffix(wit::SpotTradeSuffix {
            instrument: asset.clone(),
            first_id: 7,
            last_id: 7,
        }),
        wit::OperationRequest::SpotTradeStream(wit::SpotTradeStream {
            instrument: asset.clone(),
            baseline: wit::TradeBaseline::Required,
        }),
        wit::OperationRequest::SpotFacts((asset.clone(), wit::SpotFactFamily::Trades)),
    ]
}

#[test]
fn every_trade_entry_binds_the_spot_instrument_venue_and_endpoint_capability_before_io() {
    let mut standard = load_fixture(true, &[]);
    let mut public = load_source_fixture(FixtureKind::PublicTrades, &[], None);
    let mut foreign = load_source_fixture(FixtureKind::ForeignVenueTrades, &[], None);
    let mut receiver = Driver {
        calls: 0,
        replies: VecDeque::new(),
    };
    let mut capture = Capture::default();
    let asset = instrument();
    for wrong in [
        wit::Instrument {
            id: "BTCUSDT.XSHG".into(),
            ..asset.clone()
        },
        wit::Instrument {
            raw_symbol: "ETHUSDT".into(),
            ..asset.clone()
        },
        wit::Instrument {
            asset_class: "EQUITY".into(),
            ..asset.clone()
        },
        wit::Instrument {
            instrument_type: "STOCK".into(),
            ..asset.clone()
        },
        wit::Instrument {
            market_type: "FUTURES".into(),
            ..asset.clone()
        },
    ] {
        for request in trade_requests(&wrong) {
            let error = standard
                .start(
                    request,
                    &mut receiver,
                    &super::super::Clock,
                    Some(&mut capture),
                )
                .err()
                .expect("wrong Spot instrument accepted");
            assert!(
                error.to_string().contains("WASM_SOURCE_TRADE_INSTRUMENT"),
                "{error}"
            );
        }
    }
    for request in trade_requests(&asset) {
        let error = foreign
            .start(
                request.clone(),
                &mut receiver,
                &super::super::Clock,
                Some(&mut capture),
            )
            .err()
            .expect("foreign installation venue accepted");
        assert!(
            error.to_string().contains("WASM_SOURCE_CONFIGURATION"),
            "{error}"
        );
        let stream_only = matches!(request, wit::OperationRequest::SpotFacts(_));
        let result = public.start(
            request,
            &mut receiver,
            &super::super::Clock,
            Some(&mut capture),
        );
        if stream_only {
            drop(result.unwrap());
        } else {
            assert!(
                result
                    .err()
                    .unwrap()
                    .to_string()
                    .contains("WASM_SOURCE_CONFIGURATION")
            );
        }
    }
    assert_eq!(receiver.calls, 0);
    assert_eq!(capture.reads, 0);
    assert!(capture.rows.is_empty());
}

#[test]
fn a_trade_page_must_match_the_frozen_symbol_range_and_cursor_before_the_read() {
    let [history, suffix, _, _] = trade_requests(&instrument());
    for (request, read) in [
        (
            history.clone(),
            rest_read(
                1,
                "locate",
                &[
                    ("symbol", "ETHUSDT"),
                    ("startTime", "1000"),
                    ("endTime", "1000"),
                    ("limit", "1"),
                ],
            ),
        ),
        (
            history.clone(),
            rest_read(
                1,
                "locate",
                &[
                    ("symbol", "BTCUSDT"),
                    ("startTime", "999"),
                    ("endTime", "1000"),
                    ("limit", "1"),
                ],
            ),
        ),
        (history, trade_page(1, "7", "1")),
        (suffix.clone(), trade_page(1, "8", "1")),
        (suffix, trade_page(1, "7", "2")),
    ] {
        let mut capture = Capture::default();
        // An unexpected dispatch would exhaust the empty transport queue.
        let error = run_spot(request, &[read], vec![], &mut capture).unwrap_err();
        assert!(
            error.to_string().contains("WASM_SOURCE_TRADE_WIRE"),
            "{error}"
        );
        assert!(capture.rows.is_empty());
    }
}

#[test]
fn only_http_200_can_produce_a_trade_or_a_recovery_baseline() {
    let [_, suffix, stream, _] = trade_requests(&instrument());
    let raw = serde_json::to_vec(&json!([raw_trade(7, 1000)])).unwrap();
    for (status, claim) in [(201, false), (206, false), (206, true)] {
        let candidate = if claim {
            vec![trade_fact(7, 7)]
        } else {
            vec![]
        };
        let steps = [
            trade_page(1, "7", "1"),
            observe(1, &candidate),
            json!({"finish-recording":null}),
        ];
        let mut capture = Capture::default();
        let reply = TransportResponse::Http(Response {
            status,
            received_at_ns: 30,
            retry_after_ms: None,
            bytes: raw.clone(),
        });
        let error = run_spot(suffix.clone(), &steps, vec![reply], &mut capture).unwrap_err();
        if claim {
            assert!(
                error
                    .to_string()
                    .contains("WASM_SOURCE_FACT_FROM_FAILED_RESPONSE"),
                "{error}"
            );
            assert!(capture.rows.is_empty());
            assert_eq!(capture.reads, 0);
        } else {
            assert!(
                error.to_string().contains("WASM_SOURCE_FAILED_RESPONSE"),
                "{error}"
            );
            assert!(
                matches!(capture.rows.as_slice(), [row] if matches!(&row.raw, SourceRaw::Http(r) if r.status == status && r.bytes == raw))
            );
            assert_eq!(capture.reads, 1);
        }
        assert!(!capture.finished);
    }
    let steps = [
        trade_page(1, "7", "1"),
        observe(1, &[trade_fact(7, 7)]),
        json!({"finish-recording":null}),
        finite_result(json!({"exact-suffix":[7,7]}), &[trade_fact(7, 7)], 1),
    ];
    let mut session = load_fixture(true, &steps);
    let mut receiver = Driver {
        calls: 0,
        replies: vec![http_response(json!([raw_trade(7, 1000)]))].into(),
    };
    let mut owner = Capture::default();
    {
        let mut operation = session
            .start(
                suffix,
                &mut receiver,
                &super::super::Clock,
                Some(&mut owner),
            )
            .unwrap();
        super::super::immediately(operation.next()).unwrap();
    }
    let row = &mut owner.rows[0];
    let SourceRaw::Http(response) = &mut row.raw else {
        unreachable!()
    };
    response.status = 206;
    let wit::Fact::Trade(tick) = row.value.facts[0].clone() else {
        unreachable!()
    };
    let wit::OperationRequest::SpotTradeStream(mut stream) = stream else {
        unreachable!()
    };
    stream.baseline = wit::TradeBaseline::Recorded(wit::RecordedTrade {
        tick,
        evidence: receipt(),
    });
    let error = session
        .start(
            wit::OperationRequest::SpotTradeStream(stream),
            &mut receiver,
            &super::super::Clock,
            Some(&mut owner),
        )
        .err()
        .expect("partial response accepted as baseline");
    assert!(
        error.to_string().contains("WASM_SOURCE_TRADE_WIRE"),
        "{error}"
    );
    assert_eq!(owner.reads, 2);
    assert_eq!(receiver.calls, 1);
}

#[test]
fn historical_window_uses_the_locator_and_only_emits_raw_trades_inside_the_window() {
    let input = wit::OperationRequest::SpotTradeHistory(wit::SpotTradeWindow {
        instrument: instrument(),
        start_ms: 1000,
        end_ms: 1001,
    });
    let wanted = [trade_fact(8, 8)];
    let steps = vec![
        rest_read(
            1,
            "locate",
            &[
                ("symbol", "BTCUSDT"),
                ("startTime", "1000"),
                ("endTime", "1000"),
                ("limit", "1"),
            ],
        ),
        observe(1, &[]),
        trade_page(2, "7", "2"),
        observe(2, &wanted),
        trade_page(3, "9", "2"),
        observe(3, &[]),
        json!({"finish-recording":null}),
        finite_result(json!({"observed-window":null}), &wanted, 3),
    ];
    let replies = || {
        vec![
            http_response(json!([{"f":7}])),
            http_response(json!([raw_trade(7, 999), raw_trade(8, 1000)])),
            http_response(json!([raw_trade(9, 1001)])),
        ]
    };
    let mut capture = Capture::default();
    let out = run_spot(input.clone(), &steps, replies(), &mut capture).unwrap();
    assert!(
        matches!(out, SourceOutput::Finished(wit::OperationResult::Trades(value))
        if value.coverage == wit::TradeCoverage::ObservedWindow && value.trades.len() == 1 && value.trades[0].trade_id == "8")
    );
    assert!(capture.finished);
    assert_eq!(capture.rows.len(), 3);
    assert!(capture.rows[0].value.facts.is_empty());
    assert!(capture.rows[2].value.facts.is_empty());

    let mut wrong = steps;
    wrong[3] = observe(2, &[trade_fact(7, 7)]);
    let mut capture = Capture::default();
    let err = run_spot(input, &wrong, replies(), &mut capture).unwrap_err();
    assert!(err.to_string().contains("WASM_SOURCE_TRADE_FACT"), "{err}");
    assert_eq!(capture.rows.len(), 1);
    assert!(!capture.finished);
}

#[test]
fn exact_suffix_checks_each_raw_page_before_append_and_requires_the_last_page_before_finish() {
    let input = wit::OperationRequest::SpotTradeSuffix(wit::SpotTradeSuffix {
        instrument: instrument(),
        first_id: 7,
        last_id: 9,
    });
    let claimed = [trade_fact(7, 7), trade_fact(8, 8), trade_fact(9, 9)];
    let steps = [
        trade_page(1, "7", "2"),
        observe(1, &claimed[..2]),
        trade_page(2, "9", "1"),
        observe(2, &claimed[2..]),
        json!({"finish-recording":null}),
        finite_result(json!({"exact-suffix":[7,9]}), &claimed, 2),
    ];
    let first = || http_response(json!([raw_trade(7, 1000), raw_trade(8, 1000)]));
    let last = || http_response(json!([raw_trade(9, 1000)]));
    let mut good = Capture::default();
    let out = run_spot(input.clone(), &steps, vec![first(), last()], &mut good).unwrap();
    assert!(
        matches!(out, SourceOutput::Finished(wit::OperationResult::Trades(value)) if value.trades.len() == 3)
    );
    assert!(good.finished);

    for (replies, prefix) in [
        (
            vec![http_response(json!([
                raw_trade(7, 1000),
                raw_trade(9, 1000)
            ]))],
            0,
        ),
        (
            vec![first(), http_response(json!([raw_trade(10, 1000)]))],
            1,
        ),
    ] {
        let mut capture = Capture::default();
        let err = run_spot(input.clone(), &steps, replies, &mut capture).unwrap_err();
        assert!(err.to_string().contains("WASM_SOURCE_TRADE_GAP"), "{err}");
        assert_eq!(capture.rows.len(), prefix);
        assert!(!capture.finished);
    }

    let mut partial = Capture::default();
    let early_finish = [
        steps[0].clone(),
        steps[1].clone(),
        json!({"finish-recording":null}),
    ];
    let err = run_spot(input, &early_finish, vec![first()], &mut partial).unwrap_err();
    assert!(err.to_string().contains("WASM_SOURCE_TRADE_GAP"), "{err}");
    assert_eq!(partial.rows.len(), 1);
    assert!(!partial.finished);
}

fn receive_trade_fact(
    instrument: wit::Instrument,
    candidate: Value,
    raw: &Value,
    capture: &mut Capture,
) -> Result<SourceOutput> {
    let facts = [candidate];
    let steps = [
        json!({"transport":{"id":1,"effect":{"open-stream":["ws",TOPIC]}}}),
        json!({"transport":{"id":2,"effect":{"receive-stream":0}}}),
        observe(2, &facts),
        json!({"facts":{"receipts":[{"sequence":1,"sha256":receipt().sha256}],"facts":facts}}),
    ];
    let frame = TransportResponse::Message(crate::io::StreamFrame {
        kind: crate::io::FrameKind::Text,
        received_at_ns: 30,
        bytes: serde_json::to_vec(raw).unwrap(),
    });
    run_spot(
        wit::OperationRequest::SpotFacts((instrument, wit::SpotFactFamily::Trades)),
        &steps,
        vec![TransportResponse::Opened(42), frame],
        capture,
    )
}

#[test]
fn single_connection_trade_facts_require_the_current_text_frame_before_delivery() {
    let raw =
        json!({"e":"trade","s":"BTCUSDT","t":7,"T":1000,"p":"10.000000","q":"1.000000","m":false});
    let mut capture = Capture::default();
    let out = receive_trade_fact(instrument(), trade_fact(7, 7), &raw, &mut capture).unwrap();
    assert!(matches!(out, SourceOutput::Facts(facts) if facts.len() == 1));
    assert_eq!(capture.rows[0].value.provider_sequence, Some(7));

    for (field, value) in [
        ("trade-id", json!("8")),
        ("sequence", json!("07")),
        ("price", json!(["10.00", 2])),
        ("price", json!(["10.0", 2])),
        ("price", json!(["10.000", 2])),
        ("quantity", json!(["1.0", 0])),
        ("price", json!(["+10.00", 2])),
        ("event-at", json!("1970-01-01T00:00:01+00:00")),
        ("initialized-at", json!("1970-01-01T00:00:01.000000Z")),
        ("aggressor", json!("SELL")),
    ] {
        let mut candidate = trade_fact(7, 7);
        candidate["trade"][field] = value;
        let mut capture = Capture::default();
        let err = receive_trade_fact(instrument(), candidate, &raw, &mut capture).unwrap_err();
        assert!(
            err.to_string().contains("WASM_SOURCE_TRADE_FACT"),
            "{field}: {err}"
        );
        assert!(capture.rows.is_empty(), "{field}");
    }
}

#[test]
fn raw_rest_and_websocket_trades_apply_the_domain_quantity_and_source() {
    let [_, suffix, _, _] = trade_requests(&instrument());
    for (quantity, claim, source, code) in [
        ("1.00", "1", "BINANCE_SPOT", None),
        ("-1", "-1", "BINANCE_SPOT", Some("WASM_SOURCE_TRADE_FACT")),
        ("0", "0", "BINANCE_SPOT", Some("WASM_SOURCE_TRADE_FACT")),
        (
            "-0.00",
            "-0",
            "BINANCE_SPOT",
            Some("WASM_SOURCE_TRADE_FACT"),
        ),
        ("1", "1", "fixture-source", Some("WASM_SOURCE_FACT_SCOPE")),
    ] {
        let mut candidate = trade_fact(7, 7);
        candidate["trade"]["quantity"] = json!([claim, 0]);
        candidate["trade"]["price"] = json!(["-2.1", 2]);
        candidate["trade"]["source"] = json!(source);
        let facts = [candidate.clone()];
        let mut rest = raw_trade(7, 1000);
        rest["qty"] = json!(quantity);
        rest["price"] = json!("-2.100");
        let frame =
            json!({"e":"trade","s":"BTCUSDT","t":7,"T":1000,"p":"-2.100","q":quantity,"m":false});
        let steps = [
            trade_page(1, "7", "1"),
            observe(1, &facts),
            json!({"finish-recording":null}),
            finite_result(json!({"exact-suffix":[7,7]}), &facts, 1),
        ];
        let mut rest_capture = Capture::default();
        let mut ws_capture = Capture::default();
        let rest_result = run_spot(
            suffix.clone(),
            &steps,
            vec![http_response(json!([rest]))],
            &mut rest_capture,
        );
        let ws_result = receive_trade_fact(instrument(), candidate, &frame, &mut ws_capture);
        for (result, capture) in [(rest_result, rest_capture), (ws_result, ws_capture)] {
            if let Some(expected) = code {
                let error = result.unwrap_err();
                assert!(error.to_string().contains(expected), "{error}");
                assert!(capture.rows.is_empty());
            } else {
                result.unwrap();
                assert_eq!(capture.rows[0].identity.source_id, "fixture-source");
                assert!(
                    matches!(&capture.rows[0].value.facts[..], [wit::Fact::Trade(tick)]
                    if tick.source == "BINANCE_SPOT" && tick.price.0 == "-2.1" && tick.quantity.0 == "1")
                );
            }
        }
    }
}

#[test]
fn observed_trade_amounts_obey_the_domain_precision_limit() {
    let raw = json!({"e":"trade","s":"BTCUSDT","t":7,"T":1001,
        "p":"0.000000000000000001000","q":"1.00000000000000000100","m":true});
    for (price_precision, quantity_precision) in [(18, 18), (19, 18), (18, 19)] {
        let mut selected = instrument();
        selected.price_precision = price_precision;
        selected.quantity_precision = quantity_precision;
        let mut candidate = trade_fact(7, 7);
        candidate["trade"]["price"] = json!(["1E-18", price_precision]);
        candidate["trade"]["quantity"] = json!(["1.000000000000000001", quantity_precision]);
        candidate["trade"]["event-at"] = json!("1970-01-01T00:00:01.001000Z");
        candidate["trade"]["initialized-at"] = candidate["trade"]["event-at"].clone();
        candidate["trade"]["aggressor"] = json!("SELL");
        let mut capture = Capture::default();
        let out = receive_trade_fact(selected, candidate, &raw, &mut capture);
        if (price_precision, quantity_precision) == (18, 18) {
            assert!(matches!(out.unwrap(), SourceOutput::Facts(facts) if facts.len() == 1));
            assert_eq!(capture.rows[0].value.event_ns, Some(1_001_000_000));
        } else {
            let err = out.unwrap_err();
            assert!(
                err.to_string().contains("WASM_SOURCE_TRADE_INSTRUMENT"),
                "{err}"
            );
            assert!(capture.rows.is_empty());
        }
    }
}

#[test]
fn a_trade_quantity_has_one_spelling_even_when_both_fit_the_instrument_precision() {
    let mut selected = instrument();
    selected.quantity_precision = 2;
    let raw =
        json!({"e":"trade","s":"BTCUSDT","t":7,"T":1000,"p":"10.000","q":"1.500000","m":false});
    for quantity in ["1.5", "1.50"] {
        let mut fact = trade_fact(7, 7);
        fact["trade"]["quantity"] = json!([quantity, 2]);
        let mut capture = Capture::default();
        let result = receive_trade_fact(selected.clone(), fact, &raw, &mut capture);
        if quantity == "1.5" {
            assert!(
                matches!(result.unwrap(), SourceOutput::Facts(facts) if matches!(
                    facts.as_slice(), [wit::Fact::Trade(tick)] if tick.price == ("10".into(),2) && tick.quantity == ("1.5".into(),2)
                ))
            );
            assert_eq!(capture.rows[0].value.provider_sequence, Some(7));
        } else {
            assert!(
                result
                    .unwrap_err()
                    .to_string()
                    .contains("WASM_SOURCE_TRADE_FACT")
            );
            assert!(capture.rows.is_empty());
        }
    }
}

#[test]
fn canonical_trade_amounts_accept_the_provider_range_without_rounding() {
    for (raw_price, expected, accepted) in [
        ("1e38", "100000000000000000000000000000000000000", true),
        ("0.00", "0", true),
        ("-0.00", "-0", true),
        ("-2.100", "-2.1", true),
        ("100000000000000000000.00", "100000000000000000000", true),
        ("100000000000000000000.00", "1E+20", false),
        ("1e129", "1E+129", false),
        ("0.001", "0", false),
    ] {
        let raw = json!({"e":"trade","s":"BTCUSDT","t":7,"T":1000,"p":raw_price,"q":"1","m":false});
        let mut candidate = trade_fact(7, 7);
        candidate["trade"]["price"] = json!([expected, 2]);
        let mut capture = Capture::default();
        let result = receive_trade_fact(instrument(), candidate, &raw, &mut capture);
        if accepted {
            assert!(
                matches!(result.unwrap(), SourceOutput::Facts(facts) if matches!(
                    facts.as_slice(), [wit::Fact::Trade(tick)] if tick.price == (expected.to_owned(),2)
                ))
            );
            assert_eq!(capture.rows.len(), 1);
        } else {
            assert!(
                result
                    .unwrap_err()
                    .to_string()
                    .contains("WASM_SOURCE_TRADE_FACT")
            );
            assert!(capture.rows.is_empty());
        }
    }
}
