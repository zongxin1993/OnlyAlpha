//! 同步故障辅助程序在无库构建阶段生成，用例运行时只启动已绑定的成品。
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use onlyalpha_json::Value;

use super::super::{required, research_operator::Operator};

pub(super) async fn rejects_unsynchronized_release(
    binary: &Path,
    actor: &str,
    request: &Value,
    observer: &mut Operator,
) {
    let pin = request["input"]["release_manifest_fingerprint"]
        .as_str()
        .unwrap();
    let root = PathBuf::from(required("ONLYALPHA_SEMANTIC_STORE_ROOT"));
    let file = root
        .join("runtime/backtest-release-manifests")
        .join(format!("{pin}.json"));
    let original = fs::read(&file).expect("检查起点必须有实际发布清单");
    let mut command = Command::new("/artifacts/fail-sync");
    command.arg(binary);
    let mut impaired = Operator::spawn(&mut command, actor);
    assert_eq!(
        impaired
            .call("prepare_backtest", request)
            .await
            .unwrap_err()["code"],
        "UNAVAILABLE"
    );
    impaired.close().await;
    assert_eq!(fs::read(&file).unwrap(), original);

    assert_eq!(
        observer
            .call("observe_backtest_preparation", request)
            .await
            .unwrap()["state"],
        "NO_PREPARATION_FOR_SUBJECT"
    );
}
