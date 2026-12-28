use crate::{
    asset_return_archive::{
        AssetReturnArchiveReader, AssetReturnArchiveReceipt, AssetReturnArchiveSelection,
        AssetReturnOriginalReader, AssetReturnReceiptReader, AssetReturnRowReceipt,
        ComponentReceipt, OrdinaryAction, RawAssetCloses, RetainedCorporateAction,
    },
    attribution_test_replay::{run_with_closes, shenzhen_calendar},
    attribution_window::{Csi300Window, RecordedSourceMoment, RecordedSourcePhase, archive_sha256},
    benchmark_weights::{
        BenchmarkWeightCoverage, BenchmarkWeightOriginal, BenchmarkWeightOriginalReader,
        BenchmarkWeightReader, BenchmarkWeightReceipt, BenchmarkWeightReceiptReader,
        BenchmarkWeightRule, BenchmarkWeightSelection, Csi300TushareSymbol, Csi300WeightQuery,
        OfficialWeightPrecision, WeightObservation, WeightPrecisionConvention,
    },
    industry_attribution::snapshot_pin,
};
use onlyalpha_analytics::{Metric, UnavailableReason};
use onlyalpha_backtest_analysis::*;
use onlyalpha_domain::{
    base::OnlyDomainModel, calendar::OnlyTradingCalendar, identifiers::OnlyInstrumentId,
    numeric::OnlyDecimal,
};
use onlyalpha_runtime::trading::backtest::{
    VerifiedBacktestAttribution, VerifiedBacktestAttributionCut,
};
use serde_json::json;
use std::{cmp::Ordering, collections::BTreeMap};

struct Confirmations {
    weights: BenchmarkWeightReceipt,
    returns: AssetReturnArchiveReceipt,
    index: PublishedIndexReceipt,
}

struct Originals {
    weights: BenchmarkWeightOriginal,
    prices: BTreeMap<String, RawAssetCloses>,
    actions: BTreeMap<String, RetainedCorporateAction>,
    index: BTreeMap<String, PublishedIndexOriginal>,
}

impl BenchmarkWeightReceiptReader for Confirmations {
    fn read_receipt(
        &self,
        selection: &BenchmarkWeightSelection,
    ) -> Result<Option<BenchmarkWeightReceipt>, SourceReadError> {
        Ok((&self.weights.selection == selection).then(|| self.weights.clone()))
    }
}

impl BenchmarkWeightOriginalReader for Originals {
    fn read_original(&self, key: &str) -> Result<Option<BenchmarkWeightOriginal>, SourceReadError> {
        Ok((self.weights.reference == key).then(|| self.weights.clone()))
    }
}

impl AssetReturnReceiptReader for Confirmations {
    fn read_receipt(
        &self,
        selection: &AssetReturnArchiveSelection,
    ) -> Result<Option<AssetReturnArchiveReceipt>, SourceReadError> {
        Ok((&self.returns.selection == selection).then(|| self.returns.clone()))
    }
}

impl AssetReturnOriginalReader for Originals {
    fn read_closes(&self, key: &str) -> Result<Option<RawAssetCloses>, SourceReadError> {
        Ok(self.prices.get(key).cloned())
    }

    fn read_action(&self, key: &str) -> Result<Option<RetainedCorporateAction>, SourceReadError> {
        Ok(self.actions.get(key).cloned())
    }
}

impl PublishedIndexReceiptReader for Confirmations {
    fn read_receipt(
        &self,
        selection: &PublishedIndexSelection,
    ) -> Result<Option<PublishedIndexReceipt>, SourceReadError> {
        Ok((&self.index.selection == selection).then(|| self.index.clone()))
    }
}

impl PublishedIndexOriginalReader for Originals {
    fn read_original(&self, key: &str) -> Result<Option<PublishedIndexOriginal>, SourceReadError> {
        Ok(self.index.get(key).cloned())
    }
}

struct ControlledReader([SourceSnapshot; 2]);

struct Reports<'a> {
    weights: &'a dyn AttributionSourceReader,
    returns: &'a dyn AttributionSourceReader,
}

