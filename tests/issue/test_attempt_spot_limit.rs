#[tokio::test]
async fn spot_diagnostic_completion_limit() {
    crate::scenario(
        "spot_diagnostic_completion_limit",
        spot::failure(spot::Case::Limit),
    )
    .await;
}
