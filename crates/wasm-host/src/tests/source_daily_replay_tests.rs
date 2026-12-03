//! Historical replay through an installed Source and a separately compiled verifier.
use super::*;
use crate::source_plugin::{
    ConfirmedDailyBatch, ConfirmedDailyObservation, DailyEvidence, DailyEvidenceBinding,
};
use std::sync::Arc;

const INSTRUMENT: &str = "600000.XSHG";
const START: &str = "2025-01-03T00:00:00Z";
const END: &str = "2025-01-03T08:00:00Z";
const BAR_END: &str = "2025-01-03T07:00:00Z";
const DAY: &str = "2025-01-03";
const PROFILE: &str = "CN_A_SHARE_DAY@2025.1";
const AT: &str = "2025-01-10T00:00:00Z";

fn request(adjustment: wit::Adjustment) -> wit::DayHistory {
    let wire = golden(wit::Adjustment::Raw, None);
    let sessions = wire["trading-calendar"]["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|value| wit::Session {
            name: value["name"].as_str().unwrap().into(),
            opens_at: value["opens-at"].as_str().unwrap().into(),
            closes_at: value["closes-at"].as_str().unwrap().into(),
            kind: value["kind"].as_str().unwrap().into(),
            trading_day_offset: 0,
            orders: value["orders"].as_bool().unwrap(),
            market_data: true,
        })
        .collect();
    wit::DayHistory {
        instrument: INSTRUMENT.into(),
        asset: wit::DayAsset::Equity,
        currency: wit::Currency {
            code: "CNY".into(),
            precision: 2,
            kind: "FIAT".into(),
        },
        price_precision: 18,
        quantity_precision: 0,
        calendar: wit::Calendar {
            id: "CN_XSHG".into(),
            venue: "XSHG".into(),
            timezone: "Asia/Shanghai".into(),
            profile: Some(PROFILE.into()),
            sessions,
            holidays: vec![],
            weekend: vec![],
            special: vec![],
            version: "1".into(),
            effective_from: Some(DAY.into()),
            effective_to: Some("2025-01-04".into()),
        },
        semantic: wit::BarSemantic {
            formation: wit::Formation::Day("SESSION_START".into()),
            price: wit::PriceKind::Trade,
            adjustment,
        },
        start: START.into(),
        end: END.into(),
        anchor: (adjustment == wit::Adjustment::Forward).then(|| DAY.into()),
    }
}

fn plan(adj: wit::Adjustment) -> Vec<wit::DailyQuery> {
    let query = |api: &str, parameters: &[(&str, &str)], fields: &str| wit::DailyQuery {
        api: api.into(),
        parameters: parameters
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
        fields: fields.into(),
    };
    let prices = [
        ("end_date", "20250103"),
        ("start_date", "20250103"),
        ("ts_code", "600000.SH"),
    ];
    let mut queries = vec![
        query(
            "trade_cal",
            &[
                ("end_date", "20250103"),
                ("exchange", "SSE"),
                ("start_date", "20250103"),
            ],
            "exchange,cal_date,is_open,pretrade_date",
        ),
        query(
            "stock_basic",
            &[("exchange", "SSE"), ("list_status", "L")],
            "ts_code,symbol,name,market,exchange,list_date,delist_date",
        ),
        query(
            "daily",
            &prices,
            "ts_code,trade_date,open,high,low,close,vol,amount",
        ),
    ];
    if adj != wit::Adjustment::Raw {
        queries.push(query(
            "adj_factor",
            &prices,
            "ts_code,trade_date,adj_factor",
        ));
    }
    queries
}

fn wire_query(query: &wit::DailyQuery) -> Value {
    json!({"api":query.api, "parameters":query.parameters, "fields":query.fields})
}

fn adjustment_name(adj: wit::Adjustment) -> &'static str {
    match adj {
        wit::Adjustment::Raw => "raw",
        wit::Adjustment::Forward => "forward",
        wit::Adjustment::Backward => "backward",
    }
}

// None represents a calendar-confirmed holiday. Two open-day vectors differ only in raw high.
fn raw_rows(adj: wit::Adjustment, high: Option<u8>) -> Vec<Vec<u8>> {
    let rows = [
        json!([["SSE", "20250103", u8::from(high.is_some()), null]]),
        json!([[
            "600000.SH",
            "600000",
            "浦发银行",
            "主板",
            "SSE",
            "19991110",
            null
        ]]),
        high.map_or_else(
            || json!([]),
            |high| json!([["600000.SH", "20250103", "10", high, "9", "11", "3", "5"]]),
        ),
        json!([["600000.SH", "20250103", "2"]]),
    ];
    plan(adj)
        .into_iter()
        .zip(rows)
        .map(|(query, items)| {
            let fields: Vec<_> = query.fields.split(',').collect();
            serde_json::to_vec(&json!({"code":0,"data":{"fields":fields,"items":items}})).unwrap()
        })
        .collect()
}

