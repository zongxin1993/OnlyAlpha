use super::*;
use onlyalpha_analytics::{ExcursionCoverage, TradeOutcomeCounts, UnavailableReason};
use onlyalpha_domain::{numeric::OnlyDecimal, time::OnlyUtcDateTime};
use onlyalpha_runtime::trading::backtest::VerifiedBacktestPositionCycles;

const DAY: &str = "2025-01-06";
const MINUTE_NANOS: u128 = 60_000_000_000;
const FILL_FEES: [(&str, &str, &str, &str); 4] = [
    ("BUY", "100.00", "2.00", "0.00"),
    ("SELL", "110.00", "1.00", "0.50"),
    ("SELL", "95.00", "1.00", "0.00"),
    ("BUY", "50.00", "0.50", "0.00"),
];

struct ScheduledTargets {
    definition: StrategyDefinition,
    targets: Vec<(OnlyTimestamp, OnlyDecimal)>,
    calls: AtomicUsize,
}

impl CallbackStrategy for ScheduledTargets {
    fn definition(&self) -> &StrategyDefinition {
        &self.definition
    }

    fn execution_fingerprint(&self) -> &str {
        CALLBACK_ARTIFACT
    }

    fn on_bar(&self, context: &InstrumentContext<'_>) -> StrategyResult<InstrumentDecision> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        match self.targets.iter().find(|(at, _)| at == context.time.as_of) {
            Some((_, target)) => InstrumentDecision::target_quantity(target.clone(), "test target"),
            None => InstrumentDecision::hold("unchanged allocation"),
        }
    }

    fn on_rebalance(&self, _: &PortfolioContext<'_>) -> StrategyResult<PortfolioDecision> {
        unreachable!("instrument callback only")
    }
}

#[derive(Clone)]
struct CycleFeePolicy(FixedFeePolicy);

impl NextOpenPolicy for CycleFeePolicy {
    fn binding(&self) -> Value {
        self.0.binding()
    }

    fn analytical_entry_quote(
        &self,
        price: &OnlyPrice,
        quantity: &OnlyQuantity,
        context: &Value,
    ) -> Result<Value, Error> {
        self.0.analytical_entry_quote(price, quantity, context)
    }

    fn admission(&self, order: &Value, price: &OnlyPrice, context: &Value) -> Result<Value, Error> {
        self.0.admission(order, price, context)
    }

    fn fill(
        &self,
        order: &Value,
        price: &OnlyPrice,
        quantity: &OnlyQuantity,
        context: &Value,
    ) -> Result<Value, Error> {
        let (charges, rebates) = FILL_FEES
            .iter()
            .find(|(side, open, _, _)| {
                order["side"] == *side && *price.value() == open.parse::<OnlyDecimal>().unwrap()
            })
            .map_or(("0.00", "0.00"), |(_, _, charges, rebates)| {
                (*charges, *rebates)
            });
        let mut fill = self.0.fill(order, price, quantity, context)?;
        fill["charge_target"] = json!(charges);
        fill["rebate_target"] = json!(rebates);
        Ok(fill)
    }
}

fn timestamp(day: &str, time: &str) -> OnlyTimestamp {
    OnlyTimestamp::from_datetime(
        format!("{day}T{time}:00Z")
            .parse::<OnlyUtcDateTime>()
            .unwrap(),
    )
}

fn ns(time: &str) -> i128 {
    ns_on(DAY, time)
}

fn ns_on(day: &str, time: &str) -> i128 {
    timestamp(day, time).to_unix_nanos().try_into().unwrap()
}

fn metric(value: &str) -> Metric<OnlyDecimal> {
    Metric::Value(value.parse().unwrap())
}

type RecordedBar<'a> = (&'a str, &'a str, [&'a str; 4]);
type ScheduledTarget<'a> = (&'a str, &'a str);
type RecordedDay<'a> = (&'a str, &'a [RecordedBar<'a>], &'a [ScheduledTarget<'a>]);

