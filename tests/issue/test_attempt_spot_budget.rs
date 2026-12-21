#[tokio::test]
async fn spot_completion_budget_control() {
    crate::scenario("spot_completion_budget_control", spot::budget_control()).await;
}

#[tokio::test]
async fn spot_diagnostic_budget_mismatch() {
    crate::scenario(
        "spot_diagnostic_budget_mismatch",
        spot::failure(spot::Case::Mismatch),
    )
    .await;
}
