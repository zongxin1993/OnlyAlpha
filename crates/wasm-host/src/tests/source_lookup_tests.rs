use super::*;
use wit::OperationResult;

fn verifier(case: &str, wire: &Value, raw: Option<(&[u8], &Value)>, empty: &Value) -> Vec<u8> {
    source_verifier_fixture(
        "source-lookup-verifier",
        |name, function, image, resolve| {
            let args = image
                .layout
                .field_offsets(function.params.iter().map(|parameter| &parameter.ty));
            assert!(
                resolve
                    .wasm_signature(ABI.export_variant(), function)
                    .indirect_params
            );
            let (input_at, input_ty) = args[2];
            let (observations, observed_ty) = args[3];
            let input_at = input_at.size_wasm32();
            let observations = observations.size_wasm32();
            let observed_count = observations + 4;
            let TypeDefKind::Variant(variants) = image.kind(*input_ty) else {
                unreachable!()
            };
            let discriminator = variants
                .cases
                .iter()
                .position(|variant| variant.name == case)
                .unwrap();
            let valid_input = format!(
                "(i32.eq (i32.load8_u offset={input_at} (local.get 0)) (i32.const {discriminator}))"
            );
            let result_ty = function.result.unwrap();
            let absent = image.put(result_ty, &Value::Null);
            if name == "lookup-next-v1" {
                let next = image.put(result_ty, wire);
                return format!(
                    r#"
                (if (result i32) (i32.and {valid_input} (i32.eqz (i32.load offset={observed_count} (local.get 0))))
                    (then (i32.const {next})) (else (i32.const {absent})))
            "#
                );
            }
            let TypeDefKind::List(observation) = *image.kind(*observed_ty) else {
                unreachable!()
            };
            let (response, response_ty) = image.field(observation, "response");
            let (bytes, _) = image.field(response_ty, "bytes");
            let bytes_at = response + bytes;
            let length_at = bytes_at + 4;
            let empty_result = image.put(result_ty, empty);
            let empty_bytes = image.bytes(b"[]");
            let compare = |at: usize, count: usize| {
                format!(
                    r#"
            (i32.and
                (i32.eq (i32.load offset={length_at} (i32.load offset={observations} (local.get 0))) (i32.const {count}))
                (call $equals (i32.load offset={bytes_at} (i32.load offset={observations} (local.get 0))) (i32.const {at}) (i32.const {count})))
        "#
                )
            };
            let rejects = format!(
                r#"
            (if (i32.eqz {valid_input}) (then (return (i32.const {absent}))))
            (if (i32.ne (i32.load offset={observed_count} (local.get 0)) (i32.const 1)) (then (return (i32.const {absent}))))
        "#
            );
            let accepts_raw = raw.map_or_else(String::new, |(bytes, result)| {
                let address = image.bytes(bytes);
                let result = image.put(result_ty, result);
                let same = compare(address, bytes.len());
                format!("(if {same} (then (return (i32.const {result}))))")
            });
            let is_empty = compare(empty_bytes, 2);
            format!(
                "{rejects}{accepts_raw}(if (result i32) {is_empty} (then (i32.const {empty_result})) (else (i32.const {absent})))"
            )
        },
    )
}

fn quote(instrument: &str, price: &str) -> Value {
    json!({"instrument":instrument, "last":price, "change-percent":"2.5", "event-ns":1_000_000})
}

fn run(
    kind: FixtureKind,
    verifier: Option<&[u8]>,
    request: wit::OperationRequest,
    steps: &[Value],
    replies: Vec<TransportResponse>,
    expected_reads: usize,
) -> Result<SourceOutput> {
    let mut session = load_source_fixture_with_verifier(kind, steps, None, verifier);
    let mut driver = Driver {
        calls: 0,
        replies: replies.into(),
    };
    let mut recorder = Capture::default();
    let required = matches!(
        request,
        wit::OperationRequest::HistoricalSecurities(_)
            | wit::OperationRequest::HistoricalCalendar(_)
    );
    let output = session
        .start(
            request,
            &mut driver,
            &super::super::super::Clock,
            required.then_some(&mut recorder as &mut dyn SourceRecorder),
        )
        .and_then(|mut operation| super::super::super::immediately(operation.next()));
    assert_eq!(driver.calls, expected_reads, "{output:?}");
    output
}

