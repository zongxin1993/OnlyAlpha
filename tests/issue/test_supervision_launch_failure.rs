#[cfg(target_os = "linux")]
#[tokio::test]
async fn slot_reused_after_confirmed_launch_failure() {
    crate::scenario("slot_reused_after_confirmed_launch_failure", launch::run()).await;
}