fn replay(
    bars: &[RecordedBar<'_>],
    targets: &[ScheduledTarget<'_>],
    lunch_break: bool,
    inspect: impl FnOnce(&CompletedCallbackBacktest, &AtomicUsize),
) {
    let sessions: &[(&str, &str, &str)] = if lunch_break {
        &[
            ("09:30:00", "11:30:00", "REGULAR"),
            ("13:00:00", "15:00:00", "REGULAR"),
        ]
    } else {
        &[("09:30:00", "15:00:00", "REGULAR")]
    };
    replay_days(&[(DAY, bars, targets)], sessions, inspect);
}

fn replay_days(
    days: &[RecordedDay<'_>],
    sessions: &[(&str, &str, &str)],
    inspect: impl FnOnce(&CompletedCallbackBacktest, &AtomicUsize),
) {
    let instrument = replay_instrument(ReplayCuts::Intraday);
    let fixture = settlement_fixture();
    let mut calendar = fixture["calendar"].clone();
    calendar["calendar_id"]["value"] = json!("position-cycle-test-calendar");
    calendar["venue_id"]["value"] = json!("X");
    calendar["effective_from"] = json!("2025-01-01");
    calendar["effective_to"] = json!("2026-01-01");
    calendar["holidays"] = json!([]);
    calendar["sessions"] = Value::Array(
        sessions
            .iter()
            .map(|(open, close, kind)| {
                let mut session = fixture["calendar"]["sessions"][0].clone();
                session["name"] = json!(format!("{kind}-{open}"));
                session["opens_at"] = json!(open);
                session["closes_at"] = json!(close);
                session["session_type"] = json!(kind);
                session
            })
            .collect(),
    );
    let calendar = OnlyTradingCalendar::from_record(&calendar).unwrap();
    let sample_start = timestamp(days[0].0, days[0].1[1].0);
    let bars = days
        .iter()
        .flat_map(|&(day, bars, _)| {
            let instrument = &instrument;
            bars.iter()
                .map(move |&(start, end, ohlc)| minute_bar(instrument, day, start, end, ohlc))
        })
        .collect();
    let replay = frozen_replay(bars, &sample_start);
    let strategy = ScheduledTargets {
        definition: StrategyDefinition::new(
            StrategySchedule::InstrumentBarClose,
            onlyalpha_execution::digest(json!(days).to_string().as_bytes()),
            Default::default(),
            Default::default(),
            replay.strategy_input(&calendar).unwrap(),
        )
        .unwrap(),
        targets: days
            .iter()
            .flat_map(|&(day, _, targets)| {
                targets
                    .iter()
                    .map(move |&(at, target)| (timestamp(day, at), target.parse().unwrap()))
            })
            .collect(),
        calls: AtomicUsize::new(0),
    };
    let (broker, configuration, cash, quantity) =
        callback_configuration(&instrument, &strategy.definition);
    let policy = CycleFeePolicy(FixedFeePolicy {
        binding: json!({
            "schema_version":1, "kind":"CONTROLLED_POSITION_CYCLE_FEE",
            "configuration":configuration.fingerprint(), "reference_policy":"MODEL_NEXT_OPEN",
            "settlement_policy":fixture["policy"], "fill_fees":FILL_FEES,
        }),
        opening_cash: cash,
    });
    let bound = BoundCallbackBacktest::new(
        &replay,
        &broker,
        configuration,
        &calendar,
        &quantity,
        &"a".repeat(64),
        &strategy,
        &policy,
    )
    .unwrap();
    let mut task = OnlyAlphaRuntime::new()
        .unwrap()
        .backtest_callback(bound.request(&[]).unwrap(), Box::new(policy.clone()))
        .unwrap();
    task.run(|_, _| Ok(())).unwrap();
    let completed = task.finish_with_position_cycles().unwrap();
    assert!(strategy.calls.load(Ordering::Relaxed) > 0);
    inspect(&completed, &strategy.calls);
}

enum SyntheticPriceArchive {
    Recorded(Vec<PositionCyclePriceEvidence>),
    UnprovedCoverage(Box<PositionCyclePriceEvidence>),
    Unreadable,
}

fn price_pin() -> PositionCyclePricePin {
    PositionCyclePricePin {
        source_ref: "synthetic-raw-market-and-corporate-actions-archive".into(),
        revision: "synthetic-revision-1".into(),
        sha256: onlyalpha_execution::digest(b"controlled no-actions coverage receipt"),
    }
}

fn price_receipt(
    run: &VerifiedBacktestPositionCycles,
    (open_index, opened): (usize, i128),
    (close_index, closed): (usize, i128),
) -> PositionCyclePriceEvidence {
    let pin = price_pin();
    PositionCyclePriceEvidence {
        scope: PositionCyclePriceScope {
            run_fingerprint: run.run_fingerprint().into(),
            input_pin: run.input_pin().into(),
            calendar_fingerprint: run.calendar_fingerprint().into(),
            instrument: run.instrument().clone(),
            currency: run.currency().clone(),
            market_source: run.market_source().into(),
            data_version: run.data_version().into(),
            opened: CycleEventKey {
                unix_nanos: opened,
                sequence: run.fills()[open_index].ordinal,
            },
            closed: CycleEventKey {
                unix_nanos: closed,
                sequence: run.fills()[close_index].ordinal,
            },
        },
        source_ref: pin.source_ref,
        revision: pin.revision,
        sha256: pin.sha256,
    }
}

impl PositionCyclePriceEvidenceReader for SyntheticPriceArchive {
    fn read(
        &self,
        pin: &PositionCyclePricePin,
        scope: &PositionCyclePriceScope,
    ) -> Result<PositionCyclePriceEvidenceRead, SourceReadError> {
        assert_eq!(pin, &price_pin());
        match self {
            Self::Recorded(rows) => Ok(rows
                .iter()
                .find(|receipt| receipt.scope.opened == scope.opened)
                .cloned()
                .map_or(
                    PositionCyclePriceEvidenceRead::Missing,
                    PositionCyclePriceEvidenceRead::Verified,
                )),
            Self::UnprovedCoverage(receipt) => Ok(
                PositionCyclePriceEvidenceRead::UnprovedCoverage(receipt.as_ref().clone()),
            ),
            Self::Unreadable => Err(SourceReadError::Unreadable),
        }
    }
}

#[test]
fn verified_cycles_keep_partial_exits_fees_close_points_and_reopened_books() {
    replay(
        &[
            ("11:26", "11:27", ["500.00"; 4]),
            ("11:27", "11:28", ["500.00"; 4]),
            ("11:28", "11:29", ["100.00", "120.00", "70.00", "95.00"]),
            ("11:29", "11:30", ["110.00", "180.00", "80.00", "112.00"]),
            ("13:00", "13:01", ["95.00"; 4]),
            ("13:01", "13:02", ["50.00", "55.00", "50.00", "55.00"]),
            ("13:02", "13:03", ["50.00"; 4]),
            ("13:03", "13:04", ["60.00", "60.00", "54.00", "54.00"]),
            ("13:04", "13:05", ["60.00"; 4]),
            ("13:05", "13:06", ["70.00"; 4]),
        ],
        &[
            ("11:28", "2"),
            ("11:29", "1"),
            ("11:30", "0"),
            ("13:01", "1"),
            ("13:02", "0"),
            ("13:03", "1"),
            ("13:04", "0"),
            ("13:05", "1"),
        ],
        true,
        |completed, calls| {
            let run = completed.position_cycles().unwrap();
            assert_eq!(run.fills().len(), 8);
            let before = calls.load(Ordering::Relaxed);
            let pin = price_pin();
            let first_receipt = price_receipt(run, (0, ns("11:28")), (2, ns("13:00")));
            let archive = SyntheticPriceArchive::Recorded(vec![
                first_receipt.clone(),
                price_receipt(run, (3, ns("13:01")), (4, ns("13:02"))),
                price_receipt(run, (5, ns("13:03")), (6, ns("13:04"))),
            ]);
            let evidence = Some((&pin, &archive as &dyn PositionCyclePriceEvidenceReader));
            let report =
                analyze_backtest_position_cycles(run, ns("11:29"), ns("13:01"), evidence).unwrap();
            assert_eq!(report.closed_cycles.len(), 1);
            assert_eq!(report.statistics.expectancy, metric("1.5"));
            assert_eq!(
                report.statistics.holding_periods[0].elapsed_nanos,
                92 * MINUTE_NANOS
            );
            let first = &report.closed_cycles[0];
            assert_eq!(first.sample.cycle.opened.unix_nanos, ns("11:28"));
            assert_eq!(first.sample.cycle.closed.unix_nanos, ns("13:00"));
            assert_eq!(first.sample.gross_realized_pnl, Some("5".parse().unwrap()));
            assert_eq!(first.sample.charges, Some("4".parse().unwrap()));
            assert_eq!(first.sample.rebates, Some("0.5".parse().unwrap()));
            assert_eq!(first.price_evidence.as_ref().unwrap(), &first_receipt);
            assert_eq!(first.excursion.observation_count, 2);
            assert_eq!(
                first.excursion.path.as_ref().unwrap().coverage,
                ExcursionCoverage::Verified
            );
            assert_eq!(first.excursion.mae, metric("-10"));
            assert_eq!(first.excursion.mfe, metric("22"));
            assert_eq!(
                analyze_backtest_position_cycles(run, ns("11:29"), ns("13:01"), evidence).unwrap(),
                report,
            );

            let excluded =
                analyze_backtest_position_cycles(run, ns("11:29"), ns("13:00"), evidence).unwrap();
            assert!(excluded.closed_cycles.is_empty());
            assert_eq!(
                excluded.statistics.expectancy,
                Metric::Unavailable(UnavailableReason::EmptySample)
            );

            let all =
                analyze_backtest_position_cycles(run, ns("11:27"), ns("13:06"), evidence).unwrap();
            assert_eq!(all.closed_cycles.len(), 3);
            assert_eq!(
                all.closed_cycles[1].sample.gross_realized_pnl,
                Some("0".parse().unwrap())
            );
            assert_eq!(
                all.closed_cycles[1].sample.charges,
                Some("0.5".parse().unwrap())
            );
            assert_eq!(
                all.closed_cycles[1].sample.rebates,
                Some("0".parse().unwrap())
            );
            assert_eq!(
                all.closed_cycles[2].sample.gross_realized_pnl,
                Some("0".parse().unwrap())
            );
            assert_eq!(
                all.closed_cycles[2].sample.charges,
                Some("0".parse().unwrap())
            );
            assert_eq!(
                all.closed_cycles[2].sample.rebates,
                Some("0".parse().unwrap())
            );
            assert_eq!(
                all.statistics.outcomes,
                Metric::Value(TradeOutcomeCounts {
                    winning: 1,
                    losing: 1,
                    break_even: 1
                })
            );
            assert_eq!(all.closed_cycles[1].excursion.observation_count, 1);
            assert_eq!(all.closed_cycles[1].excursion.mfe, metric("5"));
            assert_eq!(all.closed_cycles[2].excursion.observation_count, 1);
            assert_eq!(all.closed_cycles[2].excursion.mae, metric("-6"));
            assert_eq!(all.statistics.win_rate, metric("0.333333333333333333"));
            assert_eq!(all.statistics.profit_factor, metric("3"));
            assert_eq!(all.statistics.expectancy, metric("0.333333333333333333"));
            let open = all.open_cycle.unwrap();
            assert_eq!(open.opened.unix_nanos, ns("13:05"));
            assert_eq!(open.quantity, "1".parse().unwrap());
            assert!(
                all.closed_cycles
                    .iter()
                    .all(|cycle| cycle.sample.cycle.cycle_id != open.cycle_id)
            );

            for (reader, issue) in [
                (None, PositionCyclePriceEvidenceIssue::Unselected),
                (
                    Some(SyntheticPriceArchive::Recorded(Vec::new())),
                    PositionCyclePriceEvidenceIssue::Missing,
                ),
                (
                    Some(SyntheticPriceArchive::Unreadable),
                    PositionCyclePriceEvidenceIssue::Unreadable,
                ),
                (
                    Some(SyntheticPriceArchive::UnprovedCoverage(Box::new(
                        first_receipt.clone(),
                    ))),
                    PositionCyclePriceEvidenceIssue::UnprovedCoverage(Box::new(
                        first_receipt.clone(),
                    )),
                ),
            ] {
                let evidence = reader
                    .as_ref()
                    .map(|reader| (&pin, reader as &dyn PositionCyclePriceEvidenceReader));
                let without_prices =
                    analyze_backtest_position_cycles(run, ns("11:29"), ns("13:01"), evidence)
                        .unwrap();
                assert_eq!(without_prices.statistics, report.statistics);
                let cycle = &without_prices.closed_cycles[0];
                assert_eq!(cycle.sample, first.sample);
                assert_eq!(cycle.price_evidence, Err(issue));
                assert_missing_excursion(cycle);
            }
            let mut wrong_source = first_receipt.clone();
            wrong_source.source_ref = "unrelated-archive".into();
            let mut wrong_scope = first_receipt.clone();
            wrong_scope.scope.closed.unix_nanos -= 1;
            let mut wrong_run = first_receipt;
            wrong_run.scope.run_fingerprint = "e".repeat(64);
            for wrong in [wrong_source, wrong_scope, wrong_run] {
                for reader in [
                    SyntheticPriceArchive::Recorded(vec![wrong.clone()]),
                    SyntheticPriceArchive::UnprovedCoverage(Box::new(wrong)),
                ] {
                    assert!(matches!(
                        analyze_backtest_position_cycles(
                            run,
                            ns("11:29"),
                            ns("13:01"),
                            Some((&pin, &reader))
                        ),
                        Err(AnalyticsError::InvalidInput(
                            "position cycle price evidence mismatch"
                        ))
                    ));
                }
            }
            assert_eq!(calls.load(Ordering::Relaxed), before);
        },
    );
}

fn assert_missing_excursion(cycle: &BacktestClosedPositionCycle) {
    let unavailable = Metric::Unavailable(UnavailableReason::MissingExcursionPath);
    assert_eq!(cycle.excursion.mae, unavailable);
    assert_eq!(cycle.excursion.mfe, unavailable);
}

#[test]
fn missing_bar_before_same_instant_exit_keeps_trades_but_invalidates_excursions() {
    replay(
        &[
            ("11:26", "11:27", ["98.00"; 4]),
            ("11:27", "11:28", ["99.00"; 4]),
            ("11:28", "11:29", ["100.00", "105.00", "90.00", "101.00"]),
            ("11:30", "11:31", ["95.00"; 4]),
        ],
        &[("11:28", "2"), ("11:29", "0")],
        false,
        |completed, _| {
            let run = completed.position_cycles().unwrap();
            assert_eq!(run.fills().len(), 2);
            let archive = SyntheticPriceArchive::Recorded(vec![price_receipt(
                run,
                (0, ns("11:28")),
                (1, ns("11:30")),
            )]);
            let report = analyze_backtest_position_cycles(
                run,
                ns("11:27"),
                ns("11:31"),
                Some((&price_pin(), &archive)),
            )
            .unwrap();
            assert_eq!(report.closed_cycles.len(), 1);
            assert_eq!(report.statistics.expectancy, metric("-13"));
            assert_eq!(
                report.statistics.holding_periods[0].elapsed_nanos,
                2 * MINUTE_NANOS
            );
            let cycle = &report.closed_cycles[0];
            assert_eq!(cycle.sample.cycle.closed.unix_nanos, ns("11:30"));
            assert_eq!(
                cycle.sample.gross_realized_pnl,
                Some("-10".parse().unwrap())
            );
            assert!(cycle.price_evidence.is_ok());
            assert_eq!(cycle.excursion.observation_count, 1);
            assert_eq!(
                cycle.excursion.path.as_ref().unwrap().coverage,
                ExcursionCoverage::Unverified
            );
            assert_missing_excursion(cycle);
        },
    );
}

#[test]
fn absent_trading_day_keeps_trades_but_invalidates_excursions() {
    const WEDNESDAY: &str = "2025-01-08";
    replay_days(
        &[
            (
                DAY,
                &[
                    ("11:26", "11:27", ["98.00"; 4]),
                    ("11:27", "11:28", ["99.00"; 4]),
                    ("11:28", "11:29", ["100.00"; 4]),
                    ("11:29", "11:30", ["102.00"; 4]),
                ],
                &[("11:28", "2"), ("11:30", "0")],
            ),
            (WEDNESDAY, &[("11:26", "11:27", ["95.00"; 4])], &[]),
        ],
        &[("11:26:00", "11:30:00", "REGULAR")],
        |completed, _| {
            let run = completed.position_cycles().unwrap();
            assert_eq!(run.fills().len(), 2);
            let exit = ns_on(WEDNESDAY, "11:26");
            let archive = SyntheticPriceArchive::Recorded(vec![price_receipt(
                run,
                (0, ns("11:28")),
                (1, exit),
            )]);
            let report = analyze_backtest_position_cycles(
                run,
                ns("11:27"),
                ns_on(WEDNESDAY, "11:27"),
                Some((&price_pin(), &archive)),
            )
            .unwrap();
            assert_eq!(report.closed_cycles.len(), 1);
            assert_eq!(report.statistics.expectancy, metric("-13"));
            let cycle = &report.closed_cycles[0];
            assert_eq!(cycle.sample.cycle.closed.unix_nanos, exit);
            assert!(cycle.price_evidence.is_ok());
            assert_eq!(cycle.excursion.observation_count, 2);
            assert_eq!(
                cycle.excursion.path.as_ref().unwrap().coverage,
                ExcursionCoverage::Unverified
            );
            assert_missing_excursion(cycle);
        },
    );
}

#[test]
fn raw_bar_session_conflicting_with_the_frozen_calendar_is_rejected() {
    replay_days(
        &[(
            DAY,
            &[
                ("11:26", "11:27", ["98.00"; 4]),
                ("11:27", "11:28", ["99.00"; 4]),
                ("11:28", "11:29", ["100.00"; 4]),
                ("11:29", "11:30", ["95.00"; 4]),
            ],
            &[("11:28", "2"), ("11:29", "0")],
        )],
        &[("11:26:00", "11:30:00", "CONTINUOUS")],
        |completed, _| {
            let run = completed.position_cycles().unwrap();
            assert_eq!(run.fills().len(), 2);
            let archive = SyntheticPriceArchive::Recorded(vec![price_receipt(
                run,
                (0, ns("11:28")),
                (1, ns("11:29")),
            )]);
            assert!(matches!(
                analyze_backtest_position_cycles(
                    run,
                    ns("11:27"),
                    ns("11:30"),
                    Some((&price_pin(), &archive))
                ),
                Err(AnalyticsError::InvalidInput(
                    "inconsistent verified position cycle"
                ))
            ));
        },
    );
}