impl AttributionSourceReader for Reports<'_> {
    fn read(
        &self,
        pin: &SourcePin,
        context: &SourceContext,
    ) -> Result<Option<SourceSnapshot>, SourceReadError> {
        if pin.kind == SourceKind::Benchmark {
            self.weights.read(pin, context)
        } else {
            self.returns.read(pin, context)
        }
    }
}

impl AttributionSourceReader for ControlledReader {
    fn read(
        &self,
        pin: &SourcePin,
        context: &SourceContext,
    ) -> Result<Option<SourceSnapshot>, SourceReadError> {
        let row = self.0.iter().find(|row| row.binding.kind == pin.kind);
        if row.is_some_and(|row| &row.binding.context != context || &snapshot_pin(row) != pin) {
            return Err(SourceReadError::Mismatch);
        }
        Ok(row.cloned())
    }
}

fn observed(unix_nanos: i128) -> RecordedSourceMoment {
    RecordedSourceMoment {
        unix_nanos,
        phase: None,
    }
}

fn moment(unix_nanos: i128) -> SourceMoment {
    SourceMoment {
        unix_nanos,
        opening: None,
        closing: None,
        cutoff: None,
    }
}

fn cutoff(run: &VerifiedBacktestAttribution) -> SourceCutoff {
    SourceCutoff {
        unix_nanos: run.end().time_nanos() + 100,
        identity: "f2-controlled-report-cutoff".into(),
        closing: None,
    }
}

fn instruments() -> Vec<OnlyInstrumentId> {
    (0..300)
        .map(|index| {
            if index < 150 {
                format!("{:06}.XSHG", 600_000 + index)
            } else {
                format!("{:06}.XSHE", index - 149)
            }
            .parse()
            .unwrap()
        })
        .collect()
}

fn in_group_a(index: usize) -> bool {
    index % 5 < 3
}

fn setup_weights(
    window: &Csi300Window,
    roster: &[OnlyInstrumentId],
) -> (BenchmarkWeightReceipt, BenchmarkWeightOriginal) {
    let opening = &window.context().period.start;
    let t0 = opening.key.unix_nanos;
    let selection = BenchmarkWeightSelection {
        source_id: "controlled-tushare-benchmark".into(),
        capture: "benchmark-capture".into(),
        revision: "immutable-weights-1".into(),
        query: Csi300WeightQuery {
            symbol: Csi300TushareSymbol::Shanghai,
            trade_date: window.dates()[0],
        },
    };
    let request = selection.query.request_record();
    let date = window.dates()[0].to_string().replace('-', "");
    let rows: Vec<_> = roster
        .iter()
        .enumerate()
        .map(|(index, instrument)| {
            let venue = if instrument.venue().value() == "XSHG" {
                "SH"
            } else {
                "SZ"
            };
            let symbol = format!("{}.{venue}", instrument.symbol().value());
            let weight = if index < 100 { json!(0.2) } else { json!(0.4) };
            json!(["000300.SH", symbol, date, weight])
        })
        .collect();
    let original = BenchmarkWeightOriginal {
        reference: "controlled-weight-original".into(),
        request: request.clone(),
        raw: onlyalpha_json::compact_bytes(&json!({
            "code": 0, "data": { "fields": ["index_code","con_code","trade_date","weight"], "items": rows }
        })),
    };
    let receipt = BenchmarkWeightReceipt {
        selection,
        index_id: "000300".into(),
        edition: "controlled-csi300-edition".into(),
        calendar_fingerprints: window.calendar_fingerprints().clone(),
        original_ref: "independent-weight-delivery-confirmation".into(),
        response_ref: original.reference.clone(),
        request,
        raw_sha256: archive_sha256(&original.raw),
        valued_at: RecordedSourceMoment {
            unix_nanos: t0,
            phase: Some(RecordedSourcePhase {
                cut_identity: opening.identity.clone(),
                order: Ordering::Equal,
                source_ref: "publisher-exact-opening-valuation".into(),
            }),
        },
        rule: BenchmarkWeightRule {
            source_ref: "controlled-benchmark-methodology".into(),
            effective_at: observed(t0 - 100),
            effective_until: None,
        },
        published_at: WeightObservation::Exact(observed(t0 - 30)),
        received_at: Some(WeightObservation::Exact(observed(t0 - 20))),
        complete_at: Some(WeightObservation::Exact(observed(t0 - 10))),
        coverage: Some(BenchmarkWeightCoverage {
            source_ref: "independent-full-300-members".into(),
            members: roster.to_vec(),
        }),
        precision: Some(OfficialWeightPrecision {
            convention: WeightPrecisionConvention::Exact,
            decimal_places: 1,
            source_ref: "issuer-exact-percentage-points".into(),
        }),
        zero_cash_ref: Some("issuer-confirmed-equity-only".into()),
    };
    (receipt, original)
}

