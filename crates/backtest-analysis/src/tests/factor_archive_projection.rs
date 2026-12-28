use super::*;
use onlyalpha_analytics::{AttributionFactorReturnUnit, AttributionPosition, UnavailableReason};
use onlyalpha_domain::{numeric::OnlyDecimal, value::OnlyCurrency};
use std::{cmp::Ordering as PhaseOrder, collections::BTreeMap};

const PUBLISHER: &str = "synthetic-factor-publisher";
const FIRST_REVISION: &str = "first-publication";
const MODEL_ORIGINAL: &[u8] = b"Model Synthetic v1: f1, f2, f3; exposure unit beta; CNY";
const EXPOSURE_ORIGINAL: &[u8] = b"600000.XSHG: 2,-0.5,0; 000001.XSHE: 0,1.5,0";
const RETURN_ORIGINAL: &[u8] = b"f1: 3 percentage points; f2: 400 bps; f3: 0.02 decimal";

#[derive(Default)]
struct IndependentReceipts(Vec<FactorArchiveReceipt>);

impl FactorArchiveReceiptReader for IndependentReceipts {
    fn read_receipt(
        &self,
        selection: &FactorArchiveSelection,
    ) -> Result<Option<FactorArchiveReceipt>, SourceReadError> {
        Ok(self
            .0
            .iter()
            .find(|receipt| {
                receipt.selection.kind == selection.kind
                    && receipt.selection.source_id == selection.source_id
                    && receipt.selection.revision == selection.revision
            })
            .cloned())
    }
}

#[derive(Default)]
struct RetainedOriginals(BTreeMap<String, FactorArchiveOriginal>);

impl FactorArchiveOriginalReader for RetainedOriginals {
    fn read_original(
        &self,
        reference: &str,
    ) -> Result<Option<FactorArchiveOriginal>, SourceReadError> {
        Ok(self.0.get(reference).cloned())
    }
}

struct ProjectionReader<'a> {
    factors: FactorArchiveReader<'a>,
    holdings: &'a [SourceSnapshot],
}

impl AttributionSourceReader for ProjectionReader<'_> {
    fn read(
        &self,
        pin: &SourcePin,
        context: &SourceContext,
    ) -> Result<Option<SourceSnapshot>, SourceReadError> {
        match pin.kind {
            SourceKind::FactorModel | SourceKind::FactorExposures | SourceKind::FactorReturns => {
                self.factors.read(pin, context)
            }
            _ => Ok(self
                .holdings
                .iter()
                .find(|source| source.binding.kind == pin.kind)
                .cloned()),
        }
    }
}

struct ProjectionCase<'a> {
    run: &'a VerifiedBacktestAttribution,
    context: SourceContext,
    window: VerifiedDailyComparisonWindow,
    cutoff: SourceCutoff,
    model: FactorArchiveModel,
    second_security: OnlyInstrumentId,
    holdings: [SourceSnapshot; 3],
    receipts: IndependentReceipts,
    originals: RetainedOriginals,
}

