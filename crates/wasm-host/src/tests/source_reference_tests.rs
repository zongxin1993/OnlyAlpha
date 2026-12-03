//! Reference provenance through the execution component, transport and independent verifier.
use super::*;

const CAPTURED_AT: &str = "2026-09-01T08:00:01Z";
const FIRST_START: &str = "2026-09-01T00:00:00Z";
const SECOND_START: &str = "2026-09-02T00:00:00Z";
const ROLE_ENDPOINTS: &[(wit::ReferenceRole, &str, &str)] = &[
    (
        wit::ReferenceRole::SpotExchangeInfo,
        "spot-exchange-info",
        "/api/v3/exchangeInfo",
    ),
    (
        wit::ReferenceRole::SpotExecutionRules,
        "spot-execution-rules",
        "/api/v3/executionRules",
    ),
    (
        wit::ReferenceRole::UsdmExchangeInfo,
        "usdm-exchange-info",
        "/fapi/v1/exchangeInfo",
    ),
    (
        wit::ReferenceRole::UsdmFundingInfo,
        "usdm-funding-info",
        "/fapi/v1/fundingInfo",
    ),
    (
        wit::ReferenceRole::UsdmLeverageBrackets,
        "usdm-leverage-brackets",
        "/fapi/v1/leverageBracket",
    ),
    (
        wit::ReferenceRole::UsdmAccount,
        "usdm-account",
        "ONLYALPHA_BINANCE_USDM_ACCOUNT_PROFILE@1",
    ),
];

fn input(spot_symbol: Option<&str>, coverage: &str) -> wit::ReferenceInput {
    let symbols = spot_symbol.map(|symbol| [symbol]);
    reference_input(symbols.as_ref().map(|symbols| symbols.as_slice()), coverage)
}

fn reference_input(spot_symbols: Option<&[&str]>, coverage: &str) -> wit::ReferenceInput {
    let (roles, scope, parameters) = match spot_symbols {
        Some(symbols) => (
            &ROLE_ENDPOINTS[..2],
            wit::ReferenceScope::Spot(wit::SpotReferenceScope {
                environment: "GLOBAL".into(),
                request: wit::SpotCaptureRequest {
                    symbols: symbols.iter().map(|symbol| (*symbol).into()).collect(),
                    captured_at: CAPTURED_AT.into(),
                },
            }),
            vec![("symbols".into(), json!(symbols).to_string())],
        ),
        None => (
            &ROLE_ENDPOINTS[2..],
            wit::ReferenceScope::Usdm(wit::UsdmReferenceScope {
                captured_at: CAPTURED_AT.into(),
                coverage_start: coverage.into(),
                coverage_end: None,
            }),
            vec![],
        ),
    };
    let inputs = roles
        .iter()
        .enumerate()
        .map(|(index, &(role, _, endpoint))| {
            let bytes = if index == 0 {
                json!({"symbols":spot_symbols.unwrap_or(&["ETHUSDT"])})
                    .to_string()
                    .into_bytes()
            } else {
                json!({"fixture-role":endpoint}).to_string().into_bytes()
            };
            wit::ReferencePart {
                role,
                source_ref: endpoint.into(),
                request_parameters: parameters.clone(),
                original_sha256: crate::sha256_hex(&bytes),
                bytes,
            }
        })
        .collect();
    wit::ReferenceInput { scope, inputs }
}

fn part_json(part: &wit::ReferencePart) -> Value {
    let (_, role, _) = ROLE_ENDPOINTS
        .iter()
        .find(|(role, _, _)| *role == part.role)
        .unwrap();
    json!({
        "role": role, "source-ref": part.source_ref, "request-parameters": part.request_parameters,
        "original-sha256": part.original_sha256, "bytes": part.bytes,
    })
}

