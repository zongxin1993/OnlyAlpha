#[tokio::test]
async fn abnormal_exit_after_success() {
    research_terminal::run(research_terminal::Case::Success).await;
}
