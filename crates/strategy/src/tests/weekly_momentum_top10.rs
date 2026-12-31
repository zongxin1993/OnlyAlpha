use crate::{
    callback::{
        AccountSummary, CallbackStrategy, Candidate, DecisionTime, MissingFactor,
        NativePortfolioEntry, NativePortfolioRegistry, OpenOrder, OpenOrderStatus,
        PortfolioContext, PortfolioDecision, PortfolioStrategy, StrategyError, StrategyFactor,
        StrategyFactors, StrategyParameter, StrategyResult, StrategySchedule, StrategyUniverse,
    },
    definition::{FactorBinding, StrategyDefinition, StrategyInputBinding},
    record::content_fingerprint,
    weekly_momentum_top10::WeeklyMomentumTop10,
};
use onlyalpha_domain::{
    enums::OnlyOrderSide, numeric::OnlyDecimal, strategy::ReadonlyPosition, time::OnlyTimestamp,
};
use std::collections::BTreeMap;

struct OtherPortfolio;

impl PortfolioStrategy for OtherPortfolio {
    const ENTRY_POINT: &'static str = "other_portfolio";
    const INSTANCE: Self = Self;
    const FACTORS: &'static [&'static str] = WeeklyMomentumTop10::FACTORS;

    fn on_rebalance(&self, _: &PortfolioContext<'_>) -> StrategyResult<PortfolioDecision> {
        PortfolioDecision::hold("测试另一入口")
    }
}

#[test]
fn native_portfolio_load_checks_artifact_entry_schedule_and_factors() {
    static ENTRIES: [NativePortfolioEntry; 2] = [
        NativePortfolioEntry::of::<WeeklyMomentumTop10>(),
        NativePortfolioEntry::of::<OtherPortfolio>(),
    ];
    let executable = std::fs::read(std::env::current_exe().unwrap()).unwrap();
    let executable_sha256 = content_fingerprint(&executable);
    let registry = NativePortfolioRegistry::install(&executable_sha256, &ENTRIES).unwrap();
    let name = WeeklyMomentumTop10::ENTRY_POINT;
    let manifest = registry.artifact_manifest(name).unwrap();
    let artifact = content_fingerprint(&manifest);
    let definition = |artifact, schedule, factor: &str| {
        StrategyDefinition::new(
            schedule,
            artifact,
            BTreeMap::from([(
                factor.into(),
                FactorBinding {
                    revision: content_fingerprint(b"momentum revision"),
                    expression_sha256: content_fingerprint(b"Delta($close,1)"),
                },
            )]),
            BTreeMap::new(),
            StrategyInputBinding {
                universe_sha256: content_fingerprint(b"universe"),
                bar_semantic_sha256: content_fingerprint(b"bar"),
                calendar_version: content_fingerprint(b"calendar"),
                visibility_policy_sha256: content_fingerprint(b"visibility"),
            },
        )
        .unwrap()
    };
    let schedule = StrategySchedule::PortfolioWeeklyClose;
    let original = definition(artifact.clone(), schedule, "momentum");
    let loaded = registry.load(name, original.clone()).unwrap();
    assert_eq!(loaded.definition(), &original);
    assert_eq!(
        loaded.execution_fingerprint(),
        registry
            .load(name, original.clone())
            .unwrap()
            .execution_fingerprint()
    );

    let declaration =
        StrategyError::InvalidDefinition("artifact declaration does not match the definition");
    for (entry, def, expected) in [
        (
            name,
            definition(content_fingerprint(b"other artifact"), schedule, "momentum"),
            StrategyError::ArtifactMismatch,
        ),
        (
            OtherPortfolio::ENTRY_POINT,
            original,
            StrategyError::ArtifactMismatch,
        ),
        (
            name,
            definition(
                artifact.clone(),
                StrategySchedule::InstrumentBarClose,
                "momentum",
            ),
            declaration.clone(),
        ),
        (name, definition(artifact, schedule, "close"), declaration),
    ] {
        assert_eq!(registry.load(entry, def).err(), Some(expected));
    }
}

#[test]
fn weekly_momentum_holds_on_unfinished_orders_and_rejects_invalid_scores() {
    let universe = |alias: &str, invalid_score: bool| {
        StrategyUniverse::new(
            [alias.into()],
            (0..10)
                .map(|index| Candidate {
                    instrument: format!("M{index}.X").parse().unwrap(),
                    factors: StrategyFactors::new(BTreeMap::from([(
                        alias.into(),
                        StrategyFactor::Value(
                            if invalid_score && index == 9 {
                                "1e28"
                            } else {
                                "1"
                            }
                            .parse()
                            .unwrap(),
                        ),
                    )])),
                })
                .collect(),
        )
        .unwrap()
    };
    let params = BTreeMap::new();
    let decision = rebalance(
        &universe("momentum", false),
        &[],
        &[unresolved_order()],
        &params,
    )
    .unwrap();
    assert!(decision.weights().is_none());
    assert_eq!(decision.reason(), "存在未完结订单");
    assert!(matches!(
        rebalance(&universe("momentum", true), &[], &[], &params),
        Err(StrategyError::Callback(_))
    ));
    assert_eq!(
        rebalance(&universe("close", false), &[], &[], &params),
        Err(StrategyError::UndeclaredFactor("momentum".into()))
    );
}

