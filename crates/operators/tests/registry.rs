use onlyalpha_operators::algebra::Operator;
use onlyalpha_operators::registry::{
    ExecutionShape, NUMERIC_POLICY, ParameterKind, REGISTRY, SEMANTIC_VERSION, StateCapability,
    TYPE_ID_PREFIX, WarmupRule, all, lookup,
};
use std::collections::BTreeSet;
use std::num::NonZeroUsize;

const EVERY_OPERATOR: &[Operator] = &[
    Operator::SecondOrderFilter,
    Operator::Coalesce,
    Operator::ExactRollingMean,
    Operator::ExponentialFilter,
    Operator::LaggedPercentChange,
    Operator::SignedAccumulation,
    Operator::RequireValid,
    Operator::QuantizeQ12,
    Operator::ExactRollingStd,
    Operator::ExactLinearMean,
    Operator::ExactRollingSum,
    Operator::PartialRollingSum,
    Operator::ContiguousLag,
    Operator::AdaptiveFilter,
    Operator::GaussianWeightedMean,
    Operator::WilderFilter,
    Operator::HilbertPhaseDelta,
    Operator::SinPi,
    Operator::SquareRoot,
    Operator::RollingMinAge,
    Operator::RollingMaxAge,
    Operator::RegressionResidual3,
    Operator::ConditionalBeta,
    Operator::CumProductIf,
    Operator::CrossSectionScale,
    Operator::GroupDemean,
    Operator::RollingProduct,
    Operator::SMA,
    Operator::Pow,
    Operator::Add,
    Operator::Subtract,
    Operator::Multiply,
    Operator::Divide,
    Operator::Abs,
    Operator::Sign,
    Operator::Log,
    Operator::Delay,
    Operator::Delta,
    Operator::RollingMean,
    Operator::RollingSum,
    Operator::RollingStd,
    Operator::RollingVar,
    Operator::RollingMin,
    Operator::RollingMax,
    Operator::RollingCovariance,
    Operator::RollingCorrelation,
    Operator::TSRank,
    Operator::Scale,
    Operator::DecayLinear,
    Operator::Where,
    Operator::RollingSlope,
    Operator::RollingRSquared,
    Operator::RollingResidual,
    Operator::RollingQuantile,
    Operator::RollingArgMax,
    Operator::RollingArgMin,
    Operator::EMA,
    Operator::RMA,
    Operator::CumSum,
    Operator::CrossSectionPercentile,
    Operator::CrossSectionRank,
    Operator::CrossSectionZScore,
    Operator::CrossSectionDemean,
    Operator::CrossSectionCorrelation,
];

#[test]
fn registry_owns_one_row_per_operator_with_unique_identity() {
    assert_eq!(REGISTRY.len(), EVERY_OPERATOR.len());
    assert_eq!(all().len(), EVERY_OPERATOR.len());
    let names = REGISTRY
        .iter()
        .map(|spec| spec.name)
        .collect::<BTreeSet<_>>();
    assert_eq!(names.len(), REGISTRY.len());
    let mut expected = BTreeSet::new();
    for &operator in EVERY_OPERATOR {
        assert!(
            expected.insert(operator.type_id()),
            "重复的算子 {operator:?}"
        );
        assert_eq!(
            REGISTRY
                .iter()
                .filter(|spec| spec.operator == operator)
                .count(),
            1,
            "{operator:?} must have exactly one row"
        );
        assert_eq!(operator.spec().operator, operator);
        assert_eq!(Operator::from_type_id(&operator.type_id()), Some(operator));
    }
}

#[test]
fn canonical_type_ids_require_the_exact_prefix_and_name() {
    assert_eq!(TYPE_ID_PREFIX, "onlyalpha.operator.");
    assert_eq!(SEMANTIC_VERSION, "3");
    assert_eq!(NUMERIC_POLICY, "DECIMAL28_HALF_EVEN_Q12_V1");
    assert_eq!(
        Operator::RollingMean.type_id(),
        "onlyalpha.operator.rolling_mean"
    );
    assert_eq!(
        lookup("onlyalpha.operator.rolling_mean").map(|spec| spec.operator),
        Some(Operator::RollingMean)
    );
    assert!(lookup("rolling_mean").is_none());
    assert!(lookup("onlyalpha.operator.unknown").is_none());
    assert!(lookup("onlyalpha.operator.rolling_mean ").is_none());
    assert!(Operator::from_type_id("onlyalpha.operator.add").is_some());
}