fn golden(adj: wit::Adjustment, high: Option<u8>) -> Value {
    let name = adjustment_name(adj);
    let sessions = [
        (
            "opening_auction",
            "09:15:00",
            "09:25:00",
            "OPEN_AUCTION",
            false,
        ),
        ("pre_open", "09:25:00", "09:30:00", "PRE_OPEN", false),
        ("morning", "09:30:00", "11:30:00", "CONTINUOUS", true),
        (
            "midday_break",
            "11:30:00",
            "13:00:00",
            "MIDDAY_BREAK",
            false,
        ),
        ("afternoon", "13:00:00", "14:57:00", "CONTINUOUS", true),
        (
            "closing_auction",
            "14:57:00",
            "15:00:00",
            "CLOSING_AUCTION",
            false,
        ),
    ]
    .map(|(name, opens, closes, kind, orders)| {
        json!({
            "name":name,"opens-at":opens,"closes-at":closes,"kind":kind,
            "orders":orders,"market-data":true,"trading-day-offset":0
        })
    });
    let mut bars = vec![];
    let mut normalized = vec![];
    if let Some(high) = high {
        let multiple = if adj == wit::Adjustment::Backward {
            2
        } else {
            1
        };
        let amount = |n: u8| json!([(n * multiple).to_string(), 18]);
        bars.push(json!({
            "instrument":INSTRUMENT,"semantic":{"formation":{"day":"SESSION_START"},"price":"trade","adjustment":name},
            "open":amount(10),"high":amount(high),"low":amount(9),"close":amount(11),"volume":["300",0],
            "turnover":{"value":"5000","currency":{"code":"CNY","precision":2,"kind":"FIAT"}},
            "start":"2025-01-03T01:15:00Z","end":BAR_END,"event-at":BAR_END,"initialized-at":BAR_END,
            "closed":true,"revision":"0","adjustment":name,"day":DAY,"session-kind":"REGULAR"
        }));
        normalized =
            serde_json::to_vec(&json!([DAY, ["10", high.to_string(), "9", "11"], "3", "5"]))
                .unwrap();
    }
    let anchor = (adj == wit::Adjustment::Forward).then_some(DAY);
    let factor_basis = (adj != wit::Adjustment::Raw).then(|| json!({
        "instrument":INSTRUMENT, "anchor":anchor, "anchor-factor": if anchor.is_some() {"2"} else {"1"},
        "factors":[[DAY,"2"]]
    }));
    json!({
        "bars":bars, "trading-calendar":{"id":"CN_XSHG","venue":"XSHG","timezone":"Asia/Shanghai",
        "profile":PROFILE,"sessions":sessions,"weekend":[],"special":[],"version":"1","effective-from":DAY,
        "effective-to":"2025-01-04","holidays":if high.is_some() {vec![]} else {vec![DAY]}},
        "security":{"display":{"instrument":INSTRUMENT,"display-symbol":"600000","venue":"XSHG",
        "market":"spot","asset-class":"EQUITY","instrument-type":"EQUITY","status":"UNKNOWN",
        "capabilities":["historical-day"]}, "asset":"EQUITY","currency":"CNY","price-precision":18,
        "quantity-precision":0,"volume-unit":"SHARE","turnover-unit":"CNY","provider-volume-multiple":100,
        "provider-amount-multiple":1000,"session-profile":"2025.1"},
        "factor-basis":factor_basis,"normalized-fingerprint":crate::sha256_hex(&normalized),
        "bar-query":wire_query(&plan(adj)[2]),
    })
}

// Compare the length and all bytes of a WIT string or list<u8> in the actual verifier arguments.
fn equals(image: &mut Image<'_>, base: &str, offset: usize, bytes: &[u8]) -> String {
    let ptr = image.bytes(bytes);
    let len = bytes.len();
    let length_offset = offset + 4;
    format!(
        "(i32.and (i32.eq (i32.load offset={length_offset} {base}) (i32.const {len}))
        (call $equals (i32.load offset={offset} {base}) (i32.const {ptr}) (i32.const {len})))"
    )
}

