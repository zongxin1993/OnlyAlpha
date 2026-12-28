use super::*;
use onlyalpha_analytics::{IndustryGroup, Metric, UnavailableReason};
use onlyalpha_domain::{enums::OnlyCurrencyType, value::OnlyCurrency};

fn decimal(value: &str) -> OnlyDecimal {
    value.parse().unwrap()
}

fn sample_context() -> SourceContext {
    let cut = |identity: &str, unix_nanos| AttributionCut {
        identity: identity.into(),
        key: CycleEventKey {
            unix_nanos,
            sequence: 100,
        },
    };
    SourceContext {
        run: "verified-run".into(),
        portfolio: AttributionPortfolioScope {
            portfolio_id: "account".into(),
            source_ref: "verified-run".into(),
        },
        period: AttributionPeriod {
            start: cut("first-close", 10),
            end: cut("last-close", 20),
            currency: OnlyCurrency::new("USD", 2, OnlyCurrencyType::Fiat).unwrap(),
        },
    }
}

fn request() -> BacktestAttributionRequest {
    BacktestAttributionRequest {
        cutoff: SourceCutoff {
            unix_nanos: 30,
            identity: "report-as-of".into(),
            closing: None,
        },
        sources: BacktestAttributionSources::default(),
        strategy_requires_formal_reconciliation: false,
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

fn opening_timing() -> OpeningTiming {
    OpeningTiming {
        effective_at: moment(5),
        known_at: moment(6),
        acquired_at: Some(moment(7)),
        effective_until: None,
    }
}

fn factor_model(context: &SourceContext, timing: OpeningTiming) -> FactorModelFact {
    FactorModelFact {
        model_id: "model".into(),
        version: "v1".into(),
        currency: context.period.currency.clone(),
        factors: vec![AttributionFactorDefinition {
            factor_id: "factor".into(),
            exposure_unit: "beta".into(),
        }],
        timing,
    }
}

fn factor_delivery<T>(version: &str, rows: Vec<T>) -> FactorDelivery<T> {
    FactorDelivery {
        model_id: "model".into(),
        model_version: version.into(),
        rows,
    }
}

fn source(
    reader: &mut Reader,
    context: &SourceContext,
    cutoff: &SourceCutoff,
    kind: SourceKind,
    facts: SourceFacts,
) -> SourcePin {
    let binding = SourceBinding {
        kind,
        source_id: "frozen-source".into(),
        revision: "first-revision".into(),
        snapshot: format!("snapshot-{kind:?}"),
        cutoff: cutoff.clone(),
        context: context.clone(),
    };
    let snapshot = SourceSnapshot {
        binding: binding.clone(),
        facts,
    };
    let content_sha256 = snapshot.content_sha256();
    reader.0.insert(kind, Ok(Some(snapshot)));
    SourcePin {
        kind,
        source_id: binding.source_id,
        revision: binding.revision,
        snapshot: binding.snapshot,
        cutoff: binding.cutoff,
        content_sha256,
    }
}

#[derive(Default)]
struct Reader(BTreeMap<SourceKind, Result<Option<SourceSnapshot>, SourceReadError>>);

impl AttributionSourceReader for Reader {
    fn read(
        &self,
        pin: &SourcePin,
        _context: &SourceContext,
    ) -> Result<Option<SourceSnapshot>, SourceReadError> {
        self.0.get(&pin.kind).cloned().unwrap_or(Ok(None))
    }
}

fn cash() -> CashReturnFact {
    CashReturnFact {
        source_ref: "cash-return".into(),
        value: decimal("0"),
        known_at: moment(22),
        acquired_at: Some(moment(23)),
    }
}

fn asset(name: &str, value: &str) -> AssetReturnFact {
    AssetReturnFact {
        instrument: name.parse().unwrap(),
        source_ref: format!("{name}-total-return"),
        value: decimal(value),
        known_at: moment(22),
        acquired_at: Some(moment(23)),
        basis: AssetReturnBasis::TotalReturnExcludingAccountFees,
    }
}

fn position(name: &str, value: &str) -> AttributionPosition {
    AttributionPosition {
        instrument: name.parse().unwrap(),
        value: decimal(value),
    }
}

fn cut_evidence(cut: &AttributionCut) -> BacktestCutEvidence {
    BacktestCutEvidence {
        cut: cut.clone(),
        market_identity: format!("market-{}", cut.identity),
        bar_source: "frozen-bars".into(),
        bar_source_sequence: 1,
        execution_prefix: 9,
        account_sequence: 8,
        account_checkpoint: format!("account-{}", cut.identity),
        position_sequence: 3,
        position_checkpoint: format!("position-{}", cut.identity),
        valuation_source_ref: Some("applied-mark".into()),
        ledger_sequence: 4,
        ledger_checkpoint: format!("ledger-{}", cut.identity),
    }
}

struct Fixture {
    start: BacktestCutEvidence,
    end: BacktestCutEvidence,
    positions: Vec<AttributionPosition>,
    cash: OnlyDecimal,
    closing: OnlyDecimal,
    opening: OnlyDecimal,
    fees: Vec<BacktestAttributionFee>,
}

impl Fixture {
    fn new(
        context: &SourceContext,
        positions: Vec<AttributionPosition>,
        cash: &str,
        closing: &str,
    ) -> Self {
        Self {
            start: cut_evidence(&context.period.start),
            end: cut_evidence(&context.period.end),
            positions,
            cash: decimal(cash),
            closing: decimal(closing),
            opening: decimal("1000"),
            fees: Vec::new(),
        }
    }

    fn owner<'a>(&'a self, ledgers: &'a [LedgerWindow<'a>]) -> OwnerWindow<'a> {
        OwnerWindow {
            start: &self.start,
            end: &self.end,
            positions: &self.positions,
            cash: &self.cash,
            start_equity: &self.opening,
            end_equity: &self.closing,
            fees: &self.fees,
            account_no_external_flows: true,
            ledger_no_capital_flows: true,
            ledgers,
            end_reconciliation_source: None,
        }
    }
}

fn available<T: std::fmt::Debug>(view: AttributionView<T>) -> T {
    let AttributionView::Available(report) = view else {
        panic!("{view:?}")
    };
    report
}

