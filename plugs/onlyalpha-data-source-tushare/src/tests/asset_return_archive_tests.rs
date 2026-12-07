use super::*;
use crate::attribution_test_replay::run_with_closes;
use onlyalpha_analytics::{Metric, UnavailableReason};
use onlyalpha_backtest_analysis::{
    AttributionSourceEvidence, BacktestAttributionRequest, BacktestAttributionSources, PhaseProof,
    SourceCutoff, SourceIssue, analyze_backtest_attribution,
};
use onlyalpha_domain::{base::OnlyDomainModel, calendar::OnlyTradingCalendar};
use serde_json::json;

#[derive(Clone)]
struct Receipt(Option<AssetReturnArchiveReceipt>);

impl AssetReturnReceiptReader for Receipt {
    fn read_receipt(
        &self,
        _: &AssetReturnArchiveSelection,
    ) -> ReadResult<Option<AssetReturnArchiveReceipt>> {
        Ok(self.0.clone())
    }
}

#[derive(Clone, Default)]
struct Originals {
    closes: BTreeMap<String, RawAssetCloses>,
    actions: BTreeMap<String, RetainedCorporateAction>,
}

impl AssetReturnOriginalReader for Originals {
    fn read_closes(&self, reference: &str) -> ReadResult<Option<RawAssetCloses>> {
        Ok(self.closes.get(reference).cloned())
    }

    fn read_action(&self, reference: &str) -> ReadResult<Option<RetainedCorporateAction>> {
        Ok(self.actions.get(reference).cloned())
    }
}

fn time(unix_nanos: i128) -> RecordedSourceMoment {
    RecordedSourceMoment {
        unix_nanos,
        phase: None,
    }
}

fn witnessed(unix_nanos: i128, anchor: &str, order: Ordering) -> RecordedSourceMoment {
    RecordedSourceMoment {
        unix_nanos,
        phase: Some(RecordedSourcePhase {
            cut_identity: anchor.into(),
            order,
            source_ref: "controlled-original-phase".into(),
        }),
    }
}

fn number(value: &str) -> OnlyDecimal {
    value.parse().unwrap()
}

fn with_window(
    equal_cutoff: Option<Ordering>,
    test: impl FnOnce(&Csi300Window, &onlyalpha_runtime::trading::backtest::VerifiedBacktestAttribution),
) {
    let (completed, shanghai, _, inputs) = run_with_closes("8", "99.00");
    let run = completed.attribution_window().unwrap();
    let mut shenzhen = shanghai.to_record();
    shenzhen["venue_id"]["value"] = json!("XSHE");
    shenzhen["calendar_id"]["value"] = json!("controlled-shenzhen-calendar");
    let shenzhen = OnlyTradingCalendar::from_record(&shenzhen).unwrap();
    let closing_nanos = run.end().time_nanos();
    let limit = SourceCutoff {
        identity: "owner-confirmed-report-cutoff".into(),
        unix_nanos: if equal_cutoff.is_some() {
            closing_nanos
        } else {
            closing_nanos + 40
        },
        closing: equal_cutoff.map(|order| PhaseProof {
            boundary: run.end().identity().into(),
            order,
            source_ref: "controlled-report-close-relation".into(),
        }),
    };
    let window =
        Csi300Window::new(run, [&inputs[0], &inputs[1]], &shanghai, &shenzhen, limit).unwrap();
    test(&window, run);
}

