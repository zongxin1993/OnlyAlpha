#[path = "backtest_input_funding.rs"]
mod funding;
#[path = "backtest_input_prefix.rs"]
mod prefix;
#[path = "support/backtest_input_spot.rs"]
mod spot;
#[path = "backtest_input_spot_equity.rs"]
mod spot_equity;

pub(crate) use funding::CONTROLLED_FUNDING_ENTRY;

const DAY_START_MS: i64 = 1_796_083_200_000;

#[test]
fn input_funding() {
    funding::check_input_funding();
    crate::trading::backtest::run_funding_candidate_regressions();
}

#[test]
fn input_prefix() {
    prefix::check_input_prefix();
    crate::trading::backtest::same_nanosecond_mark_and_bar_fill_keep_the_original_runtime_order();
}

#[test]
fn input_spot_equity() {
    spot_equity::check_input_spot_equity();
}
