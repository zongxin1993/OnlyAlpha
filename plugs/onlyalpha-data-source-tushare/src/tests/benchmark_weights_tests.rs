use super::*;
use onlyalpha_backtest_analysis::{
    AttributionSourceEvidence, BacktestAttributionRequest, BacktestAttributionSources,
    SourceCutoff, SourceIssue, analyze_backtest_attribution,
};
use onlyalpha_runtime::trading::backtest::CompletedCallbackBacktest;

struct ReceiptStore(Option<BenchmarkWeightReceipt>);

impl BenchmarkWeightReceiptReader for ReceiptStore {
    fn read_receipt(&self, _: &BenchmarkWeightSelection) -> Result<Option<BenchmarkWeightReceipt>> {
        Ok(self.0.clone())
    }
}

struct BodyStore(Result<Option<BenchmarkWeightOriginal>>);

impl BenchmarkWeightOriginalReader for BodyStore {
    fn read_original(&self, _: &str) -> Result<Option<BenchmarkWeightOriginal>> {
        self.0.clone()
    }
}

struct Fixture {
    receipt: BenchmarkWeightReceipt,
    original: BenchmarkWeightOriginal,
    table: Value,
}

fn replay_window() -> (CompletedCallbackBacktest, Csi300Window) {
    let (completed, shanghai, _, inputs) =
        crate::attribution_test_replay::run_with_closes("8", "99.00");
    let shenzhen = crate::attribution_test_replay::shenzhen_calendar(&shanghai);
    let run = completed.attribution_window().unwrap();
    let cutoff = SourceCutoff {
        unix_nanos: run.end().time_nanos() + 1_000_000,
        identity: "frozen-report-cut".into(),
        closing: None,
    };
    let window =
        Csi300Window::new(run, [&inputs[0], &inputs[1]], &shanghai, &shenzhen, cutoff).unwrap();
    (completed, window)
}

fn opening(window: &Csi300Window) -> i128 {
    window.context().period.start.key.unix_nanos
}

fn phase(window: &Csi300Window, order: Ordering) -> RecordedSourcePhase {
    RecordedSourcePhase {
        cut_identity: window.context().period.start.identity.clone(),
        order,
        source_ref: "owner-cut-order".into(),
    }
}

fn moment(unix_nanos: i128, phase: Option<RecordedSourcePhase>) -> RecordedSourceMoment {
    RecordedSourceMoment { unix_nanos, phase }
}

fn exact(unix_nanos: i128) -> WeightObservation {
    WeightObservation::Exact(moment(unix_nanos, None))
}

impl Fixture {
    fn confirmed(window: &Csi300Window) -> Self {
        let start = opening(window);
        let selection = BenchmarkWeightSelection {
            source_id: "synthetic-weight-source".into(),
            capture: "held-original-capture".into(),
            revision: "csi300-capture-r1".into(),
            query: Csi300WeightQuery {
                symbol: Csi300TushareSymbol::Shenzhen,
                trade_date: window.dates()[0],
            },
        };
        let request = selection.query.request_record();
        let trade_date = &request["params"]["trade_date"];
        let codes: Vec<_> = (0..300)
            .map(|idx| match idx {
                0..100 => format!("{:06}.SZ", idx + 1),
                _ => format!("{:06}.SH", 600_000 + idx - 100),
            })
            .collect();
        let rows: Vec<_> = codes
            .iter()
            .enumerate()
            .map(|(idx, symbol)| {
                let weight = if idx < 100 { json!(0.2) } else { json!(0.4) };
                json!(["399300.SZ", symbol, trade_date, weight])
            })
            .collect();
        let table = json!({"code": 0, "data": {"fields": FIELDS, "items": rows}});
        let original = BenchmarkWeightOriginal {
            reference: "retained-response-bytes".into(),
            request: request.clone(),
            raw: onlyalpha_json::compact_bytes(&table),
        };
        let receipt = BenchmarkWeightReceipt {
            selection,
            index_id: "000300".into(),
            edition: "synthetic-official-edition".into(),
            calendar_fingerprints: window.calendar_fingerprints().clone(),
            original_ref: "independent-completeness-and-original-binding".into(),
            response_ref: original.reference.clone(),
            request,
            raw_sha256: archive_sha256(&original.raw),
            valued_at: moment(start, Some(phase(window, Ordering::Equal))),
            rule: BenchmarkWeightRule {
                source_ref: "current-edition-effective-range".into(),
                effective_at: moment(start - 86_400_000_000_000, None),
                effective_until: None,
            },
            published_at: exact(start - 3_000),
            received_at: Some(exact(start - 2_000)),
            complete_at: Some(exact(start - 1_000)),
            coverage: Some(BenchmarkWeightCoverage {
                source_ref: "owner-confirmed-full-roster-and-equity-symbols".into(),
                members: codes
                    .iter()
                    .map(|symbol| equity_id(symbol).unwrap())
                    .collect(),
            }),
            precision: Some(OfficialWeightPrecision {
                convention: WeightPrecisionConvention::Exact,
                decimal_places: 1,
                source_ref: "owner-confirmed-per-row-precision".into(),
            }),
            zero_cash_ref: Some("owner-confirmed-fully-invested-index".into()),
        };
        Self {
            receipt,
            original,
            table,
        }
    }