fn capture(input: &wit::ReferenceInput) -> Value {
    let (scope, kinds, discriminator) = match &input.scope {
        wit::ReferenceScope::Spot(scope) => (
            json!({"spot":{"environment":scope.environment,"request":{"symbols":scope.request.symbols,"captured-at":scope.request.captured_at}}}),
            &["spot"][..],
            scope.request.symbols.join(","),
        ),
        wit::ReferenceScope::Usdm(scope) => (
            json!({"usdm":{"captured-at":scope.captured_at,"coverage-start":scope.coverage_start,"coverage-end":scope.coverage_end}}),
            &["usdm-public", "usdm-account"][..],
            scope.coverage_start.clone(),
        ),
    };
    let documents: Vec<_> = kinds.iter().map(|kind| {
        let bytes = json!({"kind":kind,"selected":discriminator}).to_string().into_bytes();
        let digest = crate::sha256_hex(&bytes);
        json!({"kind":kind,"id":kind,"fingerprint":digest,"document-sha256":digest,"bytes":bytes})
    }).collect();
    let manifest = json!({"scope":scope,"documents":documents})
        .to_string()
        .into_bytes();
    json!({
        "scope":scope,"capture-fingerprint":crate::sha256_hex(&manifest),"manifest-bytes":manifest,
        "manifest-sha256":crate::sha256_hex(&manifest),"documents":documents,
        "sources":input.inputs.iter().map(part_json).collect::<Vec<_>>(),
    })
}

fn verifier(cases: &[wit::ReferenceInput]) -> Vec<u8> {
    source_verifier_fixture(
        "source-reference-verifier",
        |name, function, image, resolve| {
            assert_eq!(name, "reference-v1");
            assert!(
                resolve
                    .wasm_signature(ABI.export_variant(), function)
                    .indirect_params
            );
            let offsets = image
                .layout
                .field_offsets(function.params.iter().map(|param| &param.ty));
            let input_offset = offsets[1].0.size_wasm32();
            let input_type = offsets[1].1;
            let observed_offset = offsets[2].0.size_wasm32();
            let TypeDefKind::List(observation_type) = image.kind(*offsets[2].1) else {
                panic!("expected verifier's list of wire observations");
            };
            let observation_type = *observation_type;
            let (request_wire_offset, request_wire_type) = image.field(observation_type, "request");
            let (response_wire_offset, response_wire_type) =
                image.field(observation_type, "response");
            let (query_offset, _) = image.field(request_wire_type, "query");
            let (path_offset, _) = image.field(request_wire_type, "path");
            let (timestamp_offset, _) = image.field(response_wire_type, "received-at-ns");
            let (parts_offset, _) = image.field(*input_type, "inputs");
            let (scope_offset, scope_type) = image.field(*input_type, "scope");
            let (spot_offset, spot_type) = image.case(scope_type, "spot");
            let (request_offset, request_type) = image.field(spot_type, "request");
            let (symbols_offset, _) = image.field(request_type, "symbols");
            let (usdm_offset, usdm_type) = image.case(scope_type, "usdm");
            let (coverage_offset, _) = image.field(usdm_type, "coverage-start");
            let parts_ty = match image.kind(image.field(*input_type, "inputs").1) {
                TypeDefKind::List(part_ty) => *part_ty,
                other => panic!("expected verifier's list of Reference parts, got {other:?}"),
            };
            let (body_offset, _) = image.field(parts_ty, "bytes");
            let parts_offset = input_offset + parts_offset;
            let scope_offset = input_offset + scope_offset;
            let coverage_offset = scope_offset + usdm_offset + coverage_offset;
            let symbols_offset = scope_offset + spot_offset + request_offset + symbols_offset;
            let range = |pointer: &str, offset: usize, bytes: &[u8], image: &mut Image<'_>| {
                let expected = image.bytes(bytes);
                let len = bytes.len();
                format!(
                    r#"(i32.and
                (i32.eq (i32.load offset={} {}) (i32.const {len}))
                (call $equals (i32.load offset={offset} {}) (i32.const {expected}) (i32.const {len})))"#,
                    offset + 4,
                    pointer,
                    pointer
                )
            };
            let mut code = String::new();
            for case in cases {
                let expected = image.put(function.result.unwrap(), &capture(case));
                let parts = format!("(i32.load offset={parts_offset} (local.get 0))");
                let mut conditions = vec![format!(
                    "(i32.eq (i32.load offset={} (local.get 0)) (i32.const {}))",
                    parts_offset + 4,
                    case.inputs.len()
                )];
                for (index, part) in case.inputs.iter().enumerate() {
                    conditions.push(range(
                        &parts,
                        index * image.size(parts_ty) + body_offset,
                        &part.bytes,
                        image,
                    ));
                }
                let tag = match &case.scope {
                    wit::ReferenceScope::Spot(scope) => {
                        let symbols = format!("(i32.load offset={symbols_offset} (local.get 0))");
                        conditions.push(list_count(symbols_offset, scope.request.symbols.len()));
                        for (index, symbol) in scope.request.symbols.iter().enumerate() {
                            conditions.push(range(
                                &symbols,
                                index * image.size(Type::String),
                                symbol.as_bytes(),
                                image,
                            ));
                        }
                        conditions.push(list_count(observed_offset, 2));
                        let observations =
                            format!("(i32.load offset={observed_offset} (local.get 0))");
                        let query = format!(
                            "symbols={}",
                            case.inputs[0].request_parameters[0]
                                .1
                                .replace('[', "%5B")
                                .replace(']', "%5D")
                                .replace('"', "%22")
                                .replace(',', "%2C")
                        );
                        for (index, part) in case.inputs.iter().enumerate() {
                            let observation = index * image.size(observation_type);
                            conditions.push(range(
                                &observations,
                                observation + request_wire_offset + path_offset,
                                part.source_ref.as_bytes(),
                                image,
                            ));
                            conditions.push(range(
                                &observations,
                                observation + request_wire_offset + query_offset,
                                query.as_bytes(),
                                image,
                            ));
                            let timestamp = observation + response_wire_offset + timestamp_offset;
                            conditions.push(format!(
                            "(i64.eq (i64.load offset={timestamp} {observations}) (i64.const 30))"
                        ));
                        }
                        0
                    }
                    wit::ReferenceScope::Usdm(scope) => {
                        conditions.push(list_count(observed_offset, 0));
                        conditions.push(range(
                            "(local.get 0)",
                            coverage_offset,
                            scope.coverage_start.as_bytes(),
                            image,
                        ));
                        1
                    }
                };
                conditions.insert(
                0,
                format!(
                    "(i32.eq (i32.load8_u offset={scope_offset} (local.get 0)) (i32.const {tag}))"
                ),
            );
                let condition = conditions
                    .into_iter()
                    .reduce(|lhs, rhs| format!("(i32.and {lhs} {rhs})"))
                    .unwrap();
                writeln!(
                    code,
                    "(if {condition} (then (return (i32.const {expected}))))"
                )
                .unwrap();
            }
            let absent = image.put(function.result.unwrap(), &Value::Null);
            format!("{code} (i32.const {absent})")
        },
    )
}

