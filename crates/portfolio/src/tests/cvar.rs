use super::*;

fn decimal(value: &str) -> OnlyDecimal {
    value.parse().unwrap()
}

fn assert_tail<const N: usize, const M: usize>(
    losses: [[&str; N]; M],
    weights: [&str; N],
    mass: &str,
    expected: &str,
) {
    let scenarios = Scenarios {
        losses: losses
            .into_iter()
            .map(|row| row.map(decimal).to_vec())
            .collect(),
        tail_mass: decimal(mass),
    };
    assert_eq!(
        scenarios.tail_numerator(&weights.map(decimal)).unwrap(),
        decimal(expected)
    );
}

#[test]
fn joint_losses_contribute_fractional_boundary_mass() {
    let losses = [["0", "4"], ["1.5", "0"], ["1", "1"], ["-1", "-1"]];
    assert_tail(losses, ["0.75", "0.25"], "1.5", "1.625");
    assert_tail(losses, ["0.6", "0.3"], "1.5", "1.65");
}

#[test]
fn a_negative_tail_stays_negative() {
    assert_tail(
        [
            ["-1", "-3", "-2"],
            ["-2", "-4", "-3"],
            ["-3", "-5", "-4"],
            ["-4", "-6", "-5"],
        ],
        ["0", "0.6", "0.4"],
        "1",
        "-2.6",
    );
}

#[test]
fn tail_evaluation_uses_the_published_thirds_and_subsample_mass() {
    // 发布后第二行损失 0.0666666666667 较大，尾部质量仅为半个场景。
    assert_tail(
        [["0.2", "0"], ["0", "0.1"]],
        ["0.333333333333", "0.666666666667"],
        "0.5",
        "0.03333333333335",
    );
}
