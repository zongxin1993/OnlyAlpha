use super::{
    Allocation, Candidate, Constraints, PortfolioError, RiskWeighting, Selection,
    construct_risk_weighted,
};
use onlyalpha_domain::{identifiers::OnlyInstrumentId, numeric::OnlyDecimal};

fn candidate(instrument: &str, score: Option<&str>) -> Candidate {
    Candidate {
        instrument: instrument.parse().unwrap(),
        score: score.map(|value| value.parse().unwrap()),
    }
}

fn instrument_values(values: &[(&str, &str)]) -> Vec<(OnlyInstrumentId, OnlyDecimal)> {
    values
        .iter()
        .map(|(instrument, value)| (instrument.parse().unwrap(), value.parse().unwrap()))
        .collect()
}

fn constraints(invested: &str, max_weight: &str, min_cash: &str) -> Constraints {
    Constraints {
        invested_weight: invested.parse().unwrap(),
        max_weight: max_weight.parse().unwrap(),
        min_cash_weight: min_cash.parse().unwrap(),
    }
}

fn inverse_volatility(
    candidates: &[Candidate],
    selection: Selection,
    volatilities: &[(&str, &str)],
    limits: &Constraints,
) -> Result<Allocation, PortfolioError> {
    let volatilities = instrument_values(volatilities);
    construct_risk_weighted(
        candidates,
        selection,
        RiskWeighting::InverseVolatility(&volatilities),
        limits,
    )
}

#[test]
fn inverse_volatility_matches_exact_allocation_under_scaling_and_reordering() {
    // The normalized reciprocal ratio is 4:2:1. The invested budget is 7/8.
    let mut candidates = [
        candidate("C.X", None),
        candidate("A.X", None),
        candidate("B.X", None),
    ];
    let limits = constraints("0.875", "0.5", "0.125");
    let expected = Allocation {
        weights: instrument_values(&[("A.X", "0.5"), ("B.X", "0.25"), ("C.X", "0.125")]),
        cash_weight: "0.125".parse().unwrap(),
    };
    assert_eq!(
        inverse_volatility(
            &candidates,
            Selection::All,
            &[("B.X", "0.20"), ("C.X", "0.40"), ("A.X", "0.10")],
            &limits,
        ),
        Ok(expected.clone())
    );
    candidates.reverse();
    assert_eq!(
        inverse_volatility(
            &candidates,
            Selection::All,
            &[("A.X", "0.30"), ("C.X", "1.20"), ("B.X", "0.60")],
            &limits,
        ),
        Ok(expected)
    );
}

#[test]
fn top_k_fixes_membership_before_looking_up_volatility() {
    let mut candidates = [
        candidate("B.X", Some("-2")),
        candidate("D.X", None),
        candidate("C.X", Some("-1")),
        candidate("A.X", Some("-2")),
    ];
    let limits = constraints("0.9", "1", "0");
    assert_eq!(
        inverse_volatility(
            &candidates,
            Selection::TopK(2),
            &[("C.X", "0.4"), ("D.X", "0.01"), ("A.X", "0.2")],
            &limits,
        ),
        Ok(Allocation {
            weights: instrument_values(&[("A.X", "0.6"), ("C.X", "0.3")]),
            cash_weight: "0.1".parse().unwrap(),
        })
    );

    // B can be weighted, but may not replace A, which won the score tie.
    let missing = [("C.X", "0.4"), ("B.X", "0.05")];
    let result = inverse_volatility(&candidates, Selection::TopK(2), &missing, &limits);
    assert!(matches!(&result, Err(PortfolioError::InvalidInput(_))));
    candidates.reverse();
    assert_eq!(
        inverse_volatility(
            &candidates,
            Selection::TopK(2),
            &[("B.X", "0.05"), ("C.X", "0.4")],
            &limits
        ),
        result
    );
}

#[test]
fn volatility_validates_positivity_precision_and_unique_ids() {
    let candidates = [candidate("A.X", None)];
    let limits = constraints("0.9", "1", "0");
    let expected = Allocation {
        weights: instrument_values(&[("A.X", "0.9")]),
        cash_weight: "0.1".parse().unwrap(),
    };
    for volatility in ["1e27", "1e-24"] {
        assert_eq!(
            inverse_volatility(&candidates, Selection::All, &[("A.X", volatility)], &limits),
            Ok(expected.clone()),
            "volatility {volatility}"
        );
    }
    for volatility in ["0", "-0.1", "1e28", "1e-25"] {
        assert!(
            matches!(
                inverse_volatility(&candidates, Selection::All, &[("A.X", volatility)], &limits),
                Err(PortfolioError::InvalidInput(_))
            ),
            "volatility {volatility}"
        );
    }
    assert!(matches!(
        inverse_volatility(
            &candidates,
            Selection::All,
            &[("A.X", "0.1"), ("A.X", "0.1")],
            &limits
        ),
        Err(PortfolioError::InvalidInput(_))
    ));
}

#[test]
fn equal_volatilities_use_canonical_order_for_the_last_quantum() {
    let candidates = [
        candidate("C.X", None),
        candidate("B.X", None),
        candidate("A.X", None),
    ];
    assert_eq!(
        inverse_volatility(
            &candidates,
            Selection::All,
            &[("B.X", "0.3"), ("C.X", "0.30"), ("A.X", "3e-1")],
            &constraints("1", "1", "0"),
        ),
        Ok(Allocation {
            weights: instrument_values(&[
                ("A.X", "0.333333333334"),
                ("B.X", "0.333333333333"),
                ("C.X", "0.333333333333"),
            ]),
            cash_weight: "0".parse().unwrap(),
        })
    );
}

#[test]
fn inverse_volatility_rejects_a_cap_or_cash_violation_by_one_quantum() {
    let candidates = [
        candidate("A.X", None),
        candidate("B.X", None),
        candidate("C.X", None),
    ];
    let volatilities = [("A.X", "0.10"), ("B.X", "0.20"), ("C.X", "0.40")];
    for limits in [
        constraints("0.875", "0.499999999999", "0.125"),
        constraints("0.875", "0.5", "0.125000000001"),
    ] {
        assert!(matches!(
            inverse_volatility(&candidates, Selection::All, &volatilities, &limits),
            Err(PortfolioError::Infeasible(_))
        ));
    }

    // Rounding each reciprocal to 28 significant digits gives 1.25e-28 for
    // both assets, hiding that A's exact ideal weight exceeds the cap.
    assert_eq!(
        inverse_volatility(
            &candidates[..2],
            Selection::All,
            &[("A.X", "7999999999999999999999999999"), ("B.X", "8e27")],
            &constraints("1", "0.5", "0"),
        ),
        Err(PortfolioError::Infeasible("ideal weight exceeds maximum"))
    );
}

#[test]
fn inverse_volatility_refuses_to_publish_if_quantization_removes_an_asset() {
    let candidates = [candidate("A.X", None), candidate("B.X", None)];
    // Two units are available, but both go to A under the largest-remainder rule.
    assert!(matches!(
        inverse_volatility(
            &candidates,
            Selection::All,
            &[("A.X", "0.01"), ("B.X", "1")],
            &constraints("2e-12", "1", "0"),
        ),
        Err(PortfolioError::Infeasible(_))
    ));
}