fn value(expected: &str) -> Metric<OnlyDecimal> {
    Metric::Value(decimal(expected))
}

#[test]
fn owner_net_return_fees_and_multi_cluster_strategy_share_the_opening_basis() {
    let context = sample_context();
    let mut request = request();
    let mut reader = Reader::default();
    request.sources.asset_returns = Some(source(
        &mut reader,
        &context,
        &request.cutoff,
        SourceKind::AssetReturns,
        SourceFacts::AssetReturns(vec![asset("A.X", ".10")]),
    ));
    request.sources.cash_return = Some(source(
        &mut reader,
        &context,
        &request.cutoff,
        SourceKind::CashReturn,
        SourceFacts::CashReturn(Box::new(cash())),
    ));
    let a: OnlyClusterId = "cluster-a".parse().unwrap();
    let b: OnlyClusterId = "cluster-b".parse().unwrap();
    let ledgers = [
        LedgerWindow {
            cluster: &a,
            revision: "rev-1",
            start_checkpoint: "a-open",
            end_checkpoint: "a-close",
            start_equity: &decimal("600"),
            end_equity: &decimal("635"),
        },
        LedgerWindow {
            cluster: &b,
            revision: "rev-1",
            start_checkpoint: "b-open",
            end_checkpoint: "b-close",
            start_equity: &decimal("400"),
            end_equity: &decimal("430"),
        },
    ];
    request.sources.strategy = Some(source(
        &mut reader,
        &context,
        &request.cutoff,
        SourceKind::Strategy,
        SourceFacts::Strategy(
            [&a, &b]
                .iter()
                .map(|cluster| StrategyIdentityFact {
                    cluster: cluster.value().into(),
                    revision: "rev-1".into(),
                    strategy_id: "business-strategy".into(),
                    source_ref: format!("published-{cluster}"),
                })
                .collect(),
        ),
    ));
    let mut fixture = Fixture::new(&context, vec![position("A.X", "600")], "400", "1065");
    fixture.fees.push(BacktestAttributionFee {
        source_ref: "applied-fee".into(),
        event: CycleEventKey {
            unix_nanos: 10,
            sequence: 101,
        },
        execution_prefix: 12,
        transaction: "fill-transaction".into(),
        trade: "trade".into(),
        fee_instruction: "instruction".into(),
        charges: decimal("5"),
        rebates: decimal("0"),
    });
    let mut owner = fixture.owner(&ledgers);
    let report = assemble(&context, &request, &reader, &owner).unwrap();
    assert_eq!(
        report.absolute_holdings.report.portfolio.holdings_return,
        value(".06")
    );
    let actual = report.absolute_holdings.report.actual;
    assert_eq!(actual.actual_return, value(".065"));
    assert_eq!(actual.fee_contribution, value("-.005"));
    assert_eq!(actual.remaining_difference, value(".01"));
    let strategy = available(report.strategy);
    assert_eq!(strategy.clusters[0].contribution, value(".035"));
    assert_eq!(strategy.clusters[1].contribution, value(".030"));
    assert_eq!(strategy.strategies[0].contribution, value(".065"));
    assert_eq!(strategy.unattributed_contribution, value("0"));

    owner.ledger_no_capital_flows = false;
    let report = assemble(&context, &request, &reader, &owner).unwrap();
    assert_eq!(
        report.absolute_holdings.report.actual.actual_return,
        value(".065")
    );
    assert_eq!(
        available(report.strategy).unattributed_contribution,
        Metric::Unavailable(UnavailableReason::MissingAttributionFlowEvidence)
    );

    owner.ledger_no_capital_flows = true;
    owner.end_reconciliation_source = Some("terminal-proof");
    request.strategy_requires_formal_reconciliation = true;
    let strategy = available(
        assemble(&context, &request, &reader, &owner)
            .unwrap()
            .strategy,
    );
    assert!(strategy.start_reconciliation_proof.is_none());
    assert_eq!(
        strategy.end_reconciliation_proof.unwrap().source_ref,
        "terminal-proof"
    );
    assert_eq!(
        strategy.clusters[0].contribution,
        Metric::Unavailable(UnavailableReason::MissingAttributionReconciliation)
    );
}