    fn publish_edited_response(&mut self) {
        self.original.raw = onlyalpha_json::compact_bytes(&self.table);
        self.receipt.raw_sha256 = archive_sha256(&self.original.raw);
    }

    fn original_only_edit(&mut self) {
        self.original.raw = onlyalpha_json::compact_bytes(&self.table);
    }

    fn result(&self, window: &Csi300Window) -> Result<Option<SourceSnapshot>> {
        let receipts = ReceiptStore(Some(self.receipt.clone()));
        let original = BodyStore(Ok(Some(self.original.clone())));
        let reader = BenchmarkWeightReader::new(
            window,
            self.receipt.selection.clone(),
            &receipts,
            &original,
        )?;
        let Some(pin) = reader.pin()? else {
            return Ok(None);
        };
        reader.read(&pin, window.context())
    }

    fn report_evidence(
        &self,
        completed: &CompletedCallbackBacktest,
        window: &Csi300Window,
    ) -> AttributionSourceEvidence {
        let receipts = ReceiptStore(Some(self.receipt.clone()));
        let original = BodyStore(Ok(Some(self.original.clone())));
        let reader = BenchmarkWeightReader::new(
            window,
            self.receipt.selection.clone(),
            &receipts,
            &original,
        )
        .unwrap();
        let request = BacktestAttributionRequest {
            cutoff: window.cutoff().clone(),
            sources: BacktestAttributionSources {
                benchmark: reader.pin().unwrap(),
                ..Default::default()
            },
            strategy_requires_formal_reconciliation: false,
        };
        analyze_backtest_attribution(completed.attribution_window().unwrap(), &request, &reader)
            .unwrap()
            .sources[&SourceKind::Benchmark]
            .clone()
    }
}

#[test]
fn full_exact_percent_weights_and_cash_are_order_independent() {
    let (_, window) = replay_window();
    let mut fixture = Fixture::confirmed(&window);
    let snapshot = fixture.result(&window).unwrap().unwrap();
    let SourceFacts::Benchmark(data) = &snapshot.facts else {
        panic!("benchmark source")
    };
    assert_eq!(data.benchmark_id, "CSI:000300");
    assert_eq!(data.total_value, "100".parse().unwrap());
    assert_eq!(data.cash_value, Some(zero()));
    assert!(data.cash_return.is_none());
    assert_eq!(data.positions.len(), 300);
    let shenzhen: Vec<_> = data
        .positions
        .iter()
        .filter(|row| row.instrument.venue().value() == "XSHE")
        .collect();
    assert_eq!(shenzhen.len(), 100);
    assert!(
        shenzhen
            .iter()
            .all(|row| row.value == "0.2".parse().unwrap())
    );
    let shanghai: Vec<_> = data
        .positions
        .iter()
        .filter(|row| row.instrument.venue().value() == "XSHG")
        .collect();
    assert_eq!(shanghai.len(), 200);
    assert!(
        shanghai
            .iter()
            .all(|row| row.value == "0.4".parse().unwrap())
    );
    fixture.receipt.coverage.as_mut().unwrap().members.reverse();
    assert_eq!(fixture.result(&window).unwrap(), Some(snapshot.clone()));
    fixture.table["data"]["items"]
        .as_array_mut()
        .unwrap()
        .reverse();
    fixture.publish_edited_response();
    let reversed = fixture.result(&window).unwrap().unwrap();
    assert_eq!(reversed.facts, snapshot.facts);
    assert_ne!(reversed.binding.snapshot, snapshot.binding.snapshot);
}

