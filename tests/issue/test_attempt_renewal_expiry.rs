#[tokio::test]
async fn renewal_loses_after_lock_expiry() {
    crate::scenario("renewal_loses_after_lock_expiry", renewal::cross_expiry()).await;
}