#[test]
fn benchmark_industry_effects_are_independent_of_absolute_contributions() {
    let context = sample_context();
    let mut request = request();
    let mut reader = Reader::default();
    request.sources.asset_returns = Some(source(
        &mut reader,
        &context,
        &request.cutoff,
        SourceKind::AssetReturns,
        SourceFacts::AssetReturns(vec![asset("B.X", "-.05"), asset("A.X", ".10")]),
    ));
    request.sources.cash_return = Some(source(
        &mut reader,
        &context,
        &request.cutoff,
        SourceKind::CashReturn,
        SourceFacts::CashReturn(Box::new(cash())),
    ));
    request.sources.industry = Some(source(
        &mut reader,
        &context,
        &request.cutoff,
        SourceKind::Industry,
        SourceFacts::Industry(IndustrySnapshot {
            taxonomy: "taxonomy".into(),
            version: "v1".into(),
            level: "primary".into(),
            classifications: vec![
                IndustryFact {
                    instrument: "A.X".parse().unwrap(),
                    industry: "First".into(),
                    source_ref: "class-a".into(),
                    timing: opening_timing(),
                },
                IndustryFact {
                    instrument: "B.X".parse().unwrap(),
                    industry: "Second".into(),
                    source_ref: "class-b".into(),
                    timing: opening_timing(),
                },
            ],
        }),
    ));
    request.sources.benchmark = Some(source(
        &mut reader,
        &context,
        &request.cutoff,
        SourceKind::Benchmark,
        SourceFacts::Benchmark(Box::new(BenchmarkSnapshot {
            benchmark_id: "benchmark".into(),
            version: "v1".into(),
            total_value: decimal("1000"),
            positions: vec![position("A.X", "450"), position("B.X", "450")],
            cash_value: Some(decimal("100")),
            cash_return: Some(cash()),
            timing: opening_timing(),
            coverage_ref: Some("complete-constituents".into()),
            reference_returns: vec![],
        })),
    ));
    let fixture = Fixture::new(
        &context,
        vec![position("A.X", "600"), position("B.X", "300")],
        "100",
        "1045",
    );
    let owner = fixture.owner(&[]);
    let report = assemble(&context, &request, &reader, &owner).unwrap();
    assert_eq!(
        report.absolute_holdings.report.portfolio.holdings_return,
        value(".045")
    );
    assert_eq!(
        report.absolute_holdings.report.classifications[0]
            .visibility
            .as_ref()
            .unwrap()
            .known_at,
        CycleEventKey {
            unix_nanos: 7,
            sequence: 0
        }
    );
    let relative = available(report.relative_holdings).report;
    assert_eq!(relative.benchmark.unwrap().holdings_return, value(".0225"));
    let Metric::Value(effects) = relative.industry else {
        panic!("missing effects")
    };
    assert_eq!(effects.active_return, value(".0225"));
    assert_eq!(effects.brinson_fachler_total, value(".0225"));
    for (name, expected) in [("First", ".011625"), ("Second", ".010875")] {
        let industry = effects
            .rows
            .iter()
            .find(|row| row.group == IndustryGroup::Industry(name.into()))
            .unwrap();
        assert_eq!(industry.allocation, value(expected));
        assert_eq!(industry.selection, value("0"));
    }

    reader
        .0
        .insert(SourceKind::Benchmark, Err(SourceReadError::Unreadable));
    let limited = assemble(&context, &request, &reader, &owner).unwrap();
    assert_eq!(limited.absolute_holdings, report.absolute_holdings);
    assert_eq!(
        limited.relative_holdings,
        AttributionView::SourceIssue(SourceIssue::Unreadable)
    );

    let mut classifications = reader.0[&SourceKind::Industry]
        .clone()
        .unwrap()
        .unwrap()
        .facts;
    let SourceFacts::Industry(ref mut snapshot) = classifications else {
        unreachable!()
    };
    snapshot.classifications[0].timing.known_at = SourceMoment {
        opening: Some(PhaseProof {
            boundary: context.period.start.identity.clone(),
            order: std::cmp::Ordering::Greater,
            source_ref: "classification-after-close".into(),
        }),
        ..moment(context.period.start.key.unix_nanos)
    };
    snapshot.classifications[0].timing.acquired_at = Some(moment(11));
    request.sources.industry = Some(source(
        &mut reader,
        &context,
        &request.cutoff,
        SourceKind::Industry,
        classifications,
    ));
    let report = assemble(&context, &request, &reader, &owner).unwrap();
    let AttributionSourceEvidence::ConsumedWithOmissions { rows, .. } =
        &report.sources[&SourceKind::Industry]
    else {
        panic!("missing timing disposition")
    };
    assert_eq!(rows[0].reason, SourceIssue::InapplicableAtOpening);
    let limited = report.absolute_holdings.report;
    assert_eq!(limited.portfolio.holdings_return, value(".045"));
    assert_eq!(limited.classifications.len(), 1);
    assert_eq!(
        limited.industry,
        Metric::Unavailable(UnavailableReason::MissingAttributionClassification)
    );

    let mut classifications = reader.0[&SourceKind::Industry]
        .clone()
        .unwrap()
        .unwrap()
        .facts;
    let SourceFacts::Industry(ref mut snapshot) = classifications else {
        unreachable!()
    };
    snapshot.classifications[0].timing.known_at = moment(6);
    request.sources.industry = Some(source(
        &mut reader,
        &context,
        &request.cutoff,
        SourceKind::Industry,
        classifications,
    ));
    let report = assemble(&context, &request, &reader, &owner).unwrap();
    let AttributionSourceEvidence::ConsumedWithOmissions { rows, .. } =
        &report.sources[&SourceKind::Industry]
    else {
        panic!("missing acquisition disposition")
    };
    assert_eq!(rows[0].reason, SourceIssue::InapplicableAtOpening);
    assert_eq!(report.absolute_holdings.report.classifications.len(), 1);
}