fn row(
    window: &Csi300Window,
    instrument: &OnlyInstrumentId,
    closes: [OnlyDecimal; 2],
    action: OrdinaryAction,
    originals: &mut Originals,
) -> AssetReturnRowReceipt {
    let period = &window.context().period;
    let t1 = period.end.key.unix_nanos;
    let prices = RawAssetCloses {
        instrument: instrument.clone(),
        dates: window.dates(),
        close_nanos: [period.start.key.unix_nanos, t1],
        currency: "CNY".into(),
        original_sha256: "a".repeat(64),
        closes,
    };
    let action = RetainedCorporateAction {
        instrument: instrument.clone(),
        dates: window.dates(),
        currency: "CNY".into(),
        original_sha256: "b".repeat(64),
        coverage_ref: "issuer-exchange-complete-period".into(),
        action,
    };
    let close_ref = format!("{instrument}-controlled-closes");
    let close_receipt = ComponentReceipt {
        reference: close_ref.clone(),
        content_sha256: prices.content_sha256(),
        published_at: time(t1 + 1),
        acquired_at: Some(time(t1 + 2)),
    };
    let action_ref = format!("{instrument}-controlled-issuer-action");
    let action_receipt = ComponentReceipt {
        reference: action_ref.clone(),
        content_sha256: action.content_sha256(),
        published_at: time(t1 - 4),
        acquired_at: Some(time(t1 - 2)),
    };
    originals.closes.insert(close_ref, prices);
    originals.actions.insert(action_ref, action);
    AssetReturnRowReceipt {
        instrument: instrument.clone(),
        closes: Some(close_receipt),
        action: Some(action_receipt),
        known_at: time(t1 + 3),
        acquired_at: Some(time(t1 + 4)),
    }
}

fn ordinary_cash(window: &Csi300Window, effective: Option<RecordedSourceMoment>) -> OrdinaryAction {
    let [record_date, ex_date] = window.dates();
    OrdinaryAction::CashDistribution {
        gross_per_original_share: number("10"),
        reference_price: number("90"),
        effective: effective
            .unwrap_or_else(|| time(window.context().period.end.key.unix_nanos - 100)),
        ex_date,
        record_date,
        payment_date: ex_date,
        rule_ref: "owner-verified-ordinary-cash-reference-rule".into(),
    }
}

fn fixture(window: &Csi300Window) -> (AssetReturnArchiveSelection, Receipt, Originals) {
    let held = window.instrument();
    let other: OnlyInstrumentId = "000001.XSHE".parse().unwrap();
    let unsupported: OnlyInstrumentId = "000002.XSHE".parse().unwrap();
    let unretained: OnlyInstrumentId = "000003.XSHE".parse().unwrap();
    let selection = AssetReturnArchiveSelection {
        source_id: "authorized-controlled-total-return-source".into(),
        capture: "controlled-original-capture".into(),
        revision: "1".into(),
        instruments: [
            held.clone(),
            other.clone(),
            unsupported.clone(),
            unretained.clone(),
        ]
        .into(),
    };
    let mut originals = Originals::default();
    let rows = vec![
        row(
            window,
            held,
            [number("100"), number("99")],
            ordinary_cash(window, None),
            &mut originals,
        ),
        row(
            window,
            &other,
            [number("100"), number("102")],
            OrdinaryAction::NoActions,
            &mut originals,
        ),
        row(
            window,
            &unsupported,
            [number("100"), number("100")],
            OrdinaryAction::Unsupported {
                reason: "differential-cash-distribution".into(),
            },
            &mut originals,
        ),
        AssetReturnRowReceipt {
            action: None,
            ..row(
                window,
                &unretained,
                [number("100"), number("100")],
                OrdinaryAction::NoActions,
                &mut originals,
            )
        },
    ];
    let receipt = Receipt(Some(AssetReturnArchiveReceipt {
        selection: selection.clone(),
        dates: window.dates(),
        calendar_fingerprints: window.calendar_fingerprints().clone(),
        original_ref: "independent-original-asset-return-confirmation".into(),
        rows,
    }));
    (selection, receipt, originals)
}

fn report_request(window: &Csi300Window, pin: Option<SourcePin>) -> BacktestAttributionRequest {
    BacktestAttributionRequest {
        cutoff: window.cutoff().clone(),
        sources: BacktestAttributionSources {
            asset_returns: pin,
            ..Default::default()
        },
        strategy_requires_formal_reconciliation: false,
    }
}

