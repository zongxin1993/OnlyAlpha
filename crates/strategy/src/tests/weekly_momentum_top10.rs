use crate::{
    callback::{
        AccountSummary, CallbackStrategy, Candidate, DecisionTime, NativePortfolioEntry,
        NativePortfolioRegistry, OpenOrder, OpenOrderStatus, PortfolioContext, PortfolioDecision,
        PortfolioStrategy, StrategyError, StrategyFactor, StrategyFactors, StrategyResult,
        StrategySchedule, StrategyUniverse,
    },
    definition::{FactorBinding, StrategyDefinition, StrategyInputBinding},
    record::content_fingerprint,
    weekly_momentum_top10::WeeklyMomentumTop10,
};
use onlyalpha_domain::{enums::OnlyOrderSide, time::OnlyTimestamp};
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
    let time = OnlyTimestamp::from_unix_nanos(0.into());
    let equity = "10000".parse().unwrap();
    let params = BTreeMap::new();
    let order = OpenOrder {
        request_id: "previous".parse().unwrap(),
        instrument: "M0.X".parse().unwrap(),
        side: OnlyOrderSide::Buy,
        status: OpenOrderStatus::Unknown,
        filled_quantity: "0".parse().unwrap(),
        remaining_quantity: None,
    };
    let rebalance = |universe: &StrategyUniverse, open_orders: &[OpenOrder]| {
        WeeklyMomentumTop10.on_rebalance(&PortfolioContext {
            time: DecisionTime {
                as_of: &time,
                visible_until: &time,
                calendar_version: "calendar",
            },
            universe,
            positions: &[],
            open_orders,
            allocatable_equity: &equity,
            account: AccountSummary {
                timestamp: &time,
                cash_available: &equity,
                total_equity: &equity,
            },
            params: &params,
        })
    };
    let decision = rebalance(&universe("momentum", false), &[order]).unwrap();
    assert!(decision.weights().is_none());
    assert_eq!(decision.reason(), "存在未完结订单");
    assert!(matches!(
        rebalance(&universe("momentum", true), &[]),
        Err(StrategyError::Callback(_))
    ));
    assert_eq!(
        rebalance(&universe("close", false), &[]),
        Err(StrategyError::UndeclaredFactor("momentum".into()))
    );
}