#[test]
fn rejected_off_benchmark_reference_leaves_active_contribution_and_other_effects() {
    let context = sample_context();
    let mut request = request();
    let mut reader = Reader::default();
    request.sources.asset_returns = Some(source(
        &mut reader,
        &context,
        &request.cutoff,
        SourceKind::AssetReturns,
        SourceFacts::AssetReturns(vec![
            asset("A.X", ".10"),
            asset("B.X", "-.05"),
            asset("C.X", "-.05"),
            asset("D.X", "-.05"),
        ]),
    ));
    request.sources.cash_return = Some(source(
        &mut reader,
        &context,
        &request.cutoff,
        SourceKind::CashReturn,
        SourceFacts::CashReturn(Box::new(cash())),
    ));
    request.sources.industry = Some(source(
        &mut reader,
        &context,
        &request.cutoff,
        SourceKind::Industry,
        SourceFacts::Industry(IndustrySnapshot {
            taxonomy: "taxonomy".into(),
            version: "v1".into(),
            level: "primary".into(),
            classifications: [
                ("A.X", "First"),
                ("B.X", "Second"),
                ("C.X", "Third"),
                ("D.X", "Fourth"),
            ]
            .into_iter()
            .map(|(instrument, industry)| IndustryFact {
                instrument: instrument.parse().unwrap(),
                industry: industry.into(),
                source_ref: format!("class-{industry}"),
                timing: opening_timing(),
            })
            .collect(),
        }),
    ));
    let reference = |group: &str, version: &str| IndustryReferenceFact {
        taxonomy: "taxonomy".into(),
        version: version.into(),
        level: "primary".into(),
        group: IndustryGroup::Industry(group.into()),
        source_ref: format!("reference-{group}"),
        value: decimal(".04"),
        known_at: moment(22),
        acquired_at: Some(moment(23)),
    };
    request.sources.benchmark = Some(source(
        &mut reader,
        &context,
        &request.cutoff,
        SourceKind::Benchmark,
        SourceFacts::Benchmark(Box::new(BenchmarkSnapshot {
            benchmark_id: "benchmark".into(),
            version: "v1".into(),
            total_value: decimal("1000"),
            positions: vec![position("A.X", "450"), position("C.X", "450")],
            cash_value: Some(decimal("100")),
            cash_return: Some(cash()),
            timing: opening_timing(),
            coverage_ref: Some("complete-constituents".into()),
            reference_returns: vec![
                reference("Second", "wrong-version"),
                reference("Fourth", "v1"),
                reference("First", "v1"),
            ],
        })),
    ));
    let fixture = Fixture::new(
        &context,
        vec![
            position("A.X", "600"),
            position("B.X", "150"),
            position("D.X", "150"),
        ],
        "100",
        "1045",
    );
    let relative = available(
        assemble(&context, &request, &reader, &fixture.owner(&[]))
            .unwrap()
            .relative_holdings,
    );
    let group = |name: &str| IndustryGroup::Industry(name.into());
    assert_eq!(
        relative.industry_reference_issues.get(&group("Second")),
        Some(&SourceIssue::Mismatch)
    );
    assert_eq!(
        relative.industry_reference_issues.get(&group("First")),
        Some(&SourceIssue::Mismatch)
    );
    assert!(
        !relative
            .industry_reference_issues
            .contains_key(&group("Fourth"))
    );
    assert_eq!(relative.report.off_benchmark_returns.len(), 1);
    let Metric::Value(industry) = relative.report.industry else {
        panic!("missing independent industry effects")
    };
    assert_eq!(industry.active_return, value(".0225"));
    let second = industry
        .rows
        .iter()
        .find(|row| row.group == group("Second"))
        .unwrap();
    assert_eq!(second.active_contribution, value("-.0075"));
    assert_eq!(
        second.allocation,
        Metric::Unavailable(UnavailableReason::MissingAttributionReturn)
    );
    let fourth = industry
        .rows
        .iter()
        .find(|row| row.group == group("Fourth"))
        .unwrap();
    assert_eq!(fourth.allocation, value(".002625"));
    assert_eq!(fourth.selection, value("-.0135"));

    let mut benchmark = reader.0[&SourceKind::Benchmark]
        .clone()
        .unwrap()
        .unwrap()
        .facts;
    let SourceFacts::Benchmark(ref mut snapshot) = benchmark else {
        unreachable!()
    };
    let mut large_reference = reference("Second", "v1");
    large_reference.value = decimal("1e17");
    snapshot.reference_returns = vec![large_reference, reference("Fourth", "v1")];
    request.sources.benchmark = Some(source(
        &mut reader,
        &context,
        &request.cutoff,
        SourceKind::Benchmark,
        benchmark,
    ));
    let relative = available(
        assemble(&context, &request, &reader, &fixture.owner(&[]))
            .unwrap()
            .relative_holdings,
    );
    assert!(relative.industry_reference_issues.is_empty());
    let Metric::Value(industry) = relative.report.industry else {
        panic!("missing independent industry effects")
    };
    assert_eq!(industry.active_return, value(".0225"));
    let second = industry
        .rows
        .iter()
        .find(|row| row.group == group("Second"))
        .unwrap();
    assert_eq!(second.active_contribution, value("-.0075"));
    assert_eq!(
        second.allocation,
        Metric::Unavailable(UnavailableReason::AttributionOutputOutOfRange)
    );
    assert_eq!(
        second.selection,
        Metric::Unavailable(UnavailableReason::AttributionOutputOutOfRange)
    );
    let fourth = industry
        .rows
        .iter()
        .find(|row| row.group == group("Fourth"))
        .unwrap();
    assert_eq!(fourth.allocation, value(".002625"));
    assert_eq!(fourth.selection, value("-.0135"));
}

#[test]
fn model_definition_must_be_usable_at_the_opening_cut() {
    let context = sample_context();
    let mut request = request();
    let mut reader = Reader::default();
    let fixture = Fixture::new(&context, vec![position("A.X", "600")], "400", "1065");
    let owner = fixture.owner(&[]);
    let valid = opening_timing();
    let start = &context.period.start;
    let verified_opening = SourceMoment {
        opening: Some(PhaseProof {
            boundary: start.identity.clone(),
            order: std::cmp::Ordering::Equal,
            source_ref: "model-opening-witness".into(),
        }),
        ..moment(start.key.unix_nanos)
    };
    for (timing, expected) in [
        (
            OpeningTiming {
                acquired_at: Some(verified_opening.clone()),
                ..valid.clone()
            },
            None,
        ),
        (
            OpeningTiming {
                effective_until: Some(verified_opening.clone()),
                ..valid.clone()
            },
            Some(SourceIssue::InapplicableAtOpening),
        ),
        (
            OpeningTiming {
                acquired_at: Some(moment(11)),
                ..valid.clone()
            },
            Some(SourceIssue::InapplicableAtOpening),
        ),
        (
            OpeningTiming {
                known_at: moment(11),
                acquired_at: None,
                ..valid.clone()
            },
            Some(SourceIssue::InapplicableAtOpening),
        ),
        (
            OpeningTiming {
                acquired_at: None,
                ..valid.clone()
            },
            Some(SourceIssue::MissingAcquisition),
        ),
        (
            OpeningTiming {
                acquired_at: Some(moment(10)),
                ..valid.clone()
            },
            Some(SourceIssue::UnprovedPhase),
        ),
        (
            OpeningTiming {
                acquired_at: Some(moment(5)),
                ..valid.clone()
            },
            Some(SourceIssue::Invalid),
        ),
    ] {
        let pin = source(
            &mut reader,
            &context,
            &request.cutoff,
            SourceKind::FactorModel,
            SourceFacts::FactorModel(Box::new(factor_model(&context, timing))),
        );
        request.sources.factor_model = Some(pin.clone());
        let report = assemble(&context, &request, &reader, &owner).unwrap();
        assert_eq!(
            report.absolute_holdings.report.actual.actual_return,
            value(".065")
        );
        let model_source = &report.sources[&SourceKind::FactorModel];
        if let Some(reason) = expected {
            assert_eq!(
                *model_source,
                AttributionSourceEvidence::Issue {
                    selection: Some(pin),
                    reason,
                }
            );
            assert_eq!(report.absolute_factor, AttributionView::SourceIssue(reason));
        } else {
            assert_eq!(*model_source, AttributionSourceEvidence::Consumed(pin));
            assert!(matches!(
                report.absolute_factor,
                AttributionView::Available(_)
            ));

            let Some(Ok(Some(snapshot))) = reader.0.get_mut(&SourceKind::FactorModel) else {
                panic!("missing model fixture");
            };
            let SourceFacts::FactorModel(model) = &mut snapshot.facts else {
                panic!("expected factor model");
            };
            model.timing.acquired_at = valid.acquired_at.clone();
            let report = assemble(&context, &request, &reader, &owner).unwrap();
            assert_eq!(
                report.absolute_factor,
                AttributionView::SourceIssue(SourceIssue::Mismatch)
            );
        }
    }
}