fn list_count(offset: usize, size: usize) -> String {
    format!(
        "(i32.eq (i32.load offset={} (local.get 0)) (i32.const {size}))",
        offset + 4
    )
}

fn response(part: &wit::ReferencePart, status: u16) -> TransportResponse {
    TransportResponse::Http(Response {
        status,
        received_at_ns: 30,
        retry_after_ms: None,
        bytes: part.bytes.clone(),
    })
}

fn run(
    kind: FixtureKind,
    request: wit::OperationRequest,
    steps: &[Value],
    replies: Vec<TransportResponse>,
    verifier: Option<&[u8]>,
    expected_reads: usize,
) -> Result<SourceOutput> {
    let mut session = load_source_fixture_with_verifier(kind, steps, None, verifier);
    let mut driver = Driver {
        calls: 0,
        replies: replies.into(),
    };
    let result = match session.start(request, &mut driver, &super::super::super::Clock, None) {
        Ok(mut operation) => super::super::super::immediately(operation.next()),
        Err(error) => Err(error),
    };
    assert_eq!(driver.calls, expected_reads);
    result
}

fn expect_error(output: Result<SourceOutput>, code: &str) {
    let error = output.unwrap_err();
    assert!(error.to_string().contains(code), "{error}");
}

#[test]
fn spot_reference_checks_actual_selector_and_normalized_document_before_publication() {
    let kind = FixtureKind::SpotReferenceCapture;
    let btc = input(Some("BTCUSDT"), FIRST_START);
    let eth = input(Some("ETHUSDT"), FIRST_START);
    let verifier = verifier(&[btc.clone(), eth.clone()]);
    let wit::ReferenceScope::Spot(scope) = &btc.scope else {
        unreachable!()
    };
    let request = wit::OperationRequest::CaptureSpotReference(scope.request.clone());
    let exchange = rest_read(1, "exchange-info", &[("symbols", r#"["BTCUSDT"]"#)]);
    let rules = rest_read(2, "spot-execution-rules", &[("symbols", r#"["BTCUSDT"]"#)]);
    let success = json!({"done":{"reference":capture(&btc)}});
    let replies = || btc.inputs.iter().map(|part| response(part, 200)).collect();
    assert!(matches!(
        run(kind, request.clone(), &[exchange.clone(), rules.clone(), success.clone()],
            replies(), Some(&verifier), 2).unwrap(),
        SourceOutput::Finished(wit::OperationResult::Reference(value))
            if value.sources == btc.inputs
    ));
    let wrong_exchange = rest_read(1, "exchange-info", &[("symbols", r#"["ETHUSDT"]"#)]);
    let wrong_role = rest_read(1, "spot-execution-rules", &[("symbols", r#"["BTCUSDT"]"#)]);
    for step in [wrong_exchange, wrong_role] {
        expect_error(
            run(kind, request.clone(), &[step], vec![], Some(&verifier), 0),
            "WASM_SOURCE_REFERENCE_SCOPE",
        );
    }
    expect_error(
        run(
            kind,
            request.clone(),
            &[exchange.clone(), rules.clone(), success.clone()],
            vec![response(&btc.inputs[0], 206)],
            Some(&verifier),
            1,
        ),
        "WASM_SOURCE_FAILED_RESPONSE",
    );
    expect_error(
        run(
            kind,
            request.clone(),
            std::slice::from_ref(&success),
            vec![],
            Some(&verifier),
            0,
        ),
        "WASM_SOURCE_REFERENCE_EVIDENCE",
    );
    expect_error(
        run(kind, request.clone(), &[], vec![], None, 0),
        "WASM_SOURCE_VERIFIER_REQUIRED",
    );
    let mut wrong_document = capture(&eth);
    wrong_document["scope"] = capture(&btc)["scope"].clone();
    wrong_document["sources"] = capture(&btc)["sources"].clone();
    expect_error(
        run(
            kind,
            request.clone(),
            &[
                exchange.clone(),
                rules.clone(),
                json!({"done":{"reference":wrong_document}}),
            ],
            replies(),
            Some(&verifier),
            2,
        ),
        "WASM_SOURCE_REFERENCE_EVIDENCE",
    );
    let mut eth_response = btc.inputs.clone();
    eth_response[0].bytes = eth.inputs[0].bytes.clone();
    expect_error(
        run(
            kind,
            request,
            &[exchange, rules, success],
            eth_response
                .iter()
                .map(|part| response(part, 200))
                .collect(),
            Some(&verifier),
            2,
        ),
        "WASM_SOURCE_VERIFIER_RESULT",
    );
}

#[test]
fn spot_reference_freezes_the_sorted_symbol_set_and_passes_the_actual_http_exchange() {
    let expected = reference_input(Some(&["BTCUSDT", "ETHUSDT"]), FIRST_START);
    let wit::ReferenceScope::Spot(scope) = &expected.scope else {
        unreachable!()
    };
    let mut submitted = scope.request.clone();
    submitted.symbols = vec!["ETHUSDT".into(), "BTCUSDT".into(), "ETHUSDT".into()];
    let request = wit::OperationRequest::CaptureSpotReference(submitted);
    let parameter = &[("symbols", r#"["BTCUSDT","ETHUSDT"]"#)];
    let steps = [
        rest_read(1, "exchange-info", parameter),
        rest_read(2, "spot-execution-rules", parameter),
        json!({"done":{"reference":capture(&expected)}}),
    ];
    let verifier = verifier(std::slice::from_ref(&expected));
    let replies = || {
        expected
            .inputs
            .iter()
            .map(|part| response(part, 200))
            .collect::<Vec<_>>()
    };
    assert!(matches!(
        run(FixtureKind::SpotReferenceCapture, request.clone(), &steps, replies(), Some(&verifier), 2).unwrap(),
        SourceOutput::Finished(wit::OperationResult::Reference(value)) if value.scope == expected.scope && value.sources == expected.inputs
    ));
    let mut changed = replies();
    let TransportResponse::Http(response) = &mut changed[1] else {
        unreachable!()
    };
    response.received_at_ns = 31;
    expect_error(
        run(
            FixtureKind::SpotReferenceCapture,
            request,
            &steps,
            changed,
            Some(&verifier),
            2,
        ),
        "WASM_SOURCE_VERIFIER_RESULT",
    );
}

#[test]
fn usdm_public_reference_stops_after_two_public_pages_and_requires_both_originals() {
    let kind = FixtureKind::UsdmReferenceCapture;
    let input = input(None, FIRST_START);
    let request = wit::OperationRequest::FetchUsdmPublicReference;
    let exchange = rest_read(1, "usdm-exchange-info", &[]);
    let funding = rest_read(2, "usdm-funding-info", &[]);
    let parts = &input.inputs[..2];
    let success = json!({"done":{"raw-reference":parts.iter().map(part_json).collect::<Vec<_>>()}});
    let replies = || parts.iter().map(|part| response(part, 200)).collect();
    assert!(matches!(
        run(kind, request.clone(), &[exchange.clone(), funding.clone(), success], replies(), None, 2).unwrap(),
        SourceOutput::Finished(wit::OperationResult::RawReference(actual)) if actual.as_slice() == parts
    ));
    expect_error(
        run(
            kind,
            request.clone(),
            &[rest_read(1, "usdm-leverage-brackets", &[])],
            vec![],
            None,
            0,
        ),
        "WASM_SOURCE_REFERENCE_SCOPE",
    );
    let mut swapped = parts.to_vec();
    swapped.reverse();
    expect_error(
        run(
            kind,
            request,
            &[
                exchange,
                funding,
                json!({"done":{"raw-reference":swapped.iter().map(part_json).collect::<Vec<_>>()}}),
            ],
            replies(),
            None,
            2,
        ),
        "WASM_SOURCE_REFERENCE_EVIDENCE",
    );
}

#[test]
fn offline_usdm_reference_binds_four_roles_and_the_exact_coverage_to_normalization() {
    let kind = FixtureKind::UsdmReferenceCapture;
    let first = input(None, FIRST_START);
    let second = input(None, SECOND_START);
    assert_eq!(first.inputs, second.inputs);
    let verifier = verifier(&[first.clone(), second.clone()]);
    let parent_capture = capture(&first);
    let mut session =
        load_source_fixture_with_verifier(kind, &[], Some(&parent_capture), Some(&verifier));
    let a = session.normalize_reference(&first).unwrap();
    assert_eq!(a.sources, first.inputs);
    let wrong = session
        .normalize_reference(&second)
        .unwrap_err()
        .to_string();
    assert!(wrong.contains("WASM_SOURCE_REFERENCE_EVIDENCE"), "{wrong}");
    let second_capture = capture(&second);
    let mut second_guest =
        load_source_fixture_with_verifier(kind, &[], Some(&second_capture), Some(&verifier));
    let b = second_guest.normalize_reference(&second).unwrap();
    assert_ne!(a.capture_fingerprint, b.capture_fingerprint);

    let mut invalid = first.clone();
    let wit::ReferenceScope::Usdm(scope) = &mut invalid.scope else {
        unreachable!()
    };
    scope.coverage_end = Some(FIRST_START.into());
    let error = session
        .normalize_reference(&invalid)
        .unwrap_err()
        .to_string();
    assert!(error.contains("WASM_SOURCE_REFERENCE_SCOPE"), "{error}");
    let mut missing = first.clone();
    missing.inputs.pop();
    let error = session
        .normalize_reference(&missing)
        .unwrap_err()
        .to_string();
    assert!(error.contains("WASM_SOURCE_REFERENCE_SCOPE"), "{error}");
    let mut swapped = first.clone();
    swapped.inputs.swap(2, 3);
    let error = session
        .normalize_reference(&swapped)
        .unwrap_err()
        .to_string();
    assert!(error.contains("WASM_SOURCE_REFERENCE_EVIDENCE"), "{error}");
}