#[test]
fn weekly_momentum_rejects_invalid_dropout_limits_before_handling_open_orders() {
    let universe = momentum_universe(Some(StrategyFactor::Value("1".parse().unwrap())));
    let orders = [unresolved_order()];
    for invalid in [
        StrategyParameter::Integer(-1),
        StrategyParameter::Integer(11),
        StrategyParameter::Decimal("2".parse().unwrap()),
    ] {
        let params = BTreeMap::from([("max_replacements".into(), invalid)]);
        assert!(matches!(
            rebalance(&universe, &[], &orders, &params),
            Err(StrategyError::InvalidInput(_))
        ));
    }
    let params = BTreeMap::from([("max_replacements".into(), StrategyParameter::Integer(10))]);
    let decision = rebalance(&universe, &[], &orders, &params).unwrap();
    assert!(decision.weights().is_none());
    assert_eq!(decision.reason(), "存在未完结订单");
}

#[test]
fn weekly_momentum_dropout_holds_when_a_position_is_absent_or_unscored() {
    let positions = [position("J.X", "10")];
    let params = BTreeMap::from([("max_replacements".into(), StrategyParameter::Integer(2))]);
    for held_score in [None, Some(StrategyFactor::Missing(MissingFactor::Warmup))] {
        let universe = momentum_universe(held_score);
        let top_k = rebalance(&universe, &positions, &[], &BTreeMap::new()).unwrap();
        assert_eq!(top_k.weights().unwrap().len(), 10);
        let dropout = rebalance(&universe, &positions, &[], &params).unwrap();
        assert!(dropout.weights().is_none());
    }
}

#[test]
fn weekly_momentum_dropout_returns_ten_equal_targets_with_limited_replacements() {
    let universe = momentum_universe(Some(StrategyFactor::Value("1".parse().unwrap())));
    let mut positions = [
        "A.X", "B.X", "C.X", "D.X", "E.X", "F.X", "G.X", "H.X", "I.X", "J.X",
    ]
    .map(|id| position(id, "10"))
    .to_vec();
    positions.push(position("M.X", "0"));
    let tenth = "0.10".parse::<OnlyDecimal>().unwrap();
    for (params, expected) in [
        (
            BTreeMap::new(),
            [
                "A.X", "B.X", "C.X", "D.X", "E.X", "F.X", "G.X", "H.X", "K.X", "L.X",
            ],
        ),
        (
            BTreeMap::from([("max_replacements".into(), StrategyParameter::Integer(0))]),
            [
                "A.X", "B.X", "C.X", "D.X", "E.X", "F.X", "G.X", "H.X", "I.X", "J.X",
            ],
        ),
        (
            BTreeMap::from([("max_replacements".into(), StrategyParameter::Integer(1))]),
            [
                "A.X", "B.X", "C.X", "D.X", "E.X", "F.X", "G.X", "H.X", "I.X", "K.X",
            ],
        ),
        (
            BTreeMap::from([("max_replacements".into(), StrategyParameter::Integer(2))]),
            [
                "A.X", "B.X", "C.X", "D.X", "E.X", "F.X", "G.X", "H.X", "K.X", "L.X",
            ],
        ),
    ] {
        let decision = rebalance(&universe, &positions, &[], &params).unwrap();
        let targets = decision.weights().unwrap();
        assert!(targets.iter().all(|target| target.weight == tenth));
        assert!(
            targets
                .iter()
                .map(|target| target.instrument.to_string())
                .eq(expected)
        );
    }
}

fn rebalance(
    universe: &StrategyUniverse,
    positions: &[ReadonlyPosition],
    open_orders: &[OpenOrder],
    params: &BTreeMap<String, StrategyParameter>,
) -> StrategyResult<PortfolioDecision> {
    let time = OnlyTimestamp::from_unix_nanos(0.into());
    let equity = "10000".parse().unwrap();
    WeeklyMomentumTop10.on_rebalance(&PortfolioContext {
        time: DecisionTime {
            as_of: &time,
            visible_until: &time,
            calendar_version: "calendar",
        },
        universe,
        positions,
        open_orders,
        allocatable_equity: &equity,
        account: AccountSummary {
            timestamp: &time,
            cash_available: &equity,
            total_equity: &equity,
        },
        params,
    })
}

fn unresolved_order() -> OpenOrder {
    OpenOrder {
        request_id: "previous".parse().unwrap(),
        instrument: "M0.X".parse().unwrap(),
        side: OnlyOrderSide::Buy,
        reduces_exposure: false,
        status: OpenOrderStatus::Unknown,
        filled_quantity: "0".parse().unwrap(),
        remaining_quantity: None,
    }
}

fn position(id: &str, quantity: &str) -> ReadonlyPosition {
    ReadonlyPosition::new(id.parse().unwrap(), quantity.parse().unwrap(), None).unwrap()
}

fn momentum_universe(j_score: Option<StrategyFactor>) -> StrategyUniverse {
    let mut rows: Vec<_> = [
        "A.X", "B.X", "C.X", "D.X", "E.X", "F.X", "G.X", "H.X", "I.X",
    ]
    .into_iter()
    .map(|id| (id, StrategyFactor::Value("5".parse().unwrap())))
    .collect();
    rows.extend([
        ("K.X", StrategyFactor::Value("9".parse().unwrap())),
        ("L.X", StrategyFactor::Value("8".parse().unwrap())),
    ]);
    rows.extend(j_score.map(|score| ("J.X", score)));
    StrategyUniverse::new(
        ["momentum".into()],
        rows.into_iter()
            .map(|(id, score)| Candidate {
                instrument: id.parse().unwrap(),
                factors: StrategyFactors::new(BTreeMap::from([("momentum".into(), score)])),
            })
            .collect(),
    )
    .unwrap()
}