#[test]
fn computes_ordinary_cash_reinvestment_and_no_actions_without_price_only_fallback() {
    with_window(None, |window, _| {
        let (selection, receipt, originals) = fixture(window);
        let reader =
            AssetReturnArchiveReader::new(window, selection, &receipt, &originals).unwrap();
        let pin = reader.pin().unwrap().unwrap();
        let snapshot = reader.read(&pin, window.context()).unwrap().unwrap();
        let SourceFacts::AssetReturns(rows) = snapshot.facts else {
            panic!("unexpected facts")
        };
        let returns = rows
            .into_iter()
            .map(|row| (row.instrument.to_string(), row.value))
            .collect::<BTreeMap<_, _>>();
        assert_eq!(
            returns,
            BTreeMap::from([
                (window.instrument().to_string(), number("0.1")),
                ("000001.XSHE".into(), number("0.02")),
            ])
        );
        let diagnostics = reader.diagnostics().unwrap().unwrap();
        assert_eq!(diagnostics.pin, pin);
        let gaps = diagnostics.gaps;
        assert!(matches!(gaps["000002.XSHE"],
            AssetReturnGap::UnsupportedAction { ref reason, .. } if reason == "differential-cash-distribution"));
        assert_eq!(gaps["000003.XSHE"], AssetReturnGap::MissingActionCoverage);
    });
}

#[test]
fn requires_fixed_independent_receipt_and_exact_original_payload_for_old_pin() {
    with_window(None, |window, _| {
        let (selection, receipt, originals) = fixture(window);
        let open = |receipt, originals| {
            AssetReturnArchiveReader::new(window, selection.clone(), receipt, originals).unwrap()
        };
        let reader = open(&receipt, &originals);
        let original_pin = reader.pin().unwrap().unwrap();
        let original = reader.read(&original_pin, window.context()).unwrap();

        let mut reordered = receipt.clone();
        reordered.0.as_mut().unwrap().rows.reverse();
        let cold = open(&reordered, &originals);
        assert_eq!(
            cold.read(&original_pin, window.context()).unwrap(),
            original
        );

        let mut replacement = receipt.clone();
        replacement.0.as_mut().unwrap().rows.clear();
        assert_eq!(
            open(&replacement, &originals).read(&original_pin, window.context()),
            Err(SourceReadError::Mismatch)
        );
        assert_eq!(
            open(&Receipt(None), &originals).read(&original_pin, window.context()),
            Ok(None)
        );

        let reference = &receipt.0.as_ref().unwrap().rows[0]
            .closes
            .as_ref()
            .unwrap()
            .reference;
        let mut changed = originals.clone();
        changed.closes.get_mut(reference).unwrap().closes[1] = number("98");
        assert_eq!(
            open(&receipt, &changed).read(&original_pin, window.context()),
            Err(SourceReadError::Mismatch)
        );
        let mut unavailable = originals.clone();
        unavailable.closes.remove(reference);
        assert_eq!(
            open(&receipt, &unavailable).read(&original_pin, window.context()),
            Err(SourceReadError::Unreadable)
        );
    });
}

#[test]
fn independently_proved_original_mismatches_take_priority_over_unreadable_parts_and_rows() {
    with_window(None, |window, _| {
        for (unreadable_row, unreadable_price, mismatch_row) in
            [(0, true, 0), (0, false, 0), (1, true, 0)]
        {
            let (selection, receipt, mut originals) = fixture(window);
            let rows = &receipt.0.as_ref().unwrap().rows;
            let unavailable = &rows[unreadable_row];
            let mismatched = &rows[mismatch_row];
            let (action_ref, close_ref) = (
                &mismatched.action.as_ref().unwrap().reference,
                &mismatched.closes.as_ref().unwrap().reference,
            );
            if unreadable_price {
                originals
                    .closes
                    .remove(&unavailable.closes.as_ref().unwrap().reference);
                originals.actions.get_mut(action_ref).unwrap().currency = "USD".into();
            } else {
                originals
                    .actions
                    .remove(&unavailable.action.as_ref().unwrap().reference);
                originals.closes.get_mut(close_ref).unwrap().currency = "USD".into();
            }
            let reader =
                AssetReturnArchiveReader::new(window, selection, &receipt, &originals).unwrap();
            assert_eq!(reader.pin(), Err(SourceReadError::Mismatch));
        }
    });
}