#[test]
fn lookup_uses_the_actual_authorized_request_and_response_to_prove_quotes() {
    let raw =
        json!([{"symbol":"BTCUSDT","lastPrice":"25","priceChangePercent":"2.5","closeTime":1}]);
    let bytes = serde_json::to_vec(&raw).unwrap();
    let reference = json!({"quotes":[quote("BTCUSDT.BINANCE", "25")]});
    let empty = json!({"quotes":[]});
    let wire = json!({"method":"get","route":"ticker","host":"fixture.invalid","port":443,
        "path":"/api/v3/ticker/24hr","query":"symbols=%5B%22BTCUSDT%22%5D","body":[]});
    let artifact = verifier("quotes", &wire, Some((&bytes, &reference)), &empty);
    let request = wit::OperationRequest::Quotes(vec!["BTCUSDT".into()]);
    let send = rest_read(1, "ticker", &[("symbols", r#"["BTCUSDT"]"#)]);
    let done = json!({"done":reference});
    assert!(
        matches!(run(FixtureKind::Quotes, Some(&artifact), request.clone(), &[send.clone(), done.clone()],
        vec![http_response(raw.clone())], 1).unwrap(), SourceOutput::Finished(OperationResult::Quotes(quotes)) if quotes.len() == 1 && quotes[0].last == "25")
    );
    assert!(
        matches!(run(FixtureKind::Quotes, Some(&artifact), request.clone(), &[send.clone(), json!({"done":empty})],
        vec![http_response(json!([]))], 1).unwrap(), SourceOutput::Finished(OperationResult::Quotes(quotes)) if quotes.is_empty())
    );
    let mut failed = http_response(raw.clone());
    if let TransportResponse::Http(reply) = &mut failed {
        reply.status = 206;
    }
    for (steps, responses, reads, code) in [
        (vec![done.clone()], vec![], 0, "WASM_SOURCE_LOOKUP_EVIDENCE"),
        (
            vec![
                rest_read(1, "ticker", &[("symbols", r#"["ETHUSDT"]"#)]),
                done.clone(),
            ],
            vec![],
            0,
            "WASM_SOURCE_LOOKUP_REQUEST",
        ),
        (
            vec![
                send.clone(),
                json!({"done":{"quotes":[quote("ETHUSDT.BINANCE","25")]}}),
            ],
            vec![http_response(raw.clone())],
            1,
            "WASM_SOURCE_LOOKUP_EVIDENCE",
        ),
        (
            vec![
                send.clone(),
                json!({"done":{"quotes":[quote("BTCUSDT.BINANCE","bad")]}}),
            ],
            vec![http_response(raw.clone())],
            1,
            "WASM_SOURCE_LOOKUP_EVIDENCE",
        ),
        (
            vec![
                send.clone(),
                rest_read(2, "ticker", &[("symbols", r#"["BTCUSDT"]"#)]),
            ],
            vec![http_response(raw.clone())],
            1,
            "WASM_SOURCE_LOOKUP_REQUEST",
        ),
        (
            vec![send.clone(), done.clone()],
            vec![http_response(
                json!([{"symbol":"BTCUSDT","lastPrice":"26"}]),
            )],
            1,
            "WASM_SOURCE_VERIFIER_RESULT",
        ),
        (
            vec![send.clone(), done.clone()],
            vec![failed],
            1,
            "WASM_SOURCE_FAILED_RESPONSE",
        ),
    ] {
        let error = run(
            FixtureKind::Quotes,
            Some(&artifact),
            request.clone(),
            &steps,
            responses,
            reads,
        )
        .unwrap_err();
        assert!(error.to_string().contains(code), "{error}");
    }
    let error = run(FixtureKind::Quotes, None, request, &[send, done], vec![], 0).unwrap_err();
    assert!(
        error.to_string().contains("WASM_SOURCE_VERIFIER_REQUIRED"),
        "{error}"
    );
    assert!(matches!(
        try_load_source_fixture(
            FixtureKind::Quotes,
            &[],
            None,
            Some(&artifact),
            Some("0".repeat(64))
        ),
        Err(crate::Error::Sha256Mismatch { .. })
    ));
}

#[test]
fn instruments_and_historical_securities_require_actual_responses_even_for_empty_results() {
    for (kind, tag, input, wire, send) in [
        (
            FixtureKind::Instruments,
            "instruments",
            wit::OperationRequest::Instruments(vec![]),
            json!({"method":"get","route":"exchange-info","host":"fixture.invalid","port":443,
             "path":"/api/v3/exchangeInfo","query":"showPermissionSets=false&permissions=SPOT","body":[]}),
            rest_read(
                1,
                "exchange-info",
                &[("showPermissionSets", "false"), ("permissions", "SPOT")],
            ),
        ),
        (
            FixtureKind::Day,
            "historical-securities",
            wit::OperationRequest::HistoricalSecurities(wit::SecurityScope::ListedEquities),
            json!({"method":"post","route":"daily","host":"fixture.invalid","port":443,
             "path":"/","query":"","body":b"stock_basic"}),
            json!({"transport":{"id":1,"effect":{"http":{"route":"daily","method":"post","query":[],"body":b"stock_basic"}}}}),
        ),
    ] {
        let empty = if tag == "historical-securities" {
            json!({(tag): {"scope":"listed-equities","rows":[]}})
        } else {
            json!({(tag): []})
        };
        let artifact = verifier(tag, &wire, None, &empty);
        let done = json!({"done":empty});
        let output = run(
            kind,
            Some(&artifact),
            input.clone(),
            &[send.clone(), done.clone()],
            vec![http_response(json!([]))],
            1,
        )
        .unwrap();
        assert!(
            matches!(&output,SourceOutput::Finished(OperationResult::Instruments(rows)) if rows.is_empty())
                || matches!(&output,SourceOutput::HistoricalLookup { result: OperationResult::HistoricalSecurities(securities), receipt } if securities.rows.is_empty() && securities.scope == wit::SecurityScope::ListedEquities && receipt.sequence == 1)
        );
        if tag == "historical-securities" {
            let wrong = json!({(tag): {"scope":"listed-fund-candidates","rows":[]}});
            let wrong_verifier = verifier(tag, &wire, None, &wrong);
            let error = run(
                kind,
                Some(&wrong_verifier),
                input.clone(),
                &[send, json!({"done": wrong})],
                vec![http_response(json!([]))],
                1,
            )
            .unwrap_err();
            assert!(
                error.to_string().contains("WASM_SOURCE_LOOKUP_EVIDENCE"),
                "{error}"
            );
        }
        let error = run(kind, Some(&artifact), input, &[done], vec![], 0).unwrap_err();
        assert!(
            error.to_string().contains("WASM_SOURCE_LOOKUP_EVIDENCE"),
            "{error}"
        );
    }
}

#[test]
fn historical_calendar_verifies_and_replays_all_fields_and_rejects_a_mismatched_weekend() {
    let session = wit::Session {
        name: "morning".into(),
        opens_at: "09:30:00".into(),
        closes_at: "11:30:00".into(),
        kind: "CONTINUOUS".into(),
        trading_day_offset: 0,
        orders: true,
        market_data: true,
    };
    let template = wit::Calendar {
        id: "CN_XSHG".into(),
        venue: "XSHG".into(),
        timezone: "Asia/Shanghai".into(),
        profile: Some("CN_A_SHARE_DAY@2025.1".into()),
        sessions: vec![session.clone()],
        holidays: vec![],
        weekend: vec![5, 6],
        special: vec![wit::Schedule {
            day: "2025-01-03".into(),
            closed: false,
            sessions: vec![session],
        }],
        version: "1".into(),
        effective_from: None,
        effective_to: None,
    };
    let request = wit::OperationRequest::HistoricalCalendar(wit::HistoricalCalendarRequest {
        template: template.clone(),
        start: "2025-01-01".into(),
        end: "2025-01-03".into(),
    });
    let expected = OperationResult::HistoricalCalendar(wit::Calendar {
        holidays: vec!["2025-01-01".into()],
        weekend: vec![],
        effective_from: Some("2025-01-01".into()),
        effective_to: Some("2025-01-04".into()),
        ..template
    });
    let morning = json!({
        "name":"morning","opens-at":"09:30:00","closes-at":"11:30:00","kind":"CONTINUOUS",
        "trading-day-offset":0,"orders":true,"market-data":true
    });
    let mut result = json!({"historical-calendar":{
        "id":"CN_XSHG","venue":"XSHG","timezone":"Asia/Shanghai","profile":"CN_A_SHARE_DAY@2025.1",
        "sessions":[morning],"holidays":["2025-01-01"],"weekend":[],
        "special":[{"day":"2025-01-03","closed":false,"sessions":[morning]}],
        "version":"1","effective-from":"2025-01-01","effective-to":"2025-01-04"
    }});
    let body = b"trade_cal";
    let wire = json!({"method":"post","route":"daily","host":"fixture.invalid","port":443,
        "path":"/","query":"","body":body});
    let send = json!({"transport":{"id":1,"effect":{
        "http":{"route":"daily","method":"post","query":[],"body":body}
    }}});
    let raw = json!([["20250101", 0], ["20250102", 1], ["20250103", 1]]);
    let bytes = serde_json::to_vec(&raw).unwrap();
    let artifact = verifier(
        "historical-calendar",
        &wire,
        Some((&bytes, &result)),
        &Value::Null,
    );
    let steps = [send, json!({"done":result})];
    let open =
        || load_source_fixture_with_verifier(FixtureKind::Day, &steps, None, Some(&artifact));
    let mut driver = Driver {
        calls: 0,
        replies: [http_response(raw.clone())].into(),
    };
    let mut recorder = Capture::default();
    let output = {
        let mut source = open();
        let mut operation = source
            .start(
                request.clone(),
                &mut driver,
                &super::super::super::Clock,
                Some(&mut recorder),
            )
            .unwrap();
        super::super::super::immediately(operation.next()).unwrap()
    };
    let SourceOutput::HistoricalLookup {
        result: delivered,
        receipt: confirmed,
    } = output
    else {
        panic!("历史日历缺少确认回执")
    };
    assert_eq!(delivered, expected);
    assert_eq!(confirmed, receipt());
    assert!(recorder.finished);
    assert_eq!(driver.calls, 1);
    assert_eq!(
        open()
            .replay_historical_lookup(&request, &confirmed, &mut recorder)
            .unwrap(),
        expected
    );

    // 正例的周末列表按契约为空。只改核验器的返回值，防止读回时丢弃该字段仍能通过。
    result["historical-calendar"]["weekend"] = json!([5, 6]);
    let wrong = verifier(
        "historical-calendar",
        &wire,
        Some((&bytes, &result)),
        &Value::Null,
    );
    let error = run(
        FixtureKind::Day,
        Some(&wrong),
        request,
        &steps,
        vec![http_response(raw)],
        1,
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("WASM_SOURCE_LOOKUP_EVIDENCE"),
        "{error}"
    );
}

#[test]
fn historical_fund_lookup_rejects_incomplete_same_venue_candidates_before_recording() {
    let complete = json!({"historical-securities": {
        "scope":"listed-fund-candidates", "rows":[
            {"instrument":"501018.XSHG","name":"上海LOF","market":"E","listed-on":"2018-01-19","delisted-on":null},
            {"instrument":"510300.XSHG","name":"沪深300ETF","market":"E","listed-on":"2012-05-28","delisted-on":null}
        ]
    }});
    let mut omitted = complete.clone();
    omitted["historical-securities"]["rows"]
        .as_array_mut()
        .unwrap()
        .pop();
    let original = json!(["510300.SH", "159919.SZ", "501018.SH"]);
    let bytes = serde_json::to_vec(&original).unwrap();
    let body = b"fund_basic";
    let wire = json!({"method":"post","route":"daily","host":"fixture.invalid","port":443,
        "path":"/","query":"","body":body});
    let verifier = verifier(
        "historical-securities",
        &wire,
        Some((&bytes, &complete)),
        &json!({"historical-securities":{"scope":"listed-fund-candidates","rows":[]}}),
    );
    let send = json!({"transport":{"id":1,"effect":{
        "http":{"route":"daily","method":"post","query":[],"body":body}
    }}});
    let mut session = load_source_fixture_with_verifier(
        FixtureKind::Day,
        &[send, json!({"done":omitted})],
        None,
        Some(&verifier),
    );
    let request =
        wit::OperationRequest::HistoricalSecurities(wit::SecurityScope::ListedFundCandidates);
    let mut driver = Driver {
        calls: 0,
        replies: [http_response(original)].into(),
    };
    let mut recorder = Capture::default();
    let err = {
        let mut operation = session
            .start(
                request,
                &mut driver,
                &super::super::super::Clock,
                Some(&mut recorder),
            )
            .unwrap();
        super::super::super::immediately(operation.next()).unwrap_err()
    };
    assert!(
        err.to_string().contains("WASM_SOURCE_LOOKUP_EVIDENCE"),
        "{err}"
    );
    assert_eq!(driver.calls, 1);
    assert!(recorder.rows.is_empty());
    assert!(!recorder.finished);
}

#[test]
fn source_verifier_loading_checks_export_identity_imports_and_artifact_separation() {
    fn lookup_component(resolve: &Resolve, package: wit_parser::PackageId) -> Vec<u8> {
        let world = resolve.packages[package].worlds["source-lookup-verifier"];
        let mut module = wit_component::dummy_module(resolve, world, ABI);
        embed_component_metadata(&mut module, resolve, world, StringEncoding::UTF8, true).unwrap();
        ComponentEncoder::default()
            .module(&module)
            .unwrap()
            .validate(true)
            .encode()
            .unwrap()
    }

    let load = |bytes: &[u8]| {
        try_load_source_fixture(
            FixtureKind::Quotes,
            &[],
            None,
            Some(bytes),
            Some(crate::sha256_hex(bytes)),
        )
    };
    let (mut resolve, package) = contract();
    assert!(load(&lookup_component(&resolve, package)).is_ok());

    let lookup = resolve.packages[package].worlds["source-lookup-verifier"];
    let provider = resolve.packages[package].worlds["data-source-provider"];
    resolve.worlds[lookup].imports = resolve.worlds[provider].imports.clone();
    let imports_authority = lookup_component(&resolve, package);

    let old_wit = SOURCE_VERIFIER_WIT
        .replace(
            "onlyalpha:provider@1.0.0",
            "onlyalpha:source-verifier@1.0.0",
        )
        .replace("source-lookup-verification", "lookup");
    let mut old = Resolve::default();
    let old_package = old.push_str("old-source-verifier.wit", &old_wit).unwrap();
    let old_exports = lookup_component(&old, old_package);
    for invalid in [&imports_authority, &old_exports] {
        let error = load(invalid).err().expect("component must be rejected");
        assert!(
            matches!(&error, crate::Error::ContractExportMismatch { expected, .. }
                if expected == "onlyalpha:provider/source-lookup-verifier@1.0.0"),
            "{error}"
        );
    }
    let execution_artifact = artifact(FixtureKind::Quotes, &[], None);
    let error = load(&execution_artifact)
        .err()
        .expect("the execution artifact cannot verify itself");
    assert!(
        matches!(&error, crate::Error::GuestError { code, .. }
            if code == "WASM_SOURCE_VERIFIER_ARTIFACT"),
        "{error}"
    );
}

#[test]
fn source_installation_pins_each_world_and_rejects_duplicate_or_swapped_slots() {
    use crate::source_plugin::{SourceVerifierInstallation, SourceVerifierWorld};
    let (resolve, package) = contract();
    let prepare = |world: &str| {
        let world = resolve.packages[package].worlds[world];
        let mut module = wit_component::dummy_module(&resolve, world, ABI);
        embed_component_metadata(&mut module, &resolve, world, StringEncoding::UTF8, true).unwrap();
        ComponentEncoder::default()
            .module(&module)
            .unwrap()
            .validate(true)
            .encode()
            .unwrap()
    };
    let lookup = prepare("source-lookup-verifier");
    let reference = prepare("source-reference-verifier");
    let lookup_sha = crate::sha256_hex(&lookup);
    let reference_sha = crate::sha256_hex(&reference);
    let verifier = |world, bytes, artifact_sha256| SourceVerifierInstallation {
        world,
        bytes,
        artifact_sha256,
    };
    let load = |verifiers: &[SourceVerifierInstallation<'_>]| {
        let manager = WasmPluginManager::new(ResourceBudget::default()).unwrap();
        load_source_fixture_with_installations(
            &manager,
            FixtureKind::Quotes,
            &[],
            None,
            verifiers,
            daily_route(),
        )
    };
    let lookup = || verifier(SourceVerifierWorld::Lookup, &lookup, &lookup_sha);
    let reference_verified =
        || verifier(SourceVerifierWorld::Reference, &reference, &reference_sha);
    assert!(load(&[lookup(), reference_verified()]).is_ok());
    assert!(load(&[lookup(), lookup()]).is_err());
    assert!(
        load(&[
            lookup(),
            verifier(SourceVerifierWorld::Daily, &reference, &reference_sha)
        ])
        .is_err()
    );
    assert!(
        load(&[
            lookup(),
            verifier(SourceVerifierWorld::Reference, &reference, &lookup_sha)
        ])
        .is_err()
    );
}

#[test]
fn lookup_expires_after_independent_verification_and_before_driver_handoff() {
    struct FuelClock<'a> {
        manager: &'a WasmPluginManager,
        expires_after_fuel: std::cell::Cell<u64>,
    }

    impl crate::io::IoClock for FuelClock<'_> {
        fn monotonic_ns(&self) -> u64 {
            if self.manager.metrics().total_fuel_consumed >= self.expires_after_fuel.get() {
                100
            } else {
                0
            }
        }

        fn received_at_ns(&self) -> i64 {
            30
        }

        fn until(&self, _: u64) -> impl std::future::Future<Output = ()> {
            std::future::pending()
        }
    }

    let verify = source_verifier_fixture("source-lookup-verifier", |name, function, image, _| {
        let result = function.result.unwrap();
        if name == "lookup-next-v1" {
            let wire = image.put(
                result,
                &json!({"method":"get","route":"ticker","host":"fixture.invalid","port":443,
                "path":"/api/v3/ticker/24hr","query":"symbols=%5B%22BTCUSDT%22%5D","body":[]}),
            );
            // The independent verifier advances the fake clock's fuel threshold, while a
            // dispatch would be observable immediately in the driver's call count.
            format!(
                "(local $checks i32) (loop $verify
                    (local.set $checks (i32.add (local.get $checks) (i32.const 1)))
                    (br_if $verify (i32.lt_u (local.get $checks) (i32.const 1024))))
                 (i32.const {wire})"
            )
        } else {
            format!("(i32.const {})", image.put(result, &Value::Null))
        }
    });
    let manager = WasmPluginManager::new(ResourceBudget::default()).unwrap();
    let mut session = load_source_fixture_in(
        &manager,
        FixtureKind::Quotes,
        &[rest_read(1, "ticker", &[("symbols", r#"["BTCUSDT"]"#)])],
        None,
        Some(&verify),
        Some(crate::sha256_hex(&verify)),
    )
    .unwrap();
    let clock = FuelClock {
        manager: &manager,
        expires_after_fuel: std::cell::Cell::new(u64::MAX),
    };
    let mut driver = Driver {
        calls: 0,
        replies: [http_response(json!([]))].into(),
    };
    {
        let mut operation = session
            .start(
                wit::OperationRequest::Quotes(vec!["BTCUSDT".into()]),
                &mut driver,
                &clock,
                None,
            )
            .unwrap();
        let threshold = manager.metrics().total_fuel_consumed + 1000;
        clock.expires_after_fuel.set(threshold);
        let error = super::super::super::immediately(operation.next()).unwrap_err();
        assert!(error.to_string().contains("WASM_IO_TIMEOUT"), "{error}");
        assert!(manager.metrics().total_fuel_consumed >= threshold);
    }
    assert_eq!(driver.calls, 0);
}