fn exposure_time(opening: i128) -> OpeningTiming {
    OpeningTiming {
        effective_at: moment(opening - 4),
        known_at: moment(opening - 3),
        acquired_at: Some(moment(opening - 2)),
        effective_until: None,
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

fn selection(kind: SourceKind, revision: &str) -> FactorArchiveSelection {
    FactorArchiveSelection {
        kind,
        source_id: PUBLISHER.into(),
        revision: revision.into(),
    }
}

fn original_ref(kind: SourceKind, revision: &str) -> String {
    format!("{kind:?}-{revision}-original")
}

fn metric(value: &str) -> Metric<OnlyDecimal> {
    Metric::Value(value.parse().unwrap())
}

fn available(view: &AttributionView<BacktestFactorAttribution>) -> &BacktestFactorAttribution {
    let AttributionView::Available(report) = view else {
        panic!("expected factor attribution: {view:?}");
    };
    report
}

impl<'a> ProjectionCase<'a> {
    fn new(run: &'a VerifiedBacktestAttribution, window: VerifiedDailyComparisonWindow) -> Self {
        let context = source_context(run);
        let t0 = context.period.start.key.unix_nanos;
        let t1 = context.period.end.key.unix_nanos;
        let cutoff = SourceCutoff {
            unix_nanos: t1 + 10,
            identity: "factor-report-cutoff".into(),
            closing: None,
        };
        let model = FactorArchiveModel {
            model_id: "synthetic-cn-equity-model".into(),
            version: "v1".into(),
            currency: context.period.currency.clone(),
            market_venues: window.venue_ids().clone(),
            industry_classification: "synthetic-classification".into(),
            return_method: "synthetic-realized-simple-return".into(),
            estimation_universe: "synthetic-cn-two-securities".into(),
            definition_sha256: onlyalpha_execution::digest(MODEL_ORIGINAL),
        };
        let second_security = "000001.XSHE".parse().unwrap();
        let holdings = [
            SourceFacts::Benchmark(Box::new(BenchmarkSnapshot {
                benchmark_id: "synthetic-two-security-benchmark".into(),
                version: "v1".into(),
                total_value: "1000".parse().unwrap(),
                positions: [run.start().instrument(), &second_security]
                    .into_iter()
                    .map(|instrument| AttributionPosition {
                        instrument: instrument.clone(),
                        value: "500".parse().unwrap(),
                    })
                    .collect(),
                cash_value: Some("0".parse().unwrap()),
                cash_return: None,
                timing: exposure_time(t0),
                coverage_ref: Some("complete-two-security-benchmark".into()),
                reference_returns: Vec::new(),
            })),
            SourceFacts::AssetReturns(
                [
                    (run.start().instrument(), "0.10"),
                    (&second_security, "0.02"),
                ]
                .into_iter()
                .map(|(instrument, value)| AssetReturnFact {
                    instrument: instrument.clone(),
                    source_ref: format!("synthetic-return-{instrument}"),
                    value: value.parse().unwrap(),
                    known_at: moment(t1 + 1),
                    acquired_at: Some(moment(t1 + 2)),
                    basis: AssetReturnBasis::TotalReturnExcludingAccountFees,
                })
                .collect(),
            ),
            SourceFacts::CashReturn(Box::new(CashReturnFact {
                source_ref: "synthetic-zero-cash-return".into(),
                value: "0".parse().unwrap(),
                known_at: moment(t1 + 1),
                acquired_at: Some(moment(t1 + 2)),
            })),
        ]
        .map(|facts| SourceSnapshot {
            binding: SourceBinding {
                kind: facts.kind(),
                source_id: "synthetic-holdings-input".into(),
                revision: FIRST_REVISION.into(),
                snapshot: format!("synthetic-{:?}", facts.kind()),
                cutoff: cutoff.clone(),
                context: context.clone(),
            },
            facts,
        });
        let mut case = Self {
            run,
            context,
            window,
            cutoff,
            model,
            second_security,
            holdings,
            receipts: IndependentReceipts::default(),
            originals: RetainedOriginals::default(),
        };
        case.publish(
            SourceKind::FactorModel,
            FIRST_REVISION,
            MODEL_ORIGINAL,
            SourceFacts::FactorModel(Box::new(FactorModelFact {
                model_id: case.model.model_id.clone(),
                version: case.model.version.clone(),
                currency: case.model.currency.clone(),
                timing: exposure_time(t0),
                factors: ["f1", "f2", "f3"]
                    .into_iter()
                    .map(|factor_id| AttributionFactorDefinition {
                        factor_id: factor_id.into(),
                        exposure_unit: "beta".into(),
                    })
                    .collect(),
            })),
        );
        let exposures = [
            (run.start().instrument(), ["2", "-0.5", "0"]),
            (&case.second_security, ["0", "1.5", "0"]),
        ]
        .into_iter()
        .flat_map(|(instrument, values)| {
            ["f1", "f2", "f3"]
                .into_iter()
                .zip(values)
                .map(move |(factor_id, value)| (instrument, factor_id, value))
        })
        .map(|(instrument, factor_id, value)| FactorExposureFact {
            model_id: case.model.model_id.clone(),
            model_version: case.model.version.clone(),
            instrument: instrument.clone(),
            factor_id: factor_id.into(),
            exposure_unit: "beta".into(),
            source_ref: format!("synthetic-exposure-{instrument}-{factor_id}"),
            timing: exposure_time(t0),
            value: value.parse().unwrap(),
        })
        .collect();
        case.publish(
            SourceKind::FactorExposures,
            FIRST_REVISION,
            EXPOSURE_ORIGINAL,
            SourceFacts::FactorExposures(case.delivery(exposures)),
        );
        let returns = [
            ("f1", "3", AttributionFactorReturnUnit::PercentagePoints),
            ("f2", "400", AttributionFactorReturnUnit::BasisPoints),
            (
                "f3",
                "0.02",
                AttributionFactorReturnUnit::DecimalSimpleReturn,
            ),
        ]
        .into_iter()
        .map(|(factor_id, value, unit)| FactorReturnFact {
            model_id: case.model.model_id.clone(),
            model_version: case.model.version.clone(),
            factor_id: factor_id.into(),
            exposure_unit: "beta".into(),
            source_ref: format!("synthetic-return-{factor_id}"),
            known_at: moment(t1 + 1),
            acquired_at: Some(moment(t1 + 2)),
            unit,
            value: value.parse().unwrap(),
        })
        .collect();
        case.publish(
            SourceKind::FactorReturns,
            FIRST_REVISION,
            RETURN_ORIGINAL,
            SourceFacts::FactorReturns(case.delivery(returns)),
        );
        case
    }

    fn delivery<T>(&self, rows: Vec<T>) -> FactorDelivery<T> {
        FactorDelivery {
            model_id: self.model.model_id.clone(),
            model_version: self.model.version.clone(),
            rows,
        }
    }

    fn publish(&mut self, kind: SourceKind, revision: &str, raw: &[u8], facts: SourceFacts) {
        let period = (kind == SourceKind::FactorReturns).then(|| {
            let opening = &self.context.period.start;
            let closing = &self.context.period.end;
            FactorArchivePeriod {
                dates: self.window.dates(),
                start: SourceMoment {
                    opening: Some(PhaseProof {
                        boundary: opening.identity.clone(),
                        order: PhaseOrder::Equal,
                        source_ref: "synthetic-realized-period-start-attestation".into(),
                    }),
                    ..moment(opening.key.unix_nanos)
                },
                end: SourceMoment {
                    closing: Some(PhaseProof {
                        boundary: closing.identity.clone(),
                        order: PhaseOrder::Equal,
                        source_ref: "synthetic-realized-period-end-attestation".into(),
                    }),
                    ..moment(closing.key.unix_nanos)
                },
            }
        });
        let original = FactorArchiveOriginal {
            reference: original_ref(kind, revision),
            raw: raw.into(),
            scope: FactorArchiveScope {
                model: self.model.clone(),
                calendar_fingerprints: self.window.calendar_fingerprints().clone(),
                period,
            },
            facts,
        };
        self.retain(selection(kind, revision), original);
    }

    fn retain(&mut self, selection: FactorArchiveSelection, original: FactorArchiveOriginal) {
        self.receipts.0.push(FactorArchiveReceipt {
            selection,
            original_ref: original.reference.clone(),
            original_sha256: onlyalpha_execution::digest(&original.raw),
            content_sha256: original.content_sha256(),
            scope: original.scope.clone(),
        });
        assert!(
            self.originals
                .0
                .insert(original.reference.clone(), original)
                .is_none()
        );
    }

    fn archive<'b>(&'b self, cutoff: &'b SourceCutoff) -> FactorArchiveReader<'b> {
        FactorArchiveReader::new(
            self.run,
            &self.window,
            cutoff,
            &self.receipts,
            &self.originals,
        )
        .unwrap()
    }

    fn request(
        &self,
        exposure_revision: &str,
        return_revision: &str,
    ) -> BacktestAttributionRequest {
        let archive = self.archive(&self.cutoff);
        let pin = |kind, revision| {
            Some(
                archive
                    .pin(&selection(kind, revision))
                    .unwrap()
                    .expect("fixture original and its confirmation must be available"),
            )
        };
        BacktestAttributionRequest {
            cutoff: self.cutoff.clone(),
            sources: BacktestAttributionSources {
                benchmark: Some(fixture_pin(&self.holdings[0])),
                asset_returns: Some(fixture_pin(&self.holdings[1])),
                cash_return: Some(fixture_pin(&self.holdings[2])),
                factor_model: pin(SourceKind::FactorModel, FIRST_REVISION),
                factor_exposures: pin(SourceKind::FactorExposures, exposure_revision),
                factor_returns: pin(SourceKind::FactorReturns, return_revision),
                ..Default::default()
            },
            strategy_requires_formal_reconciliation: false,
        }
    }

    fn report(&self, request: &BacktestAttributionRequest) -> BacktestAttributionReport {
        let reader = ProjectionReader {
            factors: self.archive(&self.cutoff),
            holdings: &self.holdings,
        };
        analyze_backtest_attribution(self.run, request, &reader).unwrap()
    }

    fn initial_facts(&self, kind: SourceKind) -> SourceFacts {
        self.originals.0[&original_ref(kind, FIRST_REVISION)]
            .facts
            .clone()
    }
}

fn with_factor_replay(test: impl FnOnce(ProjectionCase<'_>)) {
    with_public_replay(ReplayCuts::CommonDaily, |replay| {
        let (completed, inputs) = (replay.complete)();
        let run = completed.attribution_window().unwrap();
        let mut record = replay.calendar.to_record();
        record["venue_id"]["value"] = json!("XSHE");
        record["calendar_id"]["value"] = json!("synthetic-shenzhen-calendar");
        let shenzhen = OnlyTradingCalendar::from_record(&record).unwrap();
        let window = VerifiedDailyComparisonWindow::new(
            run,
            [&inputs[0], &inputs[1]],
            [replay.calendar, &shenzhen],
        )
        .unwrap();
        test(ProjectionCase::new(run, window));
    });
}

#[test]
fn archived_factors_reconcile_absolute_and_relative_holdings_through_the_public_entry() {
    with_factor_replay(|mut case| {
        let request = case.request(FIRST_REVISION, FIRST_REVISION);
        let report = case.report(&request);
        assert_eq!(
            report.absolute_holdings.report.portfolio.cash_weight,
            metric("0.4")
        );
        let absolute = available(&report.absolute_factor);
        let relative = available(&report.relative_factor);
        let expected = [
            ("f1", "1.2", "0.036", "1", "0.03", "0.006", "0.03"),
            ("f2", "-0.3", "-0.012", "0.5", "0.02", "-0.032", "0.04"),
            ("f3", "0", "0", "0", "0", "0", "0.02"),
        ];
        assert_eq!(absolute.rows.len(), expected.len());
        assert_eq!(relative.rows.len(), expected.len());
        for (index, (id, exposure, contribution, benchmark_exposure, benchmark, active, rate)) in
            expected.into_iter().enumerate()
        {
            let absolute_row = &absolute.rows[index];
            assert_eq!(absolute_row.factor.factor_id, id);
            assert_eq!(absolute_row.exposure.portfolio, metric(exposure));
            assert_eq!(absolute_row.contribution.portfolio, metric(contribution));
            let relative_row = &relative.rows[index];
            assert_eq!(relative_row.factor.factor_id, id);
            assert_eq!(relative_row.contribution.portfolio, metric(contribution));
            assert_eq!(relative_row.exposure.benchmark, metric(benchmark_exposure));
            assert_eq!(relative_row.contribution.benchmark, metric(benchmark));
            assert_eq!(relative_row.contribution.active, metric(active));
            let realized = relative_row.factor_return.as_ref().unwrap();
            assert_eq!(realized.value, rate.parse::<OnlyDecimal>().unwrap());
            assert_eq!(
                realized.unit,
                AttributionFactorReturnUnit::DecimalSimpleReturn
            );
        }
        assert_eq!(relative.model_residual.portfolio, metric("0.036"));
        assert_eq!(relative.model_residual.benchmark, metric("0.01"));
        assert_eq!(relative.model_residual.active, metric("0.026"));

        let SourceFacts::FactorExposures(mut exposures) =
            case.initial_facts(SourceKind::FactorExposures)
        else {
            panic!("expected archived exposure rows");
        };
        exposures
            .rows
            .retain(|row| row.factor_id != "f1" || row.instrument != case.second_security);
        case.publish(
            SourceKind::FactorExposures,
            "partial-coverage",
            b"600000.XSHG: 2,-0.5,0; 000001.XSHE: unavailable,1.5,0",
            SourceFacts::FactorExposures(exposures),
        );
        let SourceFacts::FactorReturns(mut returns) = case.initial_facts(SourceKind::FactorReturns)
        else {
            panic!("expected archived returns");
        };
        returns.rows.retain(|row| row.factor_id != "f2");
        case.publish(
            SourceKind::FactorReturns,
            "partial-coverage",
            b"f1: 3 percentage points; f2: unavailable; f3: 0.02 decimal",
            SourceFacts::FactorReturns(returns),
        );
        let partial = case.report(&case.request("partial-coverage", "partial-coverage"));
        assert_eq!(partial.absolute_holdings, report.absolute_holdings);
        let rows = &available(&partial.relative_factor).rows;
        let no_exposure = Metric::Unavailable(UnavailableReason::MissingAttributionExposure);
        assert_eq!(rows[0].contribution.portfolio, metric("0.036"));
        assert_eq!(rows[0].contribution.benchmark, no_exposure);
        assert_eq!(rows[0].contribution.active, no_exposure);
        assert_eq!(rows[1].exposure.portfolio, metric("-0.3"));
        assert_eq!(rows[1].exposure.benchmark, metric("0.5"));
        assert_eq!(rows[1].factor_return, None);
        assert_eq!(
            rows[1].contribution.portfolio,
            Metric::Unavailable(UnavailableReason::MissingAttributionFactorReturn)
        );
        assert_eq!(rows[2].exposure.portfolio, metric("0"));
        assert_eq!(rows[2].contribution.active, metric("0"));
    });
}

#[test]
fn factor_report_reopens_the_original_revision_and_cutoff_without_falling_back() {
    with_factor_replay(|mut case| {
        let original = case.request(FIRST_REVISION, FIRST_REVISION);
        let report = case.report(&original);
        let SourceFacts::FactorReturns(mut replacement) =
            case.initial_facts(SourceKind::FactorReturns)
        else {
            panic!("expected archived factor returns");
        };
        replacement.rows[0].value = "5".parse().unwrap();
        replacement.rows[0].acquired_at = Some(moment(case.context.period.end.key.unix_nanos + 4));
        case.publish(
            SourceKind::FactorReturns,
            "corrected-publication",
            b"f1: 5 percentage points; f2: 400 bps; f3: 0.02 decimal",
            SourceFacts::FactorReturns(replacement),
        );
        let corrected = case.request(FIRST_REVISION, "corrected-publication");
        assert_ne!(
            corrected.sources.factor_returns,
            original.sources.factor_returns
        );
        assert_eq!(
            corrected.sources.factor_model,
            original.sources.factor_model
        );
        assert_eq!(
            corrected.sources.factor_exposures,
            original.sources.factor_exposures
        );
        assert_eq!(
            available(&case.report(&corrected).absolute_factor).rows[0]
                .contribution
                .portfolio,
            metric("0.06")
        );
        assert_eq!(case.report(&original), report);

        let advanced_cutoff = SourceCutoff {
            unix_nanos: case.cutoff.unix_nanos + 1,
            identity: "later-factor-report-cutoff".into(),
            closing: None,
        };
        let advanced = case.archive(&advanced_cutoff);
        let original_pin = original.sources.factor_returns.as_ref().unwrap();
        let updated = advanced
            .pin(&selection(SourceKind::FactorReturns, FIRST_REVISION))
            .unwrap()
            .unwrap();
        assert_ne!(&updated, original_pin);
        assert_eq!(updated.revision, original_pin.revision);
        assert_eq!(
            advanced.read(original_pin, &case.context),
            Err(SourceReadError::Mismatch)
        );

        assert!(
            case.originals
                .0
                .remove(&original_ref(SourceKind::FactorReturns, FIRST_REVISION))
                .is_some()
        );
        let missing = case.report(&original);
        assert_eq!(
            missing.sources[&SourceKind::FactorReturns],
            AttributionSourceEvidence::Issue {
                selection: original.sources.factor_returns.clone(),
                reason: SourceIssue::Unreadable,
            }
        );
        let factor = available(&missing.absolute_factor);
        assert_eq!(factor.rows[0].exposure.portfolio, metric("1.2"));
        assert_eq!(
            factor.rows[0].contribution.portfolio,
            Metric::Unavailable(UnavailableReason::MissingAttributionFactorReturn)
        );
    });
}

#[test]
fn original_return_period_conflict_takes_precedence_over_an_unreadable_original() {
    with_factor_replay(|mut case| {
        let kind = SourceKind::FactorReturns;
        let original = &case.originals.0[&original_ref(kind, FIRST_REVISION)];
        let period = original.scope.period.as_ref().unwrap();
        let mut wrong_opening = period.clone();
        wrong_opening.start.opening.as_mut().unwrap().order = PhaseOrder::Greater;
        let mut wrong_closing = period.clone();
        wrong_closing.end.closing.as_mut().unwrap().order = PhaseOrder::Less;
        let mut wrong_date = period.clone();
        wrong_date.dates[0] = wrong_date.dates[1];
        let original = original.clone();
        for (revision, period) in [
            ("wrong-opening-phase", wrong_opening),
            ("wrong-closing-phase", wrong_closing),
            ("wrong-opening-date", wrong_date),
        ] {
            let mut shifted = original.clone();
            shifted.reference = original_ref(kind, revision);
            shifted.scope.period = Some(period);
            case.retain(selection(kind, revision), shifted);
            assert_eq!(
                case.archive(&case.cutoff).pin(&selection(kind, revision)),
                Err(SourceIssue::Mismatch)
            );
            assert!(
                case.originals
                    .0
                    .remove(&original_ref(kind, revision))
                    .is_some()
            );
            assert_eq!(
                case.archive(&case.cutoff).pin(&selection(kind, revision)),
                Err(SourceIssue::Mismatch)
            );
        }
    });
}

#[test]
fn authenticated_model_market_must_match_the_window_venues() {
    with_factor_replay(|mut case| {
        for kind in [
            SourceKind::FactorModel,
            SourceKind::FactorExposures,
            SourceKind::FactorReturns,
        ] {
            let revision = "wrong-model-market";
            let mut original = case.originals.0[&original_ref(kind, FIRST_REVISION)].clone();
            original.reference = original_ref(kind, revision);
            original.scope.model.market_venues[1] = "XHKG".parse().unwrap();
            assert_eq!(
                &original.scope.calendar_fingerprints,
                case.window.calendar_fingerprints()
            );
            case.retain(selection(kind, revision), original);
            assert_eq!(
                case.archive(&case.cutoff).pin(&selection(kind, revision)),
                Err(SourceIssue::Mismatch)
            );
            assert!(
                case.originals
                    .0
                    .remove(&original_ref(kind, revision))
                    .is_some()
            );
            assert_eq!(
                case.archive(&case.cutoff).pin(&selection(kind, revision)),
                Err(SourceIssue::Mismatch)
            );
        }
    });
}

#[test]
fn archive_requires_a_receipt_and_checks_original_bytes_separately_from_typed_content() {
    with_factor_replay(|mut case| {
        let kind = SourceKind::FactorReturns;
        let request = case.request(FIRST_REVISION, FIRST_REVISION);
        let selection = selection(kind, FIRST_REVISION);
        let reference = original_ref(kind, FIRST_REVISION);
        let original = case.originals.0.get_mut(&reference).unwrap();
        let content_sha256 = original.content_sha256();
        original.raw.push(b'!');
        assert_eq!(original.content_sha256(), content_sha256);
        assert_eq!(
            case.archive(&case.cutoff).pin(&selection),
            Err(SourceIssue::Mismatch)
        );
        assert_eq!(
            case.report(&request).sources[&kind],
            AttributionSourceEvidence::Issue {
                selection: request.sources.factor_returns.clone(),
                reason: SourceIssue::Mismatch,
            }
        );

        case.originals
            .0
            .get_mut(&reference)
            .unwrap()
            .raw
            .pop()
            .unwrap();
        case.receipts
            .0
            .retain(|receipt| receipt.selection != selection);
        assert!(case.originals.0.contains_key(&reference));
        assert_eq!(case.archive(&case.cutoff).pin(&selection), Ok(None));
        assert_eq!(
            case.report(&request).sources[&kind],
            AttributionSourceEvidence::Issue {
                selection: request.sources.factor_returns,
                reason: SourceIssue::Missing,
            }
        );
    });
}

#[test]
fn archive_uses_canonical_row_order_and_rejects_authenticated_duplicates_and_other_currencies() {
    with_factor_replay(|mut case| {
        let kind = SourceKind::FactorReturns;
        let request = case.request(FIRST_REVISION, FIRST_REVISION);
        let baseline = case.report(&request);
        let mut duplicate = case.originals.0[&original_ref(kind, FIRST_REVISION)].clone();
        duplicate.reference = original_ref(kind, "duplicate-factor-key");
        let SourceFacts::FactorReturns(delivery) = &mut duplicate.facts else {
            panic!("expected archived factor returns");
        };
        delivery.rows.push(delivery.rows[0].clone());
        duplicate
            .raw
            .extend_from_slice(b"; f1: 3 percentage points");
        case.retain(selection(kind, "duplicate-factor-key"), duplicate);
        assert_eq!(
            case.archive(&case.cutoff)
                .pin(&selection(kind, "duplicate-factor-key")),
            Err(SourceIssue::Invalid)
        );

        let mut wrong_currency = case.originals.0[&original_ref(kind, FIRST_REVISION)].clone();
        wrong_currency.reference = original_ref(kind, "wrong-currency");
        wrong_currency.scope.model.currency = OnlyCurrency::from_record(&json!({
            "schema_version": 1,
            "code": "USD",
            "precision": 2,
            "currency_type": "FIAT",
        }))
        .unwrap();
        case.retain(selection(kind, "wrong-currency"), wrong_currency);
        assert_eq!(
            case.archive(&case.cutoff)
                .pin(&selection(kind, "wrong-currency")),
            Err(SourceIssue::Mismatch)
        );

        for kind in [
            SourceKind::FactorModel,
            SourceKind::FactorExposures,
            SourceKind::FactorReturns,
        ] {
            let reference = original_ref(kind, FIRST_REVISION);
            let original = case.originals.0.get_mut(&reference).unwrap();
            let content_sha256 = original.content_sha256();
            match &mut original.facts {
                SourceFacts::FactorModel(fact) => fact.factors.reverse(),
                SourceFacts::FactorExposures(delivery) => delivery.rows.reverse(),
                SourceFacts::FactorReturns(delivery) => delivery.rows.reverse(),
                _ => unreachable!("expected archived factor delivery"),
            }
            assert_eq!(original.content_sha256(), content_sha256);
        }
        case.receipts.0.reverse();
        let reversed = case.request(FIRST_REVISION, FIRST_REVISION);
        assert_eq!(request.sources.factor_model, reversed.sources.factor_model);
        assert_eq!(
            request.sources.factor_exposures,
            reversed.sources.factor_exposures
        );
        assert_eq!(
            request.sources.factor_returns,
            reversed.sources.factor_returns
        );
        assert_eq!(case.report(&reversed), baseline);
    });
}

#[test]
fn independent_receipts_keep_wrong_model_methods_and_truncated_deliveries_out_of_reports() {
    with_factor_replay(|mut case| {
        let kind = SourceKind::FactorReturns;
        let correct = case.request(FIRST_REVISION, FIRST_REVISION);
        let baseline = case.report(&correct);
        let reference = original_ref(kind, FIRST_REVISION);
        let mut other_method = case.originals.0[&reference].clone();
        other_method.reference = original_ref(kind, "distinct-method");
        other_method.scope.model.return_method = "another-realized-returns-method".into();
        other_method.raw = b"another method: f1=3pp; f2=400bp; f3=0.02 decimal".to_vec();
        case.retain(selection(kind, "distinct-method"), other_method);

        let wrong_method = case.request(FIRST_REVISION, "distinct-method");
        let method_report = case.report(&wrong_method);
        assert_eq!(method_report.absolute_holdings, baseline.absolute_holdings);
        assert_eq!(
            method_report.sources[&kind],
            AttributionSourceEvidence::Issue {
                selection: wrong_method.sources.factor_returns,
                reason: SourceIssue::Mismatch,
            }
        );
        let SourceFacts::FactorReturns(delivery) =
            &mut case.originals.0.get_mut(&reference).unwrap().facts
        else {
            panic!("expected archived factor returns");
        };
        assert_eq!(delivery.rows.pop().unwrap().factor_id, "f3");
        let truncated = case.report(&correct);
        assert_eq!(truncated.absolute_holdings, baseline.absolute_holdings);
        assert_eq!(
            truncated.sources[&kind],
            AttributionSourceEvidence::Issue {
                selection: correct.sources.factor_returns,
                reason: SourceIssue::Mismatch,
            }
        );
        assert_eq!(
            truncated.sources[&SourceKind::FactorExposures],
            baseline.sources[&SourceKind::FactorExposures]
        );
    });
}

#[test]
fn empty_deliveries_check_model_identity_even_when_the_model_is_unavailable() {
    with_factor_replay(|mut case| {
        let kinds = [SourceKind::FactorExposures, SourceKind::FactorReturns];
        for kind in kinds {
            let mut empty = case.originals.0[&original_ref(kind, FIRST_REVISION)].clone();
            empty.reference = original_ref(kind, "matching-empty-delivery");
            empty.raw = format!("synthetic delivery {kind:?}: no rows").into_bytes();
            match &mut empty.facts {
                SourceFacts::FactorExposures(delivery) => delivery.rows.clear(),
                SourceFacts::FactorReturns(delivery) => delivery.rows.clear(),
                _ => unreachable!("expected exposures or returns"),
            }
            let mut wrong_method = empty.clone();
            wrong_method.reference = original_ref(kind, "wrong-method-empty-delivery");
            wrong_method.scope.model.return_method = "another-realized-returns-method".into();
            wrong_method
                .raw
                .extend_from_slice(b", under a distinct return method");
            case.retain(selection(kind, "matching-empty-delivery"), empty);
            case.retain(selection(kind, "wrong-method-empty-delivery"), wrong_method);
        }

        let matching_request = case.request("matching-empty-delivery", "matching-empty-delivery");
        let matching = case.report(&matching_request);
        for kind in kinds {
            assert!(matches!(
                &matching.sources[&kind],
                AttributionSourceEvidence::Omitted { rows, .. } if rows.is_empty()
            ));
        }
        assert!(matches!(
            matching.absolute_factor,
            AttributionView::Available(_)
        ));

        let mixed_request = case.request("matching-empty-delivery", "wrong-method-empty-delivery");
        let mixed = case.report(&mixed_request);
        assert!(matches!(
            &mixed.sources[&SourceKind::FactorExposures],
            AttributionSourceEvidence::Omitted { rows, .. } if rows.is_empty()
        ));
        assert!(matches!(
            &mixed.sources[&SourceKind::FactorReturns],
            AttributionSourceEvidence::Issue {
                reason: SourceIssue::Mismatch,
                ..
            }
        ));

        let mut wrong = case.request("wrong-method-empty-delivery", "wrong-method-empty-delivery");
        let assert_mismatch = |report: &BacktestAttributionReport| {
            for kind in kinds {
                assert!(matches!(
                    &report.sources[&kind],
                    AttributionSourceEvidence::Issue {
                        reason: SourceIssue::Mismatch,
                        ..
                    }
                ));
            }
            assert_eq!(report.absolute_holdings, matching.absolute_holdings);
        };
        let mismatch = case.report(&wrong);
        assert!(matches!(
            mismatch.absolute_factor,
            AttributionView::Available(_)
        ));
        assert_mismatch(&mismatch);

        let model_kind = SourceKind::FactorModel;
        let mut late_model = case.originals.0[&original_ref(model_kind, FIRST_REVISION)].clone();
        late_model.reference = original_ref(model_kind, "late-model-acquisition");
        let SourceFacts::FactorModel(model) = &mut late_model.facts else {
            panic!("expected a model definition");
        };
        model.timing.acquired_at = Some(moment(case.context.period.start.key.unix_nanos + 1));
        let late_selection = selection(model_kind, "late-model-acquisition");
        case.retain(late_selection.clone(), late_model);
        wrong.sources.factor_model = case.archive(&case.cutoff).pin(&late_selection).unwrap();
        let late = case.report(&wrong);
        assert_mismatch(&late);
        assert!(matches!(
            &late.sources[&model_kind],
            AttributionSourceEvidence::Issue {
                reason: SourceIssue::InapplicableAtOpening,
                ..
            }
        ));
        assert_eq!(
            late.absolute_factor,
            AttributionView::SourceIssue(SourceIssue::InapplicableAtOpening)
        );
        assert_eq!(
            late.relative_factor,
            AttributionView::SourceIssue(SourceIssue::InapplicableAtOpening)
        );

        let assert_model_unavailable = |case: &ProjectionCase<'_>, reason| {
            let conflicting = case.report(&mixed_request);
            assert_mismatch(&conflicting);
            let matching = case.report(&matching_request);
            for report in [&conflicting, &matching] {
                assert_eq!(
                    report.sources[&model_kind],
                    AttributionSourceEvidence::Issue {
                        selection: matching_request.sources.factor_model.clone(),
                        reason,
                    }
                );
                assert_eq!(report.absolute_factor, AttributionView::SourceIssue(reason));
            }
            for kind in kinds {
                assert!(matches!(
                    &matching.sources[&kind],
                    AttributionSourceEvidence::Issue {
                        reason: SourceIssue::Missing,
                        ..
                    }
                ));
            }
        };
        let model_ref = original_ref(model_kind, FIRST_REVISION);
        let retained = case.originals.0.remove(&model_ref).unwrap();
        assert_model_unavailable(&case, SourceIssue::Unreadable);
        case.originals.0.insert(model_ref, retained);
        let model_selection = selection(model_kind, FIRST_REVISION);
        case.receipts
            .0
            .retain(|receipt| receipt.selection != model_selection);
        assert_model_unavailable(&case, SourceIssue::Missing);
    });
}