fn verifier(adj: wit::Adjustment) -> Vec<u8> {
    source_verifier_fixture("source-daily-verifier", |name, func, image, resolve| {
        assert!(
            resolve
                .wasm_signature(ABI.export_variant(), func)
                .indirect_params
        );
        let offsets: Vec<_> = image
            .layout
            .field_offsets(func.params.iter().map(|p| &p.ty))
            .into_iter()
            .map(|(offset, _)| offset.size_wasm32())
            .collect();
        let result = func.result.unwrap();
        let absent = image.put(result, &Value::Null);
        let mut body = String::new();
        let mut require = |condition: String| {
            writeln!(
                body,
                "(if (i32.eqz {condition}) (then (return (i32.const {absent}))))"
            )
            .unwrap();
        };
        let req = func.params[1].ty;
        for (field, value) in [("instrument", INSTRUMENT), ("start", START), ("end", END)] {
            let field_at = offsets[1] + image.field(req, field).0;
            require(equals(image, "(local.get 0)", field_at, value.as_bytes()));
        }
        if adj == wit::Adjustment::Forward {
            let (offset, option) = image.field(req, "anchor");
            let anchor_at = offsets[1] + offset + image.payload(option);
            require(equals(image, "(local.get 0)", anchor_at, DAY.as_bytes()));
        }
        let queries = plan(adj);
        if name == "day-queries-v1" {
            let list: Vec<_> = queries.iter().map(wire_query).collect();
            let accepted = image.put(result, &json!(list));
            writeln!(body, "(i32.const {accepted})").unwrap();
            return body;
        }
        assert_eq!(name, "replay-day-v1");
        require(equals(image, "(local.get 0)", offsets[3], AT.as_bytes()));
        require(format!(
            "(i32.eq (i32.load offset={} (local.get 0)) (i32.const {}))",
            offsets[2] + 4,
            queries.len()
        ));
        let TypeDefKind::List(row) = image.kind(func.params[2].ty) else {
            unreachable!()
        };
        let row = *row;
        let stride = image.size(row);
        let rows = format!("(i32.load offset={} (local.get 0))", offsets[2]);
        for index in 0..queries.len() {
            let offset = index * stride + image.field(row, "producer-started").0;
            require(equals(image, &rows, offset, BAR_END.as_bytes()));
        }
        for high in [Some(12), Some(13), None] {
            if high.is_none() && adj != wit::Adjustment::Raw {
                continue;
            }
            let mut matches = "(i32.const 1)".to_owned();
            for (index, raw) in raw_rows(adj, high).iter().enumerate() {
                let field = index * stride + image.field(row, "bytes").0;
                matches = format!("(i32.and {matches} {})", equals(image, &rows, field, raw));
            }
            let accepted = image.put(result, &golden(adj, high));
            writeln!(
                body,
                "(if {matches} (then (return (i32.const {accepted}))))"
            )
            .unwrap();
        }
        writeln!(body, "(i32.const {absent})").unwrap();
        body
    })
}

struct Store {
    snapshot: Option<ConfirmedDailyBatch>,
    reads: usize,
}

impl DailyEvidence for Store {
    fn read_confirmed_batch(
        &mut self,
        binding: &DailyEvidenceBinding,
        queries: &[wit::DailyQuery],
        _: IoBudget,
    ) -> Result<ConfirmedDailyBatch> {
        self.reads += 1;
        assert_eq!(queries, plan(binding.request.semantic.adjustment));
        self.snapshot
            .take()
            .ok_or_else(|| crate::Error::InvalidArtifact("unreadable original capture".into()))
    }
}

fn snapshot(binding: &DailyEvidenceBinding, high: Option<u8>) -> ConfirmedDailyBatch {
    let binding = Arc::new(binding.clone());
    let adj = binding.request.semantic.adjustment;
    let observations = plan(adj)
        .into_iter()
        .zip(raw_rows(adj, high))
        .map(|(query, bytes)| ConfirmedDailyObservation {
            binding: binding.clone(),
            observation: wit::DailyObservation {
                query,
                producer_started: BAR_END.into(),
                received_at: END.into(),
                original_sha256: crate::sha256_hex(&bytes),
                bytes,
            },
        })
        .collect();
    ConfirmedDailyBatch {
        binding,
        observations,
    }
}

struct Replay {
    manager: WasmPluginManager,
    session: crate::source_plugin::WasmSourceSession,
    binding: DailyEvidenceBinding,
}