#[test]
fn unsupported_diagnostic_requires_visible_row_and_original_action() {
    with_window(None, |window, _| {
        let limit = window.cutoff();
        for (case, expected) in [
            ("row-late", Some(SourceIssue::OutsideCutoff)),
            (
                "row-late-with-unobserved-close",
                Some(SourceIssue::OutsideCutoff),
            ),
            ("action-and-row-late", Some(SourceIssue::OutsideCutoff)),
            ("action-unobserved", Some(SourceIssue::MissingAcquisition)),
            (
                "known-close-unobserved",
                Some(SourceIssue::MissingAcquisition),
            ),
            ("no-close-receipt", None),
            ("row-unobserved", Some(SourceIssue::MissingAcquisition)),
            (
                "unordered-action-at-limit",
                Some(SourceIssue::UnprovedPhase),
            ),
            ("proved-action-at-limit", None),
        ] {
            let (selection, mut receipt, originals) = fixture(window);
            let row = &mut receipt.0.as_mut().unwrap().rows[2];
            let action = row.action.as_mut().unwrap();
            match case {
                "row-late" => row.acquired_at = Some(time(limit.unix_nanos + 1)),
                "row-late-with-unobserved-close" => {
                    row.acquired_at = Some(time(limit.unix_nanos + 1));
                    row.closes.as_mut().unwrap().acquired_at = None;
                }
                "action-and-row-late" => {
                    action.published_at = time(limit.unix_nanos + 1);
                    action.acquired_at = Some(time(limit.unix_nanos + 2));
                    row.known_at = time(limit.unix_nanos + 2);
                    row.acquired_at = Some(time(limit.unix_nanos + 3));
                }
                "action-unobserved" => action.acquired_at = None,
                "known-close-unobserved" => row.closes.as_mut().unwrap().acquired_at = None,
                "no-close-receipt" => row.closes = None,
                "row-unobserved" => row.acquired_at = None,
                "unordered-action-at-limit" | "proved-action-at-limit" => {
                    let proved_limit =
                        witnessed(limit.unix_nanos, &limit.identity, Ordering::Equal);
                    row.acquired_at = Some(proved_limit.clone());
                    action.acquired_at = Some(if case == "proved-action-at-limit" {
                        proved_limit
                    } else {
                        time(limit.unix_nanos)
                    });
                }
                _ => unreachable!(),
            }
            let reader =
                AssetReturnArchiveReader::new(window, selection, &receipt, &originals).unwrap();
            let diagnostics = reader.diagnostics().unwrap().unwrap();
            let gap = &diagnostics.gaps["000002.XSHE"];
            if let Some(reason) = expected {
                assert_eq!(gap, &AssetReturnGap::Timing(reason), "{case}");
            } else {
                assert!(matches!(
                    gap,
                    AssetReturnGap::UnsupportedAction { reference, reason }
                        if reference == "000002.XSHE-controlled-issuer-action"
                            && reason == "differential-cash-distribution"
                ));
            }
        }
    });
}

#[test]
fn unpublished_effective_phase_problem_is_hidden_by_report_cutoff() {
    with_window(None, |window, _| {
        let (selection, mut receipt, mut originals) = fixture(window);
        let row = &mut receipt.0.as_mut().unwrap().rows[0];
        row.acquired_at = Some(time(window.cutoff().unix_nanos + 1));
        let action = row.action.as_mut().unwrap();
        let original = originals.actions.get_mut(&action.reference).unwrap();
        original.action = ordinary_cash(
            window,
            Some(time(window.context().period.end.key.unix_nanos)),
        );
        action.content_sha256 = original.content_sha256();
        let reader =
            AssetReturnArchiveReader::new(window, selection, &receipt, &originals).unwrap();
        let diagnostics = reader.diagnostics().unwrap().unwrap();
        assert_eq!(
            diagnostics.gaps[&window.instrument().to_string()],
            AssetReturnGap::Timing(SourceIssue::OutsideCutoff)
        );
    });
}

