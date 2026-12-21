#[tokio::test]
async fn renewal_lock_timeout() {
    crate::scenario("renewal_lock_timeout", renewal::lock_timeout()).await;
}