impl Replay {
    fn new(
        adj: wit::Adjustment,
        verifier: Option<&[u8]>,
        queries: &[wit::DailyQuery],
        result: Value,
    ) -> Self {
        Self::at_route(adj, verifier, queries, result, daily_route())
    }

    fn at_route(
        adj: wit::Adjustment,
        verifier: Option<&[u8]>,
        queries: &[wit::DailyQuery],
        result: Value,
        route: Route,
    ) -> Self {
        let kind = FixtureKind::Day;
        let program = json!({"adjustment":adjustment_name(adj), "replay-day":result,
            "day-queries":queries.iter().map(wire_query).collect::<Vec<_>>()});
        let manager = WasmPluginManager::new(ResourceBudget::default()).unwrap();
        let session = load_source_fixture_at_day_route(
            &manager,
            kind,
            &[],
            Some(&program),
            verifier,
            verifier.map(crate::sha256_hex),
            route,
        )
        .unwrap();
        let binding = session
            .bind_daily_evidence(&request(adj), "2025-01-03.1", "capture-A", &receipt())
            .unwrap();
        Self {
            manager,
            session,
            binding,
        }
    }

    fn run(&mut self, store: &mut Store) -> Result<wit::DailyResult> {
        self.session
            .replay_day(&self.binding.request, AT, &self.binding, store)
    }
}

#[test]
fn a_confirmed_daily_capture_is_bound_to_its_installed_endpoint_and_credential_version() {
    let adj = wit::Adjustment::Raw;
    let verifier = verifier(adj);
    let install = |host: &str, version: u32| {
        let mut route = daily_route();
        route.host = host.into();
        route.credential = Some(format!("fixture-account@{version}"));
        Replay::at_route(
            adj,
            Some(&verifier),
            &plan(adj),
            golden(adj, Some(12)),
            route,
        )
    };
    let mut captured = install("daily-a.invalid", 1);
    let original = &captured.binding;
    for mut replacement in [install("daily-b.invalid", 1), install("daily-a.invalid", 2)] {
        assert_ne!(original.routes_sha256, replacement.binding.routes_sha256);
        assert_eq!(
            *original,
            DailyEvidenceBinding {
                routes_sha256: original.routes_sha256.clone(),
                ..replacement.binding.clone()
            }
        );

        let mut owner = store(snapshot(original, Some(12)));
        rejects(
            replacement
                .session
                .replay_day(&original.request, AT, original, &mut owner),
            "WASM_SOURCE_DAY_EVIDENCE",
        );
        assert_eq!(owner.reads, 0);

        // Even with its own current binding, a replacement cannot reuse the original owner's rows.
        rejects(replacement.run(&mut owner), "WASM_SOURCE_DAY_EVIDENCE");
        assert_eq!(owner.reads, 1);
    }
    let mut owner = store(snapshot(original, Some(12)));
    assert_eq!(captured.run(&mut owner).unwrap().bars[0].high.0, "12");
    assert_eq!(owner.reads, 1);
}

fn rejects<T>(outcome: Result<T>, code: &str) {
    let error = outcome.err().expect("unexpected verified daily result");
    assert!(error.to_string().contains(code), "{error}");
}

fn store(snapshot: ConfirmedDailyBatch) -> Store {
    Store {
        snapshot: Some(snapshot),
        reads: 0,
    }
}

#[test]
fn original_daily_prices_factors_and_confirmed_holidays_replay_through_both_components() {
    for (adj, high) in [
        (wit::Adjustment::Raw, Some(12)),
        (wit::Adjustment::Forward, Some(12)),
        (wit::Adjustment::Backward, Some(13)),
        (wit::Adjustment::Raw, None),
    ] {
        let queries = plan(adj);
        let verifier = verifier(adj);
        let mut replay = Replay::new(adj, Some(&verifier), &queries, golden(adj, high));
        assert_eq!(replay.session.day_queries(&request(adj)).unwrap(), queries);
        let mut original = store(snapshot(&replay.binding, high));
        let result = replay.run(&mut original).unwrap();
        assert_eq!(original.reads, 1);
        assert_eq!(result.bar_query, queries[2]);
        assert_eq!(result.bars.len(), usize::from(high.is_some()));
        assert_eq!(result.factor_basis.is_some(), adj != wit::Adjustment::Raw);
        if let Some(high) = high {
            let price = if adj == wit::Adjustment::Backward {
                high * 2
            } else {
                high
            };
            assert_eq!(result.bars[0].high, (price.to_string(), 18));
        }
    }
}

