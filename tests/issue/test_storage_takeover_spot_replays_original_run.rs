takeover_cases! {
    storage_takeover_spot_replays_original_run {
        spot_replay_after_lost_ownership => spot::replay,
        spot_cancel_with_duplicate_tail => spot::cancel_active,
    }
}

// 单独在现货诊断空间执行，原组合仍覆盖三次尝试后取消及双槽取消。
#[tokio::test]
async fn spot_recovery_publishes_original_run() {
    crate::scenario(
        "spot_recovery_publishes_original_run",
        spot::recover_and_publish(),
    )
    .await;
}