#[test]
fn missing_acquisition_for_a_known_close_precedes_an_effective_phase_diagnostic() {
    with_window(None, |window, run| {
        let closing = &window.context().period.end;
        let t1 = closing.key.unix_nanos;
        for has_close_acquisition in [false, true] {
            for effective_proven in [false, true] {
                let (selection, mut receipt, mut originals) = fixture(window);
                let row = &mut receipt.0.as_mut().unwrap().rows[0];
                if !has_close_acquisition {
                    row.closes.as_mut().unwrap().acquired_at = None;
                }
                let effective = if effective_proven {
                    witnessed(t1, &closing.identity, Ordering::Equal)
                } else {
                    time(t1)
                };
                let action = row.action.as_mut().unwrap();
                let original = originals.actions.get_mut(&action.reference).unwrap();
                original.action = ordinary_cash(window, Some(effective));
                action.content_sha256 = original.content_sha256();
                let reader =
                    AssetReturnArchiveReader::new(window, selection, &receipt, &originals).unwrap();
                let diagnostics = reader.diagnostics().unwrap().unwrap();
                if !effective_proven {
                    let expected = if has_close_acquisition {
                        AssetReturnGap::UnprovedEffectivePhase
                    } else {
                        AssetReturnGap::Timing(SourceIssue::MissingAcquisition)
                    };
                    assert_eq!(diagnostics.gaps[&window.instrument().to_string()], expected);
                    continue;
                }
                assert!(
                    !diagnostics
                        .gaps
                        .contains_key(&window.instrument().to_string())
                );
                let request = report_request(window, Some(diagnostics.pin));
                let report = analyze_backtest_attribution(run, &request, &reader).unwrap();
                let source = &report.sources[&SourceKind::AssetReturns];
                if has_close_acquisition {
                    assert!(matches!(source, AttributionSourceEvidence::Consumed(_)));
                } else {
                    assert!(matches!(
                        source,
                        AttributionSourceEvidence::Omitted { rows, .. }
                            if rows[0].reason == SourceIssue::MissingAcquisition
                    ));
                }
            }
        }
    });
}

#[test]
fn proved_late_completion_takes_priority_over_missing_close_acquisition() {
    with_window(None, |window, run| {
        let closing = &window.context().period.end;
        let t1 = closing.key.unix_nanos;
        let cutoff = window.cutoff().unix_nanos;
        for (row_acquired_at, expected) in [
            (cutoff - 1, SourceIssue::MissingAcquisition),
            (cutoff + 1, SourceIssue::OutsideCutoff),
        ] {
            for effective_proven in [false, true] {
                let (selection, mut receipt, mut originals) = fixture(window);
                let row = &mut receipt.0.as_mut().unwrap().rows[0];
                row.closes.as_mut().unwrap().acquired_at = None;
                assert!(row.known_at.unix_nanos < cutoff);
                row.acquired_at = Some(time(row_acquired_at));
                let effective = if effective_proven {
                    witnessed(t1, &closing.identity, Ordering::Equal)
                } else {
                    time(t1)
                };
                let action = row.action.as_mut().unwrap();
                let original = originals.actions.get_mut(&action.reference).unwrap();
                original.action = ordinary_cash(window, Some(effective));
                action.content_sha256 = original.content_sha256();
                let reader =
                    AssetReturnArchiveReader::new(window, selection, &receipt, &originals).unwrap();
                let diagnostics = reader.diagnostics().unwrap().unwrap();
                if !effective_proven {
                    assert_eq!(
                        diagnostics.gaps[&window.instrument().to_string()],
                        AssetReturnGap::Timing(expected)
                    );
                }
                let request = report_request(window, Some(diagnostics.pin));
                let report = analyze_backtest_attribution(run, &request, &reader).unwrap();
                assert_eq!(
                    report.absolute_holdings.report.portfolio.assets[0].contribution,
                    Metric::Unavailable(UnavailableReason::MissingAttributionReturn)
                );
                let source = &report.sources[&SourceKind::AssetReturns];
                if effective_proven {
                    assert!(matches!(
                        source,
                        AttributionSourceEvidence::Omitted { rows, .. }
                            if rows.len() == 1 && rows[0].reason == expected
                    ));
                }
            }
        }
    });
}