#[test]
fn incorrect_daily_requests_and_guest_plans_are_denied_before_reading_any_capture() {
    let adj = wit::Adjustment::Forward;
    let verifier = verifier(adj);
    let expected = plan(adj);
    let mut other = expected.clone();
    other[2].parameters[2].1 = "000001.SZ".into();
    let mut order = expected.clone();
    order.swap(0, 2);
    let mut fields = expected.clone();
    fields[2].fields = "ts_code,close".into();
    for wrong in [
        vec![expected[1].clone()],
        expected[..3].to_vec(),
        other,
        order,
        fields,
    ] {
        let mut replay = Replay::new(adj, Some(&verifier), &wrong, golden(adj, Some(12)));
        let mut reader = store(snapshot(&replay.binding, Some(12)));
        rejects(replay.run(&mut reader), "WASM_SOURCE_DAY_EVIDENCE");
        assert_eq!(reader.reads, 0);
    }
    let mut replay = Replay::new(adj, Some(&verifier), &expected, golden(adj, Some(12)));
    let mut missing = request(adj);
    missing.anchor = None;
    let mut venue = request(adj);
    venue.instrument = "600000.XSHE".into();
    let mut inverted = request(adj);
    inverted.start = END.into();
    let mut wrong_day = request(adj);
    wrong_day.anchor = Some("2025-01-02".into());
    for wrong in [missing, venue, inverted, wrong_day] {
        replay.binding.request = wrong;
        let mut reader = store(snapshot(&replay.binding, Some(12)));
        assert!(replay.run(&mut reader).is_err());
        assert_eq!(reader.reads, 0);
    }
    let mut unverified = Replay::new(adj, None, &expected, golden(adj, Some(12)));
    let mut reader = store(snapshot(&unverified.binding, Some(12)));
    rejects(unverified.run(&mut reader), "WASM_SOURCE_VERIFIER_REQUIRED");
    assert_eq!(reader.reads, 0);
}

#[test]
fn identical_daily_originals_from_another_installation_or_capture_cannot_be_relabelled() {
    let adj = wit::Adjustment::Raw;
    let verifier = verifier(adj);
    let mut replay = Replay::new(adj, Some(&verifier), &plan(adj), golden(adj, Some(12)));
    let correct = replay.binding.clone();
    // All alternatives have identical queries, response bodies, raw SHA and capture times.
    let mut other_batch = correct.clone();
    other_batch.batch_id = "capture-B".into();
    let mut other_installation = correct.clone();
    other_installation.artifact_sha256 = crate::sha256_hex(b"other installed guest");
    let mut other_environment = correct.clone();
    other_environment.profile.identity.environment = "other source environment".into();
    let mut other_data = correct.clone();
    other_data.data_version = "2025-01-03.2".into();
    let mut pending = correct.clone();
    pending.confirmation = page_receipt(2);
    for other in [
        &other_batch,
        &other_installation,
        &other_environment,
        &other_data,
        &pending,
    ] {
        let mut wrong_owner = store(snapshot(other, Some(12)));
        rejects(replay.run(&mut wrong_owner), "WASM_SOURCE_DAY_EVIDENCE");
        assert_eq!(wrong_owner.reads, 1);
        let mut mixed = snapshot(&correct, Some(12));
        mixed.observations[2].binding = Arc::new(other.clone());
        let mut reader = store(mixed);
        rejects(replay.run(&mut reader), "WASM_SOURCE_DAY_EVIDENCE");
        assert_eq!(reader.reads, 1);
    }
    replay.binding = other_installation;
    let mut reader = store(snapshot(&replay.binding, Some(12)));
    rejects(replay.run(&mut reader), "WASM_SOURCE_DAY_EVIDENCE");
    assert_eq!(reader.reads, 0);
    replay.binding = correct;
    let mut right_owner = store(snapshot(&replay.binding, Some(12)));
    assert_eq!(replay.run(&mut right_owner).unwrap().bars.len(), 1);
}

