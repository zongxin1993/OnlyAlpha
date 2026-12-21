#[tokio::test]
async fn spot_deterministic_failure_is_final() {
    crate::scenario(
        "spot_deterministic_failure_is_final",
        spot::failure(spot::Case::Deterministic),
    )
    .await;
}

#[tokio::test]
async fn spot_rejects_inconsistent_failure() {
    crate::scenario(
        "spot_rejects_inconsistent_failure",
        spot::failure(spot::Case::Contradiction),
    )
    .await;
}