#[test]
fn rejects_wrong_raw_economic_close_issuer_dates_reference_price_and_duplicate_receipt() {
    with_window(None, |window, _| {
        let (selection, receipt, originals) = fixture(window);
        let get_pin = |receipt: &Receipt, originals: &Originals| {
            AssetReturnArchiveReader::new(window, selection.clone(), receipt, originals)
                .unwrap()
                .pin()
        };
        for case in [
            "incorrect-held-price",
            "wrong-date",
            "wrong-reference",
            "wrong-effective",
        ] {
            let mut receipt = receipt.clone();
            let mut originals = originals.clone();
            let row = &mut receipt.0.as_mut().unwrap().rows[0];
            let close_receipt = row.closes.as_mut().unwrap();
            let action_receipt = row.action.as_mut().unwrap();
            let raw = originals.closes.get_mut(&close_receipt.reference).unwrap();
            let action = originals
                .actions
                .get_mut(&action_receipt.reference)
                .unwrap();
            let OrdinaryAction::CashDistribution {
                reference_price,
                effective,
                ..
            } = &mut action.action
            else {
                panic!("expected controlled dividend")
            };
            match case {
                "incorrect-held-price" => raw.closes[1] = number("98"),
                "wrong-date" => raw.dates.swap(0, 1),
                "wrong-reference" => *reference_price = number("89"),
                "wrong-effective" => {
                    effective.unix_nanos = window.context().period.start.key.unix_nanos
                }
                _ => unreachable!(),
            }
            close_receipt.content_sha256 = raw.content_sha256();
            action_receipt.content_sha256 = action.content_sha256();
            assert_eq!(
                get_pin(&receipt, &originals),
                Err(SourceReadError::Mismatch),
                "{case}"
            );
        }
        let mut duplicate = receipt;
        let rows = &mut duplicate.0.as_mut().unwrap().rows;
        rows[1] = rows[0].clone();
        assert_eq!(
            get_pin(&duplicate, &originals),
            Err(SourceReadError::Mismatch)
        );
    });
}

#[test]
fn treats_coincident_ex_date_phase_without_a_witness_as_missing() {
    with_window(Some(Ordering::Equal), |window, _| {
        let t1 = window.context().period.end.key.unix_nanos;
        let closing = &window.context().period.end.identity;
        for (phase, result) in [
            (None, Ok(Some(AssetReturnGap::UnprovedEffectivePhase))),
            (Some((closing.as_str(), Ordering::Equal)), Ok(None)),
            (
                Some((window.cutoff().identity.as_str(), Ordering::Equal)),
                Ok(None),
            ),
            (
                Some((closing.as_str(), Ordering::Greater)),
                Err(SourceReadError::Mismatch),
            ),
        ] {
            let (selection, mut receipt, mut originals) = fixture(window);
            let effective =
                phase.map_or_else(|| time(t1), |(anchor, order)| witnessed(t1, anchor, order));
            let row = &mut receipt.0.as_mut().unwrap().rows[0];
            let at_close = witnessed(t1, closing, Ordering::Equal);
            row.known_at = at_close.clone();
            row.acquired_at = Some(at_close.clone());
            let close_receipt = row.closes.as_mut().unwrap();
            close_receipt.published_at = at_close.clone();
            close_receipt.acquired_at = Some(at_close);
            let action_receipt = row.action.as_mut().unwrap();
            let source = originals
                .actions
                .get_mut(&action_receipt.reference)
                .unwrap();
            source.action = ordinary_cash(window, Some(effective));
            action_receipt.content_sha256 = source.content_sha256();
            let reader =
                AssetReturnArchiveReader::new(window, selection, &receipt, &originals).unwrap();
            assert_eq!(
                reader.diagnostics().map(|all| all
                    .unwrap()
                    .gaps
                    .get(&window.instrument().to_string())
                    .cloned()),
                result
            );
        }
    });
}

