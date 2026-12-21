#[tokio::test]
async fn storage_admission_denies_unprepared_original_command() {
    let service = service();
    let subject = subject();
    let command = unique_command();
    match service
        .observe(&subject, command, RunCommandKind::Research)
        .await
    {
        Err(AdmissionError::Denied) => {}
        Err(error) => panic!("Backend 观察失败 {error:?}"),
        Ok(observation) => panic!("未经授权获得命令状态 {observation:?}"),
    }
}