#[test]
fn malformed_fields_mixed_scope_and_invalid_weights_are_rejected() {
    let (_, window) = replay_window();
    for (col, cell) in [
        (0, json!("000300.SH")),
        (0, json!("H00300.CSI")),
        (1, json!("430001.BJ")),
        (1, json!("600000.SH")),
        (1, json!("600888.SH")),
        (2, json!("20250103")),
        (3, json!(0)),
        (3, json!(-0.2)),
        (3, json!("0.2")),
        (3, json!(0.19999)),
    ] {
        let mut fixture = Fixture::confirmed(&window);
        fixture.table["data"]["items"][0][col] = cell;
        fixture.publish_edited_response();
        assert_eq!(fixture.result(&window), Err(BAD), "corrupt column {col}");
    }
    let mut fixture = Fixture::confirmed(&window);
    fixture.table["data"]["fields"][3] = json!("reported_weight");
    fixture.publish_edited_response();
    assert_eq!(fixture.result(&window), Err(BAD));
}

#[test]
fn incomplete_deliveries_and_unproved_precision_or_cash_are_absent() {
    let (_, window) = replay_window();
    let mut fixture = Fixture::confirmed(&window);
    fixture.table["data"]["items"].as_array_mut().unwrap().pop();
    fixture.publish_edited_response();
    assert_eq!(fixture.result(&window).unwrap(), None);

    for amount in [0.1, 0.2, 0.3] {
        let mut fixture = Fixture::confirmed(&window);
        fixture.table["data"]["items"][0][3] = json!(amount);
        fixture.receipt.precision = None;
        fixture.publish_edited_response();
        assert_eq!(
            fixture.result(&window).unwrap(),
            None,
            "even a rounded vector summing to 100 lacks exact per-row proof"
        );
    }
    for amount in [0.1, 0.3] {
        let mut fixture = Fixture::confirmed(&window);
        fixture.table["data"]["items"][0][3] = json!(amount);
        fixture.publish_edited_response();
        assert_eq!(fixture.result(&window), Err(BAD));
    }
    let mut cash = Fixture::confirmed(&window);
    cash.receipt.zero_cash_ref = None;
    assert_eq!(cash.result(&window).unwrap(), None);
}

#[test]
fn dropping_one_proof_does_not_hide_an_independently_proved_contradiction() {
    let (_, window) = replay_window();
    let mut fixture = Fixture::confirmed(&window);
    fixture.receipt.precision = None;
    assert_eq!(fixture.result(&window).unwrap(), None);

    fixture.table["data"]["items"][0][1] = json!("600888.SH");
    fixture.publish_edited_response();
    assert_eq!(fixture.result(&window), Err(BAD));

    let mut fixture = Fixture::confirmed(&window);
    fixture.receipt.coverage = None;
    assert_eq!(fixture.result(&window).unwrap(), None);
    fixture.table["data"]["items"][0][3] = json!(0.19999);
    fixture.publish_edited_response();
    assert_eq!(fixture.result(&window), Err(BAD));
}

#[test]
fn requires_exact_valuation_cut_and_rules_in_effect() {
    let (completed, window) = replay_window();
    let start = opening(&window);
    let mut fixture = Fixture::confirmed(&window);
    assert!(matches!(
        fixture.report_evidence(&completed, &window),
        AttributionSourceEvidence::Consumed(_)
    ));

    fixture.receipt.valued_at = moment(start, None);
    assert!(matches!(
        fixture.report_evidence(&completed, &window),
        AttributionSourceEvidence::Issue {
            reason: SourceIssue::UnprovedPhase,
            ..
        }
    ));

    fixture.receipt.valued_at = moment(start, Some(phase(&window, Ordering::Less)));
    assert_eq!(fixture.result(&window), Err(BAD));

    fixture.receipt.valued_at = moment(start - 1, None);
    assert_eq!(fixture.result(&window), Err(BAD));

    fixture.receipt.valued_at = moment(start, Some(phase(&window, Ordering::Equal)));
    fixture.receipt.rule.effective_at = moment(start, Some(phase(&window, Ordering::Greater)));
    assert!(matches!(
        fixture.report_evidence(&completed, &window),
        AttributionSourceEvidence::Issue {
            reason: SourceIssue::InapplicableAtOpening,
            ..
        }
    ));
}

