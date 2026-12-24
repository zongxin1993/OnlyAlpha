#[tokio::test]
async fn spot_configuration_revisions_preserve_official_minutes() {
    crate::postgres_fixture::check_test_databases().expect("测试登录未隔离");
    let mut api = AdmissionOperator::from_env().unwrap();
    let id = register_type(&api, "binance.spot.market_data").await;
    let mut previous = Value::Null;
    let mut samples = Vec::new();
    for timeout in [1_000_000_000, 2_000_000_000] {
        let published = publish(&api, &id, &previous, timeout).await;
        previous = published["integration_revision_fingerprint"].clone();
        assert_eq!(
            api.dispatch(
                "observe_data_source",
                &json!({"integration_id":id,"integration_revision_fingerprint":previous})
            )
            .await
            .unwrap(),
            published
        );
        let input = request(&id, &previous, DAY, NEXT_DAY);
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if samples.is_empty() {
            api.close().await.unwrap();
            acquisition_reentry::rejects_inexact_installation(&input).await;
            api = AdmissionOperator::from_env().unwrap();
        }
        let imported = api.dispatch("import_frozen_bars", &input).await.unwrap();
        assert_eq!(
            api.dispatch("import_frozen_bars", &input).await.unwrap(),
            imported
        );
        samples.push((input, imported["acquisition_id"].clone()));
    }
    api.close().await.unwrap();
    assert_ne!(samples[0].1, samples[1].1);
    let observer = AdmissionOperator::from_env().unwrap();
    let mut receipts = Vec::new();
    for (i, (input, acquisition)) in samples.iter().enumerate() {
        let receipt = observer
            .dispatch(
                "observe_frozen_acquisition",
                &json!({"request":input,"acquisition_id":acquisition}),
            )
            .await
            .unwrap();
        assert_eq!(
            receipt["integration"]["integration_revision_fingerprint"],
            input["integration_revision_fingerprint"]
        );
        assert_eq!(receipt["bars"].as_array().unwrap().len(), 1440);
        assert!(
            observer
                .dispatch(
                    "observe_frozen_acquisition",
                    &json!({"request":input,"acquisition_id":samples[1-i].1})
                )
                .await
                .is_err()
        );
        receipts.push(receipt);
    }
    assert_eq!(receipts[0]["bars"], receipts[1]["bars"]);
    assert_eq!(receipts[0]["fact_ids"], receipts[1]["fact_ids"]);
    let unique: std::collections::BTreeSet<_> = receipts[0]["fact_ids"]
        .as_array()
        .unwrap()
        .iter()
        .map(|id| id.as_str().unwrap())
        .collect();
    assert_eq!(unique.len(), 1440);
    observer.close().await.unwrap();
}
