#[tokio::test]
async fn storage_checks_manual_extension() {
    let _stage = super::Stage::start("extension");
    onlyalpha::storage::preflight().await.unwrap();
    let root = PathBuf::from(required("ONLYALPHA_SEMANTIC_STORE_ROOT")).join("research");
    let store = required("ONLYALPHA_POSTGRES_SEMANTIC_STORE_ID");
    let (client, conn) = isolated_config().connect(NoTls).await.unwrap();
    let driver = tokio::spawn(conn);
    let row = client
        .query_one(
            "SELECT current_database()::text, semantic_store_id::text,login_name::text,subject_id,
                NOT EXISTS (SELECT FROM public.qualification_command_admission)
                AND NOT EXISTS (SELECT FROM public.research_source_closed_cut)
                AND NOT EXISTS (SELECT FROM public.research_novelty_admission)
                AND NOT EXISTS (SELECT FROM public.research_source_history
                                WHERE source_family='QUALIFICATION_DECISION')
          FROM public.backtest_deployment_issuer
          WHERE enabled AND semantic_store_id=$1::text::uuid
            AND NOT EXISTS (
                SELECT FROM pg_catalog.pg_stat_activity
                WHERE datname=current_database() AND pid<>pg_backend_pid() AND usename IS NOT NULL
            )",
            &[&store],
        )
        .await
        .unwrap();
    assert_eq!(row.get::<_, &str>(0), required(super::DATABASE));
    assert_eq!(row.get::<_, &str>(1), store);
    let issuer = format!("{}\0{}", row.get::<_, &str>(2), row.get::<_, &str>(3));
    let digest = super::sha256(issuer.as_bytes());
    drop(client);
    driver.await.unwrap().unwrap();
    let v1 = root.join(".onlyalpha-strategy-research-owner-extension-v1.json");
    assert!(v1.symlink_metadata().unwrap().is_file());
    assert_eq!(record(&v1)["semantic_store_id"], store.as_str());
    let binary = PathBuf::from(required("ONLYALPHA_LINUX_RESEARCH_BIN_A"));
    let staged = root.join(".stage-onlyalpha-strategy-research-owner-extension-v2.json");
    assert_eq!(
        staged.symlink_metadata().unwrap_err().kind(),
        std::io::ErrorKind::NotFound
    );
    let marker = root.join(MANUAL_MARKER);
    let policy = root.join(MANUAL_POLICY);
    let version = if marker.try_exists().unwrap() {
        assert!(marker.symlink_metadata().unwrap().is_file());
        assert!(policy.symlink_metadata().unwrap().is_file());
        verify_extension_reentry(&root, &binary);
        "V2"
    } else {
        assert_eq!(
            marker.symlink_metadata().unwrap_err().kind(),
            std::io::ErrorKind::NotFound
        );
        assert_eq!(
            root.join("strategy/qualification-policies/manual-backtest")
                .symlink_metadata()
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::NotFound
        );
        assert!(row.get::<_, bool>(4), "首次安装前已有资格或决定事实");
        // V1 已存在时，原部署入口只读核实两项政策、来源锁和空资格集合。
        deployment(&binary, &["runtime-generation", "extend-strategy-research"]).unwrap();
        for name in ["novelty-decision-groups", "novelty-decisions"] {
            let path = root.join(name);
            assert!(path.symlink_metadata().unwrap().is_dir());
            assert!(fs::read_dir(path).unwrap().next().is_none());
        }
        "V1"
    };
    super::report(format_args!("extension {store} {version} {digest}"));
}