#[test]
fn distinguishes_late_or_missing_acquisition_and_unresolved_microsecond_phase() {
    let (completed, window) = replay_window();
    let start = opening(&window);
    let mut fixture = Fixture::confirmed(&window);
    for (complete_at, expected) in [
        (None, SourceIssue::MissingAcquisition),
        (Some(exact(start)), SourceIssue::UnprovedPhase),
        (Some(exact(start + 1)), SourceIssue::InapplicableAtOpening),
        (
            Some(WeightObservation::MicrosecondBucket {
                start_nanos: start,
                phase: None,
            }),
            SourceIssue::UnprovedPhase,
        ),
        (
            Some(WeightObservation::MicrosecondBucket {
                start_nanos: start + 1_000,
                phase: None,
            }),
            SourceIssue::InapplicableAtOpening,
        ),
    ] {
        fixture.receipt.complete_at = complete_at;
        assert!(
            matches!(fixture.report_evidence(&completed, &window), AttributionSourceEvidence::Issue { reason, .. } if reason == expected)
        );
    }
    fixture.receipt.complete_at = Some(WeightObservation::MicrosecondBucket {
        start_nanos: start - 1_000,
        phase: None,
    });
    assert!(matches!(
        fixture.report_evidence(&completed, &window),
        AttributionSourceEvidence::Consumed(_)
    ));
    fixture.receipt.complete_at = Some(WeightObservation::MicrosecondBucket {
        start_nanos: start,
        phase: Some(phase(&window, Ordering::Less)),
    });
    assert!(matches!(
        fixture.report_evidence(&completed, &window),
        AttributionSourceEvidence::Consumed(_)
    ));
    fixture.receipt.complete_at = Some(WeightObservation::MicrosecondBucket {
        start_nanos: start + 1_000,
        phase: Some(phase(&window, Ordering::Less)),
    });
    assert_eq!(fixture.result(&window), Err(BAD));

    fixture.receipt.complete_at = Some(WeightObservation::Exact(moment(
        start,
        Some(phase(&window, Ordering::Less)),
    )));
    fixture.receipt.received_at = Some(WeightObservation::Exact(moment(
        start,
        Some(phase(&window, Ordering::Greater)),
    )));
    assert_eq!(fixture.result(&window), Err(BAD));

    fixture.receipt.published_at = exact(start + 1);
    fixture.receipt.received_at = Some(exact(start + 2));
    fixture.receipt.complete_at = Some(WeightObservation::MicrosecondBucket {
        start_nanos: start,
        phase: None,
    });
    assert!(matches!(
        fixture.report_evidence(&completed, &window),
        AttributionSourceEvidence::Issue {
            reason: SourceIssue::InapplicableAtOpening,
            ..
        }
    ));
    for order in [Ordering::Equal, Ordering::Less] {
        fixture.receipt.complete_at = Some(WeightObservation::MicrosecondBucket {
            start_nanos: start,
            phase: Some(phase(&window, order)),
        });
        assert_eq!(fixture.result(&window), Err(BAD));
    }
    fixture.receipt.complete_at = Some(WeightObservation::MicrosecondBucket {
        start_nanos: start,
        phase: Some(phase(&window, Ordering::Greater)),
    });
    assert!(matches!(
        fixture.report_evidence(&completed, &window),
        AttributionSourceEvidence::Issue {
            reason: SourceIssue::InapplicableAtOpening,
            ..
        }
    ));
}

#[test]
fn proven_lateness_of_one_required_stage_survives_other_acquisition_gaps() {
    let (completed, window) = replay_window();
    let start = opening(&window);
    let crossing = |phase| {
        Some(WeightObservation::MicrosecondBucket {
            start_nanos: start,
            phase,
        })
    };
    let early = || Some(exact(start - 1_000));
    let late = || Some(exact(start + 1));
    for (receipt_at, complete_at, expected) in [
        (late(), None, SourceIssue::InapplicableAtOpening),
        (None, late(), SourceIssue::InapplicableAtOpening),
        (late(), crossing(None), SourceIssue::InapplicableAtOpening),
        (
            crossing(Some(phase(&window, Ordering::Greater))),
            None,
            SourceIssue::InapplicableAtOpening,
        ),
        (crossing(None), None, SourceIssue::MissingAcquisition),
        (early(), None, SourceIssue::MissingAcquisition),
        (None, early(), SourceIssue::MissingAcquisition),
        (early(), crossing(None), SourceIssue::UnprovedPhase),
    ] {
        let mut fixture = Fixture::confirmed(&window);
        fixture.receipt.received_at = receipt_at;
        fixture.receipt.complete_at = complete_at;
        assert!(
            matches!(fixture.report_evidence(&completed, &window), AttributionSourceEvidence::Issue { reason, .. } if reason == expected),
            "expected {expected:?}",
        );
    }
    let mut contradictory = Fixture::confirmed(&window);
    contradictory.receipt.received_at = late();
    contradictory.receipt.complete_at = early();
    assert_eq!(contradictory.result(&window), Err(BAD));
}