#[test]
fn a_replay_requires_complete_available_originals_and_an_original_producer_cut() {
    let adj = wit::Adjustment::Forward;
    let verifier = verifier(adj);
    let mut replay = Replay::new(adj, Some(&verifier), &plan(adj), golden(adj, Some(12)));
    let original = || snapshot(&replay.binding, Some(12));
    let mut missing = original();
    missing.observations.pop();
    let mut reordered = original();
    reordered.observations.swap(0, 2);
    let mut corrupt = original();
    corrupt.observations[2].observation.bytes.push(b' ');
    let mut reversed = original();
    reversed.observations[0].observation.producer_started = AT.into();
    let mut early = original();
    early.observations[3].observation.producer_started = "2025-01-03T06:59:59Z".into();
    let mut oversized = original();
    oversized.observations[1].observation.bytes = vec![b' '; 2049];
    for batch in [missing, reordered, corrupt, reversed] {
        rejects(replay.run(&mut store(batch)), "WASM_SOURCE_DAY_EVIDENCE");
    }
    rejects(replay.run(&mut store(early)), "WASM_SOURCE_VERIFIER_RESULT");
    rejects(
        replay.run(&mut store(oversized)),
        "WASM_SOURCE_OUTPUT_LIMIT",
    );
    let mut unavailable = Store {
        snapshot: None,
        reads: 0,
    };
    rejects(replay.run(&mut unavailable), "unreadable original capture");
}

#[test]
fn daily_replay_checks_the_full_typed_result_against_the_same_observations() {
    let adj = wit::Adjustment::Forward;
    let verifier = verifier(adj);
    let queries = plan(adj);
    let valid = golden(adj, Some(12));
    let mut baseless = valid.clone();
    baseless["factor-basis"] = Value::Null;
    let mut wrong_factor = valid.clone();
    wrong_factor["factor-basis"]["anchor-factor"] = json!("1");
    let mut wrong_calendar = valid.clone();
    wrong_calendar["trading-calendar"]["timezone"] = json!("Etc/UTC");
    let mut wrong_units = valid.clone();
    wrong_units["security"]["provider-volume-multiple"] = json!(1);
    let mut wrong_hash = valid.clone();
    wrong_hash["normalized-fingerprint"] = json!("0".repeat(64));
    let mut wrong_role = valid.clone();
    wrong_role["bar-query"] = wire_query(&queries[1]);
    let mut omitted = valid.clone();
    omitted["bars"] = json!([]);
    let mut wrong_high = valid.clone();
    wrong_high["bars"][0]["high"][0] = json!("13");
    for candidate in [
        baseless,
        wrong_factor,
        wrong_calendar,
        wrong_units,
        wrong_hash,
        wrong_role,
        omitted,
        wrong_high,
    ] {
        let mut replay = Replay::new(adj, Some(&verifier), &queries, candidate);
        let mut reader = store(snapshot(&replay.binding, Some(12)));
        rejects(replay.run(&mut reader), "WASM_SOURCE_DAY_EVIDENCE");
        assert_eq!(reader.reads, 1);
    }
    // Both batches contain well-formed evidence and their own valid hashes. Only one has high 12.
    let mut replay = Replay::new(adj, Some(&verifier), &queries, valid);
    let mut corrected = store(snapshot(&replay.binding, Some(13)));
    rejects(replay.run(&mut corrected), "WASM_SOURCE_DAY_EVIDENCE");
    let mut unchanged = store(snapshot(&replay.binding, Some(12)));
    assert_eq!(replay.run(&mut unchanged).unwrap().bars[0].high.0, "12");
}

#[test]
fn unloading_the_session_during_the_confirmed_read_prevents_replay_delivery() {
    struct UnloadingReader<'a> {
        owner: Store,
        manager: &'a WasmPluginManager,
    }
    impl DailyEvidence for UnloadingReader<'_> {
        fn read_confirmed_batch(
            &mut self,
            binding: &DailyEvidenceBinding,
            queries: &[wit::DailyQuery],
            budget: IoBudget,
        ) -> Result<ConfirmedDailyBatch> {
            let batch = self.owner.read_confirmed_batch(binding, queries, budget)?;
            self.manager.unload("integration-source")?;
            Ok(batch)
        }
    }
    let adj = wit::Adjustment::Raw;
    let verifier = verifier(adj);
    let mut replay = Replay::new(adj, Some(&verifier), &plan(adj), golden(adj, Some(12)));
    let mut reader = UnloadingReader {
        owner: store(snapshot(&replay.binding, Some(12))),
        manager: &replay.manager,
    };
    rejects(
        replay
            .session
            .replay_day(&replay.binding.request, AT, &replay.binding, &mut reader),
        "WASM_IO_REVOKED",
    );
    assert_eq!(reader.owner.reads, 1);
}