#[test]
fn missing_model_receipt_preserves_independent_late_row_evidence() {
    use onlyalpha_analytics::AttributionFactorReturnUnit;

    let context = sample_context();
    let mut request = request();
    let mut reader = Reader::default();
    let fixture = Fixture::new(&context, vec![position("A.X", "600")], "400", "1065");
    let owner = fixture.owner(&[]);
    request.sources.factor_model = Some(source(
        &mut reader,
        &context,
        &request.cutoff,
        SourceKind::FactorModel,
        SourceFacts::FactorModel(Box::new(factor_model(&context, opening_timing()))),
    ));
    reader.0.remove(&SourceKind::FactorModel);
    let exposure = |instrument: &str, acquisition| FactorExposureFact {
        model_id: "model".into(),
        model_version: "v1".into(),
        instrument: instrument.parse().unwrap(),
        factor_id: "factor".into(),
        exposure_unit: "beta".into(),
        source_ref: instrument.into(),
        timing: OpeningTiming {
            acquired_at: Some(moment(acquisition)),
            ..opening_timing()
        },
        value: decimal("2"),
    };
    let realized = |acquired_at, unit| FactorReturnFact {
        model_id: "model".into(),
        model_version: "v1".into(),
        factor_id: "factor".into(),
        exposure_unit: "beta".into(),
        source_ref: "factor-return".into(),
        known_at: moment(21),
        acquired_at: Some(moment(acquired_at)),
        unit,
        value: decimal(".03"),
    };
    for (exposure_acquired_at, return_acquired_at, outside) in [(7, 22, false), (11, 31, true)] {
        request.sources.factor_exposures = Some(source(
            &mut reader,
            &context,
            &request.cutoff,
            SourceKind::FactorExposures,
            SourceFacts::FactorExposures(factor_delivery(
                "v1",
                vec![exposure("A.X", exposure_acquired_at), exposure("B.X", 11)],
            )),
        ));
        request.sources.factor_returns = Some(source(
            &mut reader,
            &context,
            &request.cutoff,
            SourceKind::FactorReturns,
            SourceFacts::FactorReturns(factor_delivery(
                "v1",
                vec![realized(
                    return_acquired_at,
                    AttributionFactorReturnUnit::DecimalSimpleReturn,
                )],
            )),
        ));
        let report = assemble(&context, &request, &reader, &owner).unwrap();
        assert_eq!(
            report.absolute_factor,
            AttributionView::SourceIssue(SourceIssue::Missing)
        );
        assert_eq!(
            report.absolute_holdings.report.actual.actual_return,
            value(".065")
        );
        for (kind, late_reason) in [
            (
                SourceKind::FactorExposures,
                SourceIssue::InapplicableAtOpening,
            ),
            (SourceKind::FactorReturns, SourceIssue::OutsideCutoff),
        ] {
            let evidence = &report.sources[&kind];
            if outside {
                assert!(
                    matches!(evidence, AttributionSourceEvidence::Omitted { rows, .. }
                    if rows.len() == 1 && rows[0].reason == late_reason)
                );
            } else {
                assert!(matches!(
                    evidence,
                    AttributionSourceEvidence::Issue {
                        reason: SourceIssue::Missing,
                        ..
                    }
                ));
            }
        }
        if outside {
            reader
                .0
                .insert(SourceKind::FactorModel, Err(SourceReadError::Unreadable));
            let unreadable = assemble(&context, &request, &reader, &owner).unwrap();
            assert_eq!(
                unreadable.absolute_factor,
                AttributionView::SourceIssue(SourceIssue::Unreadable)
            );
            for kind in [SourceKind::FactorExposures, SourceKind::FactorReturns] {
                assert_eq!(unreadable.sources[&kind], report.sources[&kind]);
            }
            reader.0.remove(&SourceKind::FactorModel);
        }
    }
    for (acquired_at, unit) in [
        (22, AttributionFactorReturnUnit::PercentagePoints),
        (31, AttributionFactorReturnUnit::BasisPoints),
    ] {
        request.sources.factor_returns = Some(source(
            &mut reader,
            &context,
            &request.cutoff,
            SourceKind::FactorReturns,
            SourceFacts::FactorReturns(factor_delivery("v1", vec![realized(acquired_at, unit)])),
        ));
        let report = assemble(&context, &request, &reader, &owner).unwrap();
        assert!(matches!(
            report.sources[&SourceKind::FactorReturns],
            AttributionSourceEvidence::Issue {
                reason: SourceIssue::Invalid,
                ..
            }
        ));
    }

    let mut conflicting = realized(22, AttributionFactorReturnUnit::DecimalSimpleReturn);
    conflicting.exposure_unit = "other-unit".into();
    request.sources.factor_returns = Some(source(
        &mut reader,
        &context,
        &request.cutoff,
        SourceKind::FactorReturns,
        SourceFacts::FactorReturns(factor_delivery("v1", vec![conflicting])),
    ));
    let report = assemble(&context, &request, &reader, &owner).unwrap();
    assert_eq!(
        report.absolute_factor,
        AttributionView::SourceIssue(SourceIssue::Missing)
    );
    for kind in [SourceKind::FactorExposures, SourceKind::FactorReturns] {
        assert!(matches!(
            report.sources[&kind],
            AttributionSourceEvidence::Issue {
                reason: SourceIssue::Mismatch,
                ..
            }
        ));
    }

    reader.0.remove(&SourceKind::FactorReturns);
    let report = assemble(&context, &request, &reader, &owner).unwrap();
    assert!(matches!(
        &report.sources[&SourceKind::FactorExposures],
        AttributionSourceEvidence::Omitted { rows, .. }
            if rows.len() == 1 && rows[0].reason == SourceIssue::InapplicableAtOpening
    ));
    assert!(matches!(
        report.sources[&SourceKind::FactorReturns],
        AttributionSourceEvidence::Issue {
            reason: SourceIssue::Missing,
            ..
        }
    ));
}