#[test]
fn original_receipt_request_revision_and_bytes_are_independent() {
    let (_, window) = replay_window();
    let fixture = Fixture::confirmed(&window);
    let selection = fixture.receipt.selection.clone();
    let original = BodyStore(Ok(Some(fixture.original.clone())));
    let receipts = ReceiptStore(Some(fixture.receipt.clone()));
    let reader =
        BenchmarkWeightReader::new(&window, selection.clone(), &receipts, &original).unwrap();
    let pin = reader.pin().unwrap().unwrap();
    let first = reader.read(&pin, window.context()).unwrap().unwrap();
    let replay =
        BenchmarkWeightReader::new(&window, selection.clone(), &receipts, &original).unwrap();
    assert_eq!(replay.read(&pin, window.context()).unwrap(), Some(first));

    let missing_receipt = ReceiptStore(None);
    let absent =
        BenchmarkWeightReader::new(&window, selection.clone(), &missing_receipt, &original)
            .unwrap();
    assert_eq!(absent.read(&pin, window.context()).unwrap(), None);
    let missing_body = BodyStore(Ok(None));
    let unavailable =
        BenchmarkWeightReader::new(&window, selection.clone(), &receipts, &missing_body).unwrap();
    assert_eq!(
        unavailable.read(&pin, window.context()),
        Err(SourceReadError::Unreadable)
    );
    let inaccessible = BodyStore(Err(SourceReadError::Unreadable));
    let unreadable =
        BenchmarkWeightReader::new(&window, selection.clone(), &receipts, &inaccessible).unwrap();
    assert_eq!(
        unreadable.read(&pin, window.context()),
        Err(SourceReadError::Unreadable)
    );

    let mut inconsistent = fixture.receipt.clone();
    inconsistent.valued_at.unix_nanos -= 1;
    let bad_clock = ReceiptStore(Some(inconsistent));
    let invalid_before_read =
        BenchmarkWeightReader::new(&window, selection.clone(), &bad_clock, &missing_body).unwrap();
    assert_eq!(invalid_before_read.pin(), Err(BAD));

    let mut inconsistent = fixture.receipt.clone();
    inconsistent.precision = None;
    inconsistent.zero_cash_ref = Some(String::new());
    let bad_cash = ReceiptStore(Some(inconsistent));
    let invalid_before_read =
        BenchmarkWeightReader::new(&window, selection.clone(), &bad_cash, &missing_body).unwrap();
    assert_eq!(invalid_before_read.pin(), Err(BAD));

    let mut altered = Fixture::confirmed(&window);
    altered.table["data"]["items"] = json!([]);
    altered.original_only_edit();
    assert_eq!(altered.result(&window), Err(BAD));

    altered.publish_edited_response();
    let changed_receipts = ReceiptStore(Some(altered.receipt));
    let changed_original = BodyStore(Ok(Some(altered.original)));
    let changed = BenchmarkWeightReader::new(
        &window,
        selection.clone(),
        &changed_receipts,
        &changed_original,
    )
    .unwrap();
    assert_eq!(changed.pin().unwrap(), None);
    assert_eq!(
        changed.read(&pin, window.context()),
        Err(BAD),
        "a different authenticated empty receipt is not the pinned snapshot"
    );

    let mut newer = fixture.receipt;
    newer.selection.revision = "csi300-capture-r2".into();
    let latest = ReceiptStore(Some(newer));
    let no_fallback =
        BenchmarkWeightReader::new(&window, selection.clone(), &latest, &original).unwrap();
    assert_eq!(no_fallback.read(&pin, window.context()), Err(BAD));

    let mut stale = selection;
    stale.query.trade_date = "2025-01-03".parse().unwrap();
    assert!(matches!(
        BenchmarkWeightReader::new(&window, stale, &receipts, &original),
        Err(BAD)
    ));
}
