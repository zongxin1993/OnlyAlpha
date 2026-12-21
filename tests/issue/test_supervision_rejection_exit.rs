#[tokio::test]
async fn wrong_exit_after_rejection() {
    research_terminal::run(research_terminal::Case::Rejection).await;
}