#[test]
fn inapplicable_model_keeps_its_verified_identity_for_dependent_sources() {
    let context = sample_context();
    let mut request = request();
    let mut reader = Reader::default();
    let fixture = Fixture::new(&context, vec![position("A.X", "600")], "400", "1065");
    let owner = fixture.owner(&[]);
    let timing = OpeningTiming {
        acquired_at: Some(moment(11)),
        ..opening_timing()
    };
    request.sources.factor_model = Some(source(
        &mut reader,
        &context,
        &request.cutoff,
        SourceKind::FactorModel,
        SourceFacts::FactorModel(Box::new(factor_model(&context, timing))),
    ));
    for (version, row_version, unit, publisher, expected) in [
        ("v1", "v1", "beta", "frozen-source", SourceIssue::Missing),
        ("v2", "v2", "beta", "frozen-source", SourceIssue::Mismatch),
        ("v1", "v2", "beta", "frozen-source", SourceIssue::Mismatch),
        (
            "v1",
            "v1",
            "other-unit",
            "frozen-source",
            SourceIssue::Mismatch,
        ),
        ("v1", "v1", "beta", "other-publisher", SourceIssue::Mismatch),
    ] {
        let mut exposure = source(
            &mut reader,
            &context,
            &request.cutoff,
            SourceKind::FactorExposures,
            SourceFacts::FactorExposures(factor_delivery(
                version,
                vec![FactorExposureFact {
                    model_id: "model".into(),
                    model_version: row_version.into(),
                    instrument: "A.X".parse().unwrap(),
                    factor_id: "factor".into(),
                    exposure_unit: unit.into(),
                    source_ref: "factor-exposure".into(),
                    timing: opening_timing(),
                    value: decimal("2"),
                }],
            )),
        );
        let mut realized = source(
            &mut reader,
            &context,
            &request.cutoff,
            SourceKind::FactorReturns,
            SourceFacts::FactorReturns(factor_delivery(
                version,
                vec![FactorReturnFact {
                    model_id: "model".into(),
                    model_version: row_version.into(),
                    factor_id: "factor".into(),
                    exposure_unit: unit.into(),
                    source_ref: "factor-return".into(),
                    known_at: moment(21),
                    acquired_at: Some(moment(22)),
                    unit: onlyalpha_analytics::AttributionFactorReturnUnit::DecimalSimpleReturn,
                    value: decimal(".03"),
                }],
            )),
        );
        for pin in [&mut exposure, &mut realized] {
            let Some(Ok(Some(snapshot))) = reader.0.get_mut(&pin.kind) else {
                panic!("missing factor source fixture");
            };
            snapshot.binding.source_id = publisher.into();
            pin.source_id = publisher.into();
            pin.content_sha256 = snapshot.content_sha256();
        }
        request.sources.factor_exposures = Some(exposure);
        request.sources.factor_returns = Some(realized);
        let report = assemble(&context, &request, &reader, &owner).unwrap();
        assert_eq!(
            report.absolute_factor,
            AttributionView::SourceIssue(SourceIssue::InapplicableAtOpening)
        );
        assert!(matches!(
            report.sources[&SourceKind::FactorModel],
            AttributionSourceEvidence::Issue {
                reason: SourceIssue::InapplicableAtOpening,
                ..
            }
        ));
        for kind in [SourceKind::FactorExposures, SourceKind::FactorReturns] {
            assert!(matches!(
                report.sources[&kind],
                AttributionSourceEvidence::Issue { reason, .. } if reason == expected
            ));
        }
    }
}

#[test]
fn empty_factor_deliveries_retain_their_model_identity() {
    let context = sample_context();
    let mut request = request();
    let mut reader = Reader::default();
    let fixture = Fixture::new(&context, vec![position("A.X", "600")], "400", "1065");
    let owner = fixture.owner(&[]);
    for acquired_at in [7, 11] {
        let timing = OpeningTiming {
            acquired_at: Some(moment(acquired_at)),
            ..opening_timing()
        };
        request.sources.factor_model = Some(source(
            &mut reader,
            &context,
            &request.cutoff,
            SourceKind::FactorModel,
            SourceFacts::FactorModel(Box::new(factor_model(&context, timing))),
        ));
        let mut matching_digests = None;
        for (model_id, version, issue) in [
            ("model", "v1", None),
            ("model", "v2", Some(SourceIssue::Mismatch)),
            ("other-model", "v1", Some(SourceIssue::Mismatch)),
            ("", "v1", Some(SourceIssue::Invalid)),
        ] {
            let exposure = source(
                &mut reader,
                &context,
                &request.cutoff,
                SourceKind::FactorExposures,
                SourceFacts::FactorExposures(FactorDelivery {
                    model_id: model_id.into(),
                    model_version: version.into(),
                    rows: Vec::new(),
                }),
            );
            let realized = source(
                &mut reader,
                &context,
                &request.cutoff,
                SourceKind::FactorReturns,
                SourceFacts::FactorReturns(FactorDelivery {
                    model_id: model_id.into(),
                    model_version: version.into(),
                    rows: Vec::new(),
                }),
            );
            if let Some((exposure_digest, return_digest)) = &matching_digests {
                assert_ne!(&exposure.content_sha256, exposure_digest);
                assert_ne!(&realized.content_sha256, return_digest);
            } else {
                matching_digests = Some((
                    exposure.content_sha256.clone(),
                    realized.content_sha256.clone(),
                ));
            }
            request.sources.factor_exposures = Some(exposure.clone());
            request.sources.factor_returns = Some(realized.clone());
            let report = assemble(&context, &request, &reader, &owner).unwrap();
            for pin in [exposure, realized] {
                let kind = pin.kind;
                let evidence = match issue.or((acquired_at > 10).then_some(SourceIssue::Missing)) {
                    Some(reason) => AttributionSourceEvidence::Issue {
                        selection: Some(pin),
                        reason,
                    },
                    None => AttributionSourceEvidence::Omitted {
                        selection: pin,
                        rows: Vec::new(),
                    },
                };
                assert_eq!(report.sources[&kind], evidence);
            }
        }
    }
}