#[test]
fn public_reader_retains_missing_acquisition_unproved_phase_and_outside_cutoff() {
    for reason in [
        SourceIssue::MissingAcquisition,
        SourceIssue::UnprovedPhase,
        SourceIssue::OutsideCutoff,
    ] {
        let coincident = (reason == SourceIssue::UnprovedPhase).then_some(Ordering::Equal);
        with_window(coincident, |window, run| {
            let (selection, mut receipt, originals) = fixture(window);
            let row = &mut receipt.0.as_mut().unwrap().rows[0];
            match reason {
                SourceIssue::MissingAcquisition => row.action.as_mut().unwrap().acquired_at = None,
                SourceIssue::OutsideCutoff => {
                    row.acquired_at = Some(time(window.cutoff().unix_nanos + 1))
                }
                SourceIssue::UnprovedPhase => {
                    let t1 = window.context().period.end.key.unix_nanos;
                    row.closes.as_mut().unwrap().published_at = time(t1);
                    row.closes.as_mut().unwrap().acquired_at = Some(time(t1));
                    row.known_at = time(t1);
                    row.acquired_at = Some(time(t1));
                }
                _ => unreachable!(),
            }
            let reader =
                AssetReturnArchiveReader::new(window, selection, &receipt, &originals).unwrap();
            let report = analyze_backtest_attribution(
                run,
                &report_request(window, reader.pin().unwrap()),
                &reader,
            )
            .unwrap();
            assert!(
                matches!(
                    &report.sources[&SourceKind::AssetReturns],
                    AttributionSourceEvidence::Omitted { rows, .. } if rows[0].reason == reason
                ),
                "{:?}",
                report.sources[&SourceKind::AssetReturns]
            );
        });
    }
}

#[test]
fn crosses_distinct_cut_anchors_when_validating_component_arrival() {
    with_window(Some(Ordering::Greater), |window, _| {
        let (selection, mut receipt, originals) = fixture(window);
        let closing = &window.context().period.end;
        let t1 = closing.key.unix_nanos;
        let row = &mut receipt.0.as_mut().unwrap().rows[0];
        row.known_at = witnessed(t1, &closing.identity, Ordering::Equal);
        row.acquired_at = Some(witnessed(t1, &closing.identity, Ordering::Equal));
        let close = row.closes.as_mut().unwrap();
        close.published_at = row.known_at.clone();
        close.acquired_at = Some(witnessed(t1, &window.cutoff().identity, Ordering::Equal));
        assert_eq!(
            AssetReturnArchiveReader::new(window, selection, &receipt, &originals)
                .unwrap()
                .pin(),
            Err(SourceReadError::Mismatch)
        );
    });
}

#[test]
fn exact_domain_calculation_handles_nonterminating_division_and_rejects_unusable_prices() {
    assert_eq!(
        simple_change(&number("4"), &number("3")),
        Ok(number("0.3333333333333333333333333333"))
    );
    assert_eq!(simple_change(&number("5"), &number("5")), Ok(number("0")));
    for invalid in ["0", "-1", "1e300"] {
        assert_eq!(
            simple_change(&number("1"), &number(invalid)),
            Err(SourceReadError::Mismatch)
        );
    }
}