fn setup_asset_returns(
    window: &Csi300Window,
    roster: &[OnlyInstrumentId],
    originals: &mut Originals,
) -> AssetReturnArchiveReceipt {
    let period = &window.context().period;
    let times = [period.start.key.unix_nanos, period.end.key.unix_nanos];
    let t1 = times[1];
    let evidence = |reference, content_sha256| ComponentReceipt {
        reference,
        content_sha256,
        published_at: observed(t1 + 1),
        acquired_at: Some(observed(t1 + 2)),
    };
    let rows = roster
        .iter()
        .enumerate()
        .map(|(index, instrument)| {
            let price_ref = format!("raw-close-{}", instrument);
            let action_ref = format!("event-record-{}", instrument);
            let in_a = in_group_a(index);
            let price = RawAssetCloses {
                instrument: instrument.clone(),
                dates: window.dates(),
                close_nanos: times,
                closes: [
                    "100".parse().unwrap(),
                    if in_a { "99" } else { "102" }.parse().unwrap(),
                ],
                currency: "CNY".into(),
                original_sha256: archive_sha256(price_ref.as_bytes()),
            };
            let action = RetainedCorporateAction {
                instrument: instrument.clone(),
                dates: window.dates(),
                currency: "CNY".into(),
                original_sha256: archive_sha256(action_ref.as_bytes()),
                coverage_ref: format!("controlled-entire-action-history-{instrument}"),
                action: if in_a {
                    OrdinaryAction::CashDistribution {
                        gross_per_original_share: "10".parse().unwrap(),
                        reference_price: "90".parse().unwrap(),
                        effective: observed(t1 - 19_800_000_000_000),
                        ex_date: window.dates()[1],
                        record_date: window.dates()[0],
                        payment_date: window.dates()[1],
                        rule_ref: "controlled-ex-date-cash-reinvestment".into(),
                    }
                } else {
                    OrdinaryAction::NoActions
                },
            };
            let row = AssetReturnRowReceipt {
                instrument: instrument.clone(),
                closes: Some(evidence(price_ref.clone(), price.content_sha256())),
                action: Some(evidence(action_ref.clone(), action.content_sha256())),
                known_at: observed(t1 + 3),
                acquired_at: Some(observed(t1 + 5)),
            };
            originals.prices.insert(price_ref, price);
            originals.actions.insert(action_ref, action);
            row
        })
        .collect();
    AssetReturnArchiveReceipt {
        selection: AssetReturnArchiveSelection {
            source_id: "controlled-csi300-constituent-returns".into(),
            capture: "returns-capture".into(),
            revision: "immutable-returns-1".into(),
            instruments: roster.iter().cloned().collect(),
        },
        dates: window.dates(),
        calendar_fingerprints: window.calendar_fingerprints().clone(),
        original_ref: "independent-asset-return-delivery".into(),
        rows,
    }
}

