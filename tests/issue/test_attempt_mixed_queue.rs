#[tokio::test]
async fn mixed_queue_same_timestamp() {
    crate::scenario("mixed_queue_same_timestamp", mixed::exercise()).await;
}