#[test]
fn model_return_cutoff_preserves_known_exposure_and_completed_account_return() {
    let context = sample_context();
    let mut request = request();
    let mut reader = Reader::default();
    request.sources.asset_returns = Some(source(
        &mut reader,
        &context,
        &request.cutoff,
        SourceKind::AssetReturns,
        SourceFacts::AssetReturns(vec![asset("A.X", ".10")]),
    ));
    request.sources.cash_return = Some(source(
        &mut reader,
        &context,
        &request.cutoff,
        SourceKind::CashReturn,
        SourceFacts::CashReturn(Box::new(cash())),
    ));
    request.sources.factor_model = Some(source(
        &mut reader,
        &context,
        &request.cutoff,
        SourceKind::FactorModel,
        SourceFacts::FactorModel(Box::new(factor_model(&context, opening_timing()))),
    ));
    request.sources.factor_exposures = Some(source(
        &mut reader,
        &context,
        &request.cutoff,
        SourceKind::FactorExposures,
        SourceFacts::FactorExposures(factor_delivery(
            "v1",
            vec![FactorExposureFact {
                model_id: "model".into(),
                model_version: "v1".into(),
                instrument: "A.X".parse().unwrap(),
                factor_id: "factor".into(),
                exposure_unit: "beta".into(),
                source_ref: "exposure".into(),
                timing: opening_timing(),
                value: decimal("2"),
            }],
        )),
    ));
    let mut realized = FactorReturnFact {
        model_id: "model".into(),
        model_version: "v1".into(),
        factor_id: "factor".into(),
        exposure_unit: "beta".into(),
        source_ref: "factor-return".into(),
        known_at: moment(21),
        acquired_at: Some(moment(22)),
        unit: onlyalpha_analytics::AttributionFactorReturnUnit::DecimalSimpleReturn,
        value: decimal(".03"),
    };
    request.sources.factor_returns = Some(source(
        &mut reader,
        &context,
        &request.cutoff,
        SourceKind::FactorReturns,
        SourceFacts::FactorReturns(factor_delivery("v1", vec![realized.clone()])),
    ));
    let fixture = Fixture::new(&context, vec![position("A.X", "600")], "400", "1065");
    let owner = fixture.owner(&[]);
    let report = available(
        assemble(&context, &request, &reader, &owner)
            .unwrap()
            .absolute_factor,
    );
    assert_eq!(report.rows[0].exposure.portfolio, value("1.2"));
    assert_eq!(report.rows[0].contribution.portfolio, value(".036"));
    assert_eq!(report.model_residual.portfolio, value(".024"));
    assert_eq!(
        report.exposures[0].timing.as_ref().unwrap().known_at,
        CycleEventKey {
            unix_nanos: 7,
            sequence: 0
        }
    );
    assert_eq!(
        report.rows[0].factor_return.as_ref().unwrap().known_at,
        CycleEventKey {
            unix_nanos: 22,
            sequence: 0
        }
    );

    let mut unproved_cash = cash();
    unproved_cash.known_at = SourceMoment {
        closing: Some(PhaseProof {
            boundary: "different-terminal-close".into(),
            order: std::cmp::Ordering::Equal,
            source_ref: "cash-at-close".into(),
        }),
        ..moment(context.period.end.key.unix_nanos)
    };
    request.sources.benchmark = Some(source(
        &mut reader,
        &context,
        &request.cutoff,
        SourceKind::Benchmark,
        SourceFacts::Benchmark(Box::new(BenchmarkSnapshot {
            benchmark_id: "benchmark".into(),
            version: "v1".into(),
            total_value: decimal("1000"),
            positions: vec![position("A.X", "600")],
            cash_value: Some(decimal("400")),
            cash_return: Some(unproved_cash),
            timing: opening_timing(),
            coverage_ref: Some("benchmark-complete".into()),
            reference_returns: Vec::new(),
        })),
    ));
    let report = assemble(&context, &request, &reader, &owner).unwrap();
    let holdings = available(report.relative_holdings);
    assert_eq!(holdings.benchmark_cash_issue, Some(SourceIssue::Mismatch));
    let benchmark = holdings.report.benchmark.unwrap();
    assert_eq!(benchmark.cash_weight, value(".4"));
    assert_eq!(benchmark.assets[0].contribution, value(".06"));
    assert_eq!(
        benchmark.holdings_return,
        Metric::Unavailable(UnavailableReason::MissingAttributionReturn)
    );
    let factor = available(report.relative_factor);
    assert_eq!(factor.rows[0].exposure.benchmark, value("1.2"));
    assert_eq!(factor.rows[0].exposure.active, value("0"));

    let mut benchmark = reader.0[&SourceKind::Benchmark]
        .clone()
        .unwrap()
        .unwrap()
        .facts;
    let SourceFacts::Benchmark(ref mut snapshot) = benchmark else {
        unreachable!()
    };
    let mut large_cash_return = cash();
    large_cash_return.value = decimal("1e17");
    snapshot.cash_return = Some(large_cash_return);
    request.sources.benchmark = Some(source(
        &mut reader,
        &context,
        &request.cutoff,
        SourceKind::Benchmark,
        benchmark,
    ));
    let report = assemble(&context, &request, &reader, &owner).unwrap();
    let relative_holdings = available(report.relative_holdings);
    assert_eq!(relative_holdings.benchmark_cash_issue, None);
    let benchmark = relative_holdings.report.benchmark.unwrap();
    assert_eq!(benchmark.cash_weight, value(".4"));
    assert_eq!(benchmark.assets[0].contribution, value(".06"));
    assert_eq!(
        benchmark.cash_contribution,
        Metric::Unavailable(UnavailableReason::AttributionOutputOutOfRange)
    );
    let factor = available(report.relative_factor);
    assert_eq!(factor.rows[0].exposure.benchmark, value("1.2"));
    assert_eq!(factor.rows[0].exposure.active, value("0"));
    assert_eq!(factor.static_return.portfolio, value(".06"));
    assert_eq!(
        factor.static_return.benchmark,
        Metric::Unavailable(UnavailableReason::AttributionOutputOutOfRange)
    );
    assert_eq!(
        factor.model_residual.benchmark,
        Metric::Unavailable(UnavailableReason::AttributionOutputOutOfRange)
    );
    request.sources.benchmark = None;

    realized.known_at = moment(31);
    realized.acquired_at = Some(moment(32));
    request.sources.factor_returns = Some(source(
        &mut reader,
        &context,
        &request.cutoff,
        SourceKind::FactorReturns,
        SourceFacts::FactorReturns(factor_delivery("v1", vec![realized])),
    ));
    let report = assemble(&context, &request, &reader, &owner).unwrap();
    let AttributionSourceEvidence::Omitted { rows, .. } =
        &report.sources[&SourceKind::FactorReturns]
    else {
        panic!("missing cutoff disposition")
    };
    assert_eq!(rows[0].reason, SourceIssue::OutsideCutoff);
    assert_eq!(
        report.absolute_holdings.report.actual.actual_return,
        value(".065")
    );
    assert_eq!(
        report.relative_factor,
        AttributionView::SourceIssue(SourceIssue::Unselected)
    );
    let factor = available(report.absolute_factor);
    assert_eq!(factor.rows[0].exposure.portfolio, value("1.2"));
    assert_eq!(
        factor.rows[0].contribution.portfolio,
        Metric::Unavailable(UnavailableReason::MissingAttributionFactorReturn)
    );

    let mut exposures = reader.0[&SourceKind::FactorExposures]
        .clone()
        .unwrap()
        .unwrap()
        .facts;
    let SourceFacts::FactorExposures(ref mut delivery) = exposures else {
        unreachable!()
    };
    delivery.rows[0].timing.known_at = moment(context.period.start.key.unix_nanos);
    delivery.rows[0].timing.acquired_at = Some(moment(context.period.start.key.unix_nanos));
    request.sources.factor_exposures = Some(source(
        &mut reader,
        &context,
        &request.cutoff,
        SourceKind::FactorExposures,
        exposures,
    ));
    let report = assemble(&context, &request, &reader, &owner).unwrap();
    let AttributionSourceEvidence::Omitted { rows, .. } =
        &report.sources[&SourceKind::FactorExposures]
    else {
        panic!("missing phase disposition")
    };
    assert_eq!(rows[0].reason, SourceIssue::UnprovedPhase);
    let factor = available(report.absolute_factor);
    assert!(factor.exposures.is_empty());
    assert_eq!(
        factor.rows[0].exposure.portfolio,
        Metric::Unavailable(UnavailableReason::MissingAttributionExposure)
    );
}