fn setup_index(
    run: &VerifiedBacktestAttribution,
    window: &Csi300Window,
) -> (
    PublishedIndexReceipt,
    BTreeMap<String, PublishedIndexOriginal>,
) {
    let selection = PublishedIndexSelection {
        publisher: "controlled-csi".into(),
        series: "H00300".into(),
        revision: "immutable-index-1".into(),
        capture: "index-capture".into(),
        currency: run.currency().clone(),
        basis: PublishedIndexBasis::GrossDistributionsReinvested,
    };
    let mut originals = BTreeMap::new();
    let mut point = |reference: &str, cut: &VerifiedBacktestAttributionCut, level: &str| {
        let point = PublishedIndexPoint {
            selection: selection.clone(),
            close_unix_nanos: cut.time_nanos(),
            level: level.parse().unwrap(),
        };
        let bytes = format!("controlled original index {reference}: {level}").into_bytes();
        let receipt = PublishedIndexPointReceipt {
            original_ref: reference.into(),
            raw_sha256: archive_sha256(&bytes),
            point_sha256: point.content_sha256(),
            market_close_ref: format!("csi-market-close-{reference}"),
            runtime_market_identity: cut.market_identity().into(),
            published_at: moment(cut.time_nanos() + 1),
            acquired_at: Some(moment(cut.time_nanos() + 2)),
        };
        originals.insert(reference.into(), PublishedIndexOriginal { bytes, point });
        receipt
    };
    let start = point("first-index-point", run.start(), "94");
    let end = point("last-index-point", run.end(), "100.2");
    (
        PublishedIndexReceipt {
            selection,
            receipt_ref: "original-index-delivery".into(),
            coverage_ref: "index-pair-coverage".into(),
            methodology_ref: "controlled-gross-total-return-methodology".into(),
            calendar_fingerprints: window.calendar_fingerprints().clone(),
            start,
            end,
            complete_at: Some(moment(run.end().time_nanos() + 4)),
        },
        originals,
    )
}

fn exact(value: &str) -> Metric<OnlyDecimal> {
    Metric::Value(value.parse().unwrap())
}

fn other_sources(window: &Csi300Window, roster: &[OnlyInstrumentId]) -> ControlledReader {
    let period = &window.context().period;
    let t0 = period.start.key.unix_nanos;
    let t1 = period.end.key.unix_nanos;
    let snapshot = |kind, facts| SourceSnapshot {
        binding: SourceBinding {
            kind,
            source_id: "controlled-other-source".into(),
            revision: "r1".into(),
            snapshot: "controlled-independent-facts".into(),
            cutoff: window.cutoff().clone(),
            context: window.context().clone(),
        },
        facts,
    };
    let classifications = roster
        .iter()
        .enumerate()
        .map(|(index, instrument)| IndustryFact {
            instrument: instrument.clone(),
            industry: if in_group_a(index) { "A" } else { "B" }.into(),
            source_ref: format!("controlled-classification-{}", instrument),
            timing: OpeningTiming {
                effective_at: moment(t0 - 100),
                known_at: moment(t0 - 80),
                acquired_at: Some(moment(t0 - 60)),
                effective_until: None,
            },
        })
        .collect();
    ControlledReader([
        snapshot(
            SourceKind::CashReturn,
            SourceFacts::CashReturn(Box::new(CashReturnFact {
                source_ref: "controlled-cash-zero-return-over-the-window".into(),
                value: "0".parse().unwrap(),
                known_at: moment(t1 + 1),
                acquired_at: Some(moment(t1 + 2)),
            })),
        ),
        snapshot(
            SourceKind::Industry,
            SourceFacts::Industry(IndustrySnapshot {
                taxonomy: "controlled-industry-taxonomy".into(),
                version: "v1".into(),
                level: "L1".into(),
                classifications,
            }),
        ),
    ])
}

#[test]
fn verifies_both_market_closes_and_the_pinned_replay_bar() {
    let (completed, shanghai, _, inputs) = run_with_closes("8", "99.00");
    let run = completed.attribution_window().unwrap();
    let shenzhen = shenzhen_calendar(&shanghai);
    let inputs_ok = [&inputs[0], &inputs[1]];
    assert!(Csi300Window::new(run, inputs_ok, &shanghai, &shenzhen, cutoff(run)).is_ok());
    assert!(matches!(
        Csi300Window::new(
            run,
            [&inputs[0], &inputs[0]],
            &shanghai,
            &shenzhen,
            cutoff(run)
        ),
        Err(SourceIssue::Mismatch)
    ));
    let mut other = shenzhen.to_record();
    other["sessions"][0]["closes_at"] = json!("14:59:00");
    let early_close = OnlyTradingCalendar::from_record(&other).unwrap();
    assert!(matches!(
        Csi300Window::new(run, inputs_ok, &shanghai, &early_close, cutoff(run)),
        Err(SourceIssue::InapplicableAtOpening)
    ));
    other["sessions"][0]["closes_at"] = json!("15:00:00");
    other["holidays"] = json!(["2025-01-07"]);
    let holiday = OnlyTradingCalendar::from_record(&other).unwrap();
    assert!(matches!(
        Csi300Window::new(run, inputs_ok, &shanghai, &holiday, cutoff(run)),
        Err(SourceIssue::Missing)
    ));
}

