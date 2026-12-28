use super::{BlackLittermanView, Selected, canonical_views, posterior_objective, view_system};
use crate::quadratic::solve_spd_system;
use onlyalpha_domain::{
    identifiers::OnlyInstrumentId,
    numeric::{OnlyDecimal, only_multiply},
};

struct JointInputs<'a> {
    covariance: [[&'a str; 2]; 2],
    prior_returns: [&'a str; 2],
    tau: &'a str,
    targets: [&'a str; 2],
    error_variances: [&'a str; 2],
    preference: &'a str,
}

struct JointOracle<'a> {
    innovation: [[&'a str; 2]; 2],
    view_adjustment: [&'a str; 2],
    posterior_mean: [&'a str; 2],
    predictive_numerators: [[&'a str; 2]; 2],
    predictive_denominator: &'a str,
}

fn decimal(value: &str) -> OnlyDecimal {
    value.parse().unwrap()
}

fn matrix(rows: [[&str; 2]; 2]) -> Vec<Vec<OnlyDecimal>> {
    rows.into_iter()
        .map(|row| row.map(decimal).to_vec())
        .collect()
}

fn assert_posterior(input: JointInputs<'_>, oracle: JointOracle<'_>) {
    let zero = decimal("0");
    let axis: [OnlyInstrumentId; 2] = ["A.X".parse().unwrap(), "B.X".parse().unwrap()];
    let selected = axis.each_ref().map(|instrument| Selected {
        instrument,
        key: instrument.to_string(),
        basis: decimal("1"),
    });
    let absolute = [(axis[0].clone(), decimal("1"))];
    let relative = [
        (axis[0].clone(), decimal("1")),
        (axis[1].clone(), decimal("-1")),
    ];
    let exposures = [absolute.as_slice(), relative.as_slice()];
    let targets = input.targets.map(decimal);
    let error_variances = input.error_variances.map(decimal);
    let views: [_; 2] = std::array::from_fn(|i| BlackLittermanView {
        exposures: exposures[i],
        target_return: &targets[i],
        error_variance: &error_variances[i],
    });
    let covariance = matrix(input.covariance);
    let prior_returns = input.prior_returns.map(decimal);
    let tau = decimal(input.tau);
    let preference = decimal(input.preference);
    let canonical = canonical_views(&selected, &views, &zero).unwrap();
    let system = view_system(&covariance, &prior_returns, &tau, &canonical, &zero).unwrap();
    assert_eq!(system.innovation, matrix(oracle.innovation), "创新矩阵 S");
    let (numerators, denominator) = solve_spd_system(&system.innovation, &system.rhs).unwrap();
    for (i, expected) in oracle.view_adjustment.map(decimal).iter().enumerate() {
        assert_eq!(
            numerators[i][0],
            only_multiply(expected, &denominator).unwrap(),
            "观点 {i} 的 S⁻¹r"
        );
    }

    let (predictive, linear) = posterior_objective(
        &selected,
        &covariance,
        &prior_returns,
        &tau,
        &views,
        &preference,
    )
    .unwrap();
    let mean_scale = only_multiply(&denominator, &preference).unwrap();
    let oracle_denominator = decimal(oracle.predictive_denominator);
    for i in 0..axis.len() {
        assert_eq!(
            linear[i],
            only_multiply(&decimal(oracle.posterior_mean[i]), &mean_scale).unwrap(),
            "标的 {i} 的后验均值"
        );
        assert_eq!(predictive[i].len(), axis.len());
        for (j, value) in predictive[i].iter().enumerate() {
            // 交叉相乘核对预测协方差，不对非终止小数做近似。
            assert_eq!(
                only_multiply(value, &oracle_denominator).unwrap(),
                only_multiply(&decimal(oracle.predictive_numerators[i][j]), &denominator).unwrap(),
                "预测协方差 ({i},{j})"
            );
        }
    }
}

#[test]
fn joint_views_match_exact_innovation_mean_and_predictive_covariance() {
    assert_posterior(
        JointInputs {
            covariance: [["1", "0"], ["0", "1"]],
            prior_returns: ["0", "0"],
            tau: "1",
            targets: ["0.85", "0.20"],
            error_variances: ["1", "1"],
            preference: "1",
        },
        JointOracle {
            // 规范排序使相对观点行先于绝对观点行。
            innovation: [["3", "1"], ["1", "2"]],
            view_adjustment: ["-0.09", "0.47"],
            posterior_mean: ["0.38", "0.09"],
            predictive_numerators: [["7", "1"], ["1", "8"]],
            predictive_denominator: "5",
        },
    );
}

#[test]
fn nonuniform_joint_views_match_exact_innovation_mean_and_predictive_covariance() {
    assert_posterior(
        JointInputs {
            covariance: [["2", "1"], ["1", "3"]],
            prior_returns: ["0.1", "-0.05"],
            tau: "0.5",
            targets: ["0.325", "0.375"],
            error_variances: ["1", "2"],
            preference: "0.4",
        },
        JointOracle {
            innovation: [["3.5", "0.5"], ["0.5", "2"]],
            view_adjustment: ["0.05", "0.1"],
            posterior_mean: ["0.225", "-0.05"],
            predictive_numerators: [["67", "36"], ["36", "108"]],
            predictive_denominator: "27",
        },
    );
}