#[test]
fn report_cutoff_is_validated_without_external_selections() {
    let context = sample_context();
    let fixture = Fixture::new(&context, Vec::new(), "1000", "1000");
    let reader = Reader::default();
    let mut request = request();
    for cutoff_id in [
        " trailing",
        context.period.start.identity.as_str(),
        context.period.end.identity.as_str(),
    ] {
        request.cutoff.identity = cutoff_id.into();
        assert!(matches!(
            assemble(&context, &request, &reader, &fixture.owner(&[])),
            Err(BacktestAttributionError::InvalidCutoff)
        ));
    }
    request.cutoff.unix_nanos = context.period.end.key.unix_nanos;
    assert!(assemble(&context, &request, &reader, &fixture.owner(&[])).is_ok());
    request.cutoff.identity = "distinct-same-nanosecond-cutoff".into();
    assert!(matches!(
        assemble(&context, &request, &reader, &fixture.owner(&[])),
        Err(BacktestAttributionError::CutoffIssue(
            SourceIssue::UnprovedPhase
        ))
    ));
    request.cutoff.closing = Some(PhaseProof {
        boundary: context.period.end.identity.clone(),
        order: std::cmp::Ordering::Greater,
        source_ref: "verified-report-cutoff-order".into(),
    });
    assert!(assemble(&context, &request, &reader, &fixture.owner(&[])).is_ok());
}

#[test]
fn rejects_a_wrong_common_scope_and_preserves_net_return_with_unproved_total_return() {
    let context = sample_context();
    let mut request = request();
    let mut reader = Reader::default();
    let fixture = Fixture::new(&context, vec![position("A.X", "600")], "400", "1065");
    let owner = fixture.owner(&[]);
    let mut raw = asset("A.X", ".10");
    raw.basis = AssetReturnBasis::PriceReturn;
    request.sources.asset_returns = Some(source(
        &mut reader,
        &context,
        &request.cutoff,
        SourceKind::AssetReturns,
        SourceFacts::AssetReturns(vec![raw.clone()]),
    ));
    let report = assemble(&context, &request, &reader, &owner).unwrap();
    assert_eq!(
        report.absolute_holdings.report.actual.actual_return,
        value(".065")
    );
    assert_eq!(
        report.absolute_holdings.report.portfolio.holdings_return,
        Metric::Unavailable(UnavailableReason::MissingAttributionReturn)
    );
    assert!(matches!(
        report.sources[&SourceKind::AssetReturns],
        AttributionSourceEvidence::Issue {
            reason: SourceIssue::Invalid,
            ..
        }
    ));

    let mut wrong = context.clone();
    wrong.portfolio.portfolio_id = "another-account".into();
    source(
        &mut reader,
        &wrong,
        &request.cutoff,
        SourceKind::AssetReturns,
        SourceFacts::AssetReturns(vec![raw]),
    );
    assert!(matches!(
        assemble(&context, &request, &reader, &owner),
        Err(BacktestAttributionError::SourceContextMismatch(
            SourceKind::AssetReturns
        ))
    ));
}