#[test]
fn production_readers_project_one_frozen_csi300_window_and_keep_the_official_return_separate() {
    let (completed, shanghai, _, inputs) = run_with_closes("8", "99.00");
    let run = completed.attribution_window().unwrap();
    let shenzhen = shenzhen_calendar(&shanghai);
    let window = Csi300Window::new(
        run,
        [&inputs[0], &inputs[1]],
        &shanghai,
        &shenzhen,
        cutoff(run),
    )
    .unwrap();
    let roster = instruments();
    let (weights_receipt, weights_original) = setup_weights(&window, &roster);
    let (index_receipt, index_originals) = setup_index(run, &window);
    let mut originals = Originals {
        weights: weights_original,
        prices: BTreeMap::new(),
        actions: BTreeMap::new(),
        index: index_originals,
    };
    let mut confirmations = Confirmations {
        weights: weights_receipt,
        returns: setup_asset_returns(&window, &roster, &mut originals),
        index: index_receipt,
    };
    let other = other_sources(&window, &roster);
    let asset_returns = AssetReturnArchiveReader::new(
        &window,
        confirmations.returns.selection.clone(),
        &confirmations,
        &originals,
    )
    .unwrap()
    .with_other_sources(&other);
    let weights = BenchmarkWeightReader::new(
        &window,
        confirmations.weights.selection.clone(),
        &confirmations,
        &originals,
    )
    .unwrap();
    let readers = Reports {
        weights: &weights,
        returns: &asset_returns,
    };
    let request = BacktestAttributionRequest {
        cutoff: cutoff(run),
        sources: BacktestAttributionSources {
            asset_returns: asset_returns.pin().unwrap(),
            cash_return: Some(snapshot_pin(&other.0[0])),
            industry: Some(snapshot_pin(&other.0[1])),
            benchmark: weights.pin().unwrap(),
            ..Default::default()
        },
        strategy_requires_formal_reconciliation: false,
    };
    let report = analyze_backtest_attribution(run, &request, &readers).unwrap();
    let AttributionView::Available(relative) = &report.relative_holdings else {
        panic!(
            "the confirmed static benchmark should be available: {:?}",
            report.sources
        );
    };
    let benchmark = relative.report.benchmark.as_ref().unwrap();
    assert!(benchmark.weights_complete);
    assert_eq!(benchmark.assets.len(), 300);
    assert_eq!(benchmark.cash_weight, exact("0"));
    assert_eq!(benchmark.holdings_return, exact("0.068"));
    assert_eq!(relative.report.portfolio.holdings_return, exact("0.08"));
    assert_eq!(relative.report.actual.actual_return, exact("-0.008"));
    let Metric::Value(industry) = &relative.report.industry else {
        panic!("full synthetic classification should yield a complete direct industry comparison");
    };
    assert_eq!(industry.active_return, exact("0.012"));
    assert_eq!(
        analyze_backtest_attribution(run, &request, &readers).unwrap(),
        report
    );

    let published = compare_published_index(
        run,
        window.daily_closes(),
        window.cutoff(),
        &confirmations.index.selection,
        None,
        &confirmations,
        &originals,
    )
    .unwrap();
    let expected =
        onlyalpha_domain::numeric::only_divide(&"31".parse().unwrap(), &"470".parse().unwrap())
            .unwrap();
    assert_eq!(published.value, expected);
    assert_ne!(exact("0.068"), Metric::Value(published.value.clone()));
    let mut newer_calendar = shenzhen.to_record();
    newer_calendar["calendar_id"]["value"] = json!("different-shenzhen-calendar-freeze");
    let newer_calendar = OnlyTradingCalendar::from_record(&newer_calendar).unwrap();
    let different_window = Csi300Window::new(
        run,
        [&inputs[0], &inputs[1]],
        &shanghai,
        &newer_calendar,
        cutoff(run),
    )
    .unwrap();
    assert_eq!(
        compare_published_index(
            run,
            different_window.daily_closes(),
            different_window.cutoff(),
            &confirmations.index.selection,
            Some(&published.pin),
            &confirmations,
            &originals,
        )
        .unwrap_err()
        .reason,
        SourceIssue::Mismatch,
    );

    let mut without_weights = request.clone();
    without_weights.sources.benchmark = None;
    let only_absolute = analyze_backtest_attribution(run, &without_weights, &readers).unwrap();
    assert_eq!(
        only_absolute
            .absolute_holdings
            .report
            .portfolio
            .holdings_return,
        exact("0.08")
    );
    assert!(matches!(
        only_absolute.relative_holdings,
        AttributionView::SourceIssue(SourceIssue::Unselected)
    ));
    assert_eq!(
        compare_published_index(
            run,
            window.daily_closes(),
            window.cutoff(),
            &confirmations.index.selection,
            Some(&published.pin),
            &confirmations,
            &originals,
        )
        .unwrap()
        .pin,
        published.pin
    );

    let mut partial_industry = ControlledReader(other.0.clone());
    let SourceFacts::Industry(classification) = &mut partial_industry.0[1].facts else {
        unreachable!("controlled classifications");
    };
    classification.classifications.pop();
    let alternative_returns = AssetReturnArchiveReader::new(
        &window,
        confirmations.returns.selection.clone(),
        &confirmations,
        &originals,
    )
    .unwrap()
    .with_other_sources(&partial_industry);
    let readers = Reports {
        weights: &weights,
        returns: &alternative_returns,
    };
    let mut partial = request.clone();
    partial.sources.industry = Some(snapshot_pin(&partial_industry.0[1]));
    let partial = analyze_backtest_attribution(run, &partial, &readers).unwrap();
    let AttributionView::Available(relative) = &partial.relative_holdings else {
        panic!("partial industry coverage must keep the static benchmark available");
    };
    assert_eq!(
        relative.report.industry,
        Metric::Unavailable(UnavailableReason::MissingAttributionClassification)
    );
    assert_eq!(
        relative.report.benchmark.as_ref().unwrap().holdings_return,
        exact("0.068")
    );

    confirmations.returns.selection.revision = "immutable-returns-2".into();
    confirmations.returns.original_ref = "independent-updated-return-delivery".into();
    confirmations.weights.selection.revision = "immutable-weights-2".into();
    confirmations.weights.original_ref = "independent-updated-weight-delivery".into();
    let missing = confirmations
        .returns
        .rows
        .iter_mut()
        .find(|row| row.instrument == roster[103])
        .unwrap();
    missing.closes = None;
    let asset_returns = AssetReturnArchiveReader::new(
        &window,
        confirmations.returns.selection.clone(),
        &confirmations,
        &originals,
    )
    .unwrap()
    .with_other_sources(&other);
    let weights = BenchmarkWeightReader::new(
        &window,
        confirmations.weights.selection.clone(),
        &confirmations,
        &originals,
    )
    .unwrap();
    let readers = Reports {
        weights: &weights,
        returns: &asset_returns,
    };
    let mut partial = request.clone();
    partial.sources.asset_returns = asset_returns.pin().unwrap();
    partial.sources.benchmark = weights.pin().unwrap();
    assert!(partial.sources.benchmark.is_some());
    assert_ne!(partial.sources.benchmark, request.sources.benchmark);
    assert_eq!(
        compare_published_index(
            run,
            window.daily_closes(),
            window.cutoff(),
            &confirmations.index.selection,
            Some(&published.pin),
            &confirmations,
            &originals,
        )
        .unwrap()
        .pin,
        published.pin
    );
    let partial_report = analyze_backtest_attribution(run, &partial, &readers).unwrap();
    assert_eq!(
        partial_report
            .absolute_holdings
            .report
            .portfolio
            .holdings_return,
        exact("0.08")
    );
    let AttributionView::Available(relative) = &partial_report.relative_holdings else {
        panic!("asset return gaps must preserve the confirmed benchmark weights");
    };
    let benchmark = relative.report.benchmark.as_ref().unwrap();
    assert!(benchmark.weights_complete);
    assert!(matches!(benchmark.holdings_return, Metric::Unavailable(_)));
}