#[test]
fn state_capabilities_follow_shape_and_warmup() {
    let mut stateless = Vec::new();
    for spec in all() {
        if spec.warmup == WarmupRule::Current {
            assert_eq!(spec.state(), StateCapability::Stateless, "{}", spec.name);
            stateless.push(spec.name);
        } else {
            assert_eq!(
                spec.state(),
                StateCapability::Checkpointable,
                "{}",
                spec.name
            );
        }
    }
    stateless.sort_unstable();
    assert_eq!(
        stateless,
        [
            "abs",
            "add",
            "coalesce",
            "cross_section_correlation",
            "cross_section_demean",
            "cross_section_percentile",
            "cross_section_rank",
            "cross_section_scale",
            "cross_section_zscore",
            "divide",
            "group_demean",
            "log",
            "multiply",
            "pow",
            "quantize_q12",
            "require_valid",
            "scale",
            "sign",
            "sin_pi",
            "sqrt",
            "subtract",
            "where"
        ]
    );
}

#[test]
fn minimum_observations_encode_warmup_without_off_by_one_ambiguity() {
    let three = NonZeroUsize::new(3);
    let observations = |operator: Operator| operator.spec().minimum_observations(three);
    assert_eq!(observations(Operator::Add), Some(1));
    assert_eq!(observations(Operator::Scale), Some(1));
    assert_eq!(observations(Operator::Delay), Some(4));
    assert_eq!(observations(Operator::Delta), Some(4));
    assert_eq!(Operator::RegressionResidual3.minimum_period(), 5);
    assert_eq!(Operator::ConditionalBeta.minimum_period(), 2);
    assert_eq!(observations(Operator::RollingMean), Some(3));
    assert_eq!(observations(Operator::RollingCorrelation), Some(3));
    assert_eq!(observations(Operator::DecayLinear), Some(3));
    assert_eq!(
        Operator::RollingMean.spec().minimum_observations(None),
        None
    );
    assert_eq!(Operator::Delay.spec().minimum_observations(None), None);
    assert_eq!(
        Operator::Delay.spec().warmup,
        WarmupRule::Lag,
        "lag operators read a strictly prior observation"
    );
    assert_eq!(Operator::RollingMean.spec().warmup, WarmupRule::Window);
    assert_eq!(Operator::Add.spec().warmup, WarmupRule::Current);
}

#[test]
fn parameter_shape_and_arity_match_the_numeric_kernel() {
    for spec in REGISTRY {
        let needs_period = matches!(
            spec.parameter,
            ParameterKind::Period
                | ParameterKind::PeriodQuantile
                | ParameterKind::PeriodWeight
                | ParameterKind::GaussianWindow
        );
        let period =
            NonZeroUsize::new(3.max(spec.operator.minimum_period())).filter(|_| needs_period);
        let kernel = onlyalpha_operators::algebra::Kernel::new(
            spec.operator,
            onlyalpha_operators::algebra::Parameters {
                period,
                weight: NonZeroUsize::new(2)
                    .filter(|_| spec.parameter == ParameterKind::PeriodWeight),
                quantile: matches!(
                    spec.parameter,
                    ParameterKind::PeriodQuantile | ParameterKind::GaussianWindow
                )
                .then(|| 0.into()),
                factor: (spec.parameter == ParameterKind::GaussianWindow).then(|| 6.into()),
                ..Default::default()
            },
        )
        .unwrap_or_else(|error| panic!("{} rejected valid parameters: {error:?}", spec.name));
        let expected_history = if spec.operator == Operator::PartialRollingSum {
            period.unwrap().get()
        } else {
            spec.minimum_observations(period).unwrap()
        };
        assert_eq!(kernel.history_limit(), expected_history);
        assert_eq!(spec.inputs, spec.operator.input_count());
        assert_eq!(
            spec.shape == ExecutionShape::CrossSection,
            spec.operator.is_cross_section()
        );
        assert_eq!(needs_period, spec.operator.needs_period());
    }
}
