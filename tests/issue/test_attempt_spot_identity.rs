#[tokio::test]
async fn spot_rejects_previous_attempt() {
    crate::scenario(
        "spot_rejects_previous_attempt",
        spot::failure(spot::Case::PreviousAttempt),
    )
    .await;
}
