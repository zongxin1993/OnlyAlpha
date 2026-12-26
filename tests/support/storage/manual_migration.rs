//! Read only the pre-provisioned migration fixtures. The environment owner
//! runs the migration and retains its original success or failure logs.

use super::{
    DATABASE, RunCommandKind, claim_sql, isolated_config,
    postgres_fixture::{fixture_config, verify_logins},
    required, unique_command,
};
use tokio_postgres::{Config, IsolationLevel, NoTls, Transaction, types::Type};

const MIGRATION: &str = "0098_manual_backtest_evidence";

#[derive(Debug, PartialEq)]
struct Snapshot {
    ledger: Vec<(String, String)>,
    objects: Vec<String>,
}

pub(super) async fn check_fixtures() {
    let base = required(DATABASE);
    let fresh = required("ONLYALPHA_PREFLIGHT_PG_MANUAL_FRESH_DATABASE");
    let rollback = required("ONLYALPHA_PREFLIGHT_PG_MANUAL_ROLLBACK_DATABASE");
    assert!(base != fresh && base != rollback && fresh != rollback);
    let configs = [
        isolated_config(),
        fixture_config(&fresh, "ONLYALPHA_PREFLIGHT_PG_MANUAL_FRESH_NODE_DSN"),
        fixture_config(&rollback, "ONLYALPHA_PREFLIGHT_PG_MANUAL_ROLLBACK_NODE_DSN"),
    ];
    verify_logins(&configs);
    let mut reference = snapshot(&configs[0], Case::Reference).await;
    let manual = reference
        .ledger
        .iter()
        .position(|(id, _)| id == MIGRATION)
        .expect("当前账本必须包含手工回测证据迁移");
    assert_eq!(manual, 97);
    assert_eq!(reference.ledger[manual + 1].0, "0099_job_result_plan");
    assert_eq!(reference.ledger[manual + 2].0, "0100_minute_bar_authority");
    assert!(!reference.objects.is_empty());
    assert_eq!(snapshot(&configs[1], Case::Fresh).await, reference);
    // 新建库与当前受理库都应用完整账本。失败夹具仍在执行手工回测迁移时回滚。
    reference.ledger.truncate(manual);
    reference.objects.clear();
    assert_eq!(snapshot(&configs[2], Case::Rollback).await, reference);
}

enum Case {
    Reference,
    Fresh,
    Rollback,
}

async fn snapshot(config: &Config, case: Case) -> Snapshot {
    let (mut client, connection) = config.connect(NoTls).await.unwrap();
    let driver = tokio::spawn(connection);
    let tx = client
        .build_transaction()
        .read_only(true)
        .isolation_level(IsolationLevel::RepeatableRead)
        .start()
        .await
        .unwrap();
    tx.batch_execute("SET LOCAL search_path=pg_catalog; SET LOCAL statement_timeout='5s'; SET LOCAL lock_timeout='2s'").await.unwrap();
    let identity = tx
        .query_one(
            "SELECT current_database()::text, semantic_store_id::text
        FROM public.research_deployment_semantic_store_binding WHERE singleton",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(identity.get::<_, &str>(0), config.get_dbname().unwrap());
    assert_eq!(
        identity.get::<_, &str>(1),
        required("ONLYALPHA_POSTGRES_SEMANTIC_STORE_ID")
    );
    let ledger = tx
        .query(
            "SELECT migration_id,checksum_sha256 FROM public.onlyalpha_schema_migration
        ORDER BY migration_id COLLATE \"C\"",
            &[],
        )
        .await
        .unwrap()
        .into_iter()
        .map(|row| (row.get(0), row.get(1)))
        .collect();
    // Compare the definitions in every upgraded fixture, including the
    // two version bounds outside manual_backtest_binding. The rolled-back
    // database must still have the narrower 0066 definitions.
    let rollback = matches!(case, Case::Rollback);
    if !rollback {
        check_claim_statements(&tx).await;
    }
    let objects = tx
        .query(OBJECTS, &[&rollback])
        .await
        .unwrap()
        .into_iter()
        .map(|r| r.get(0))
        .collect();
    match case {
        Case::Reference => {}
        Case::Fresh => assert_true(&tx, "SELECT NOT EXISTS (SELECT FROM public.research_preparation)
            AND NOT EXISTS (SELECT FROM public.strategy_validation_publication)
            AND NOT EXISTS (SELECT FROM public.qualification_command_admission)
            AND NOT EXISTS (SELECT FROM public.backtest_run)").await,
        Case::Rollback => assert_true(&tx, "SELECT count(*)=5 AND bool_and(convalidated AND conenforced
                AND position('QUALIFICATION_DECISION' in pg_get_constraintdef(oid))=0)
            FROM pg_constraint WHERE connamespace='public'::regnamespace AND contype='c'
            AND conname IN ('qualification_command_admission_schema_version_check',
                'research_source_history_source_family_check','research_source_closed_cut_source_family_check',
                'backtest_run_specification_schema_version_check','backtest_run_admission_resolution_schema_version_check')
            AND (conname NOT LIKE 'backtest_run_%' OR (
                conrelid='public.backtest_run'::regclass AND conislocal AND
                replace(replace(pg_get_expr(conbin,conrelid,true),'::smallint',''),' ','') =
                CASE conname
                  WHEN 'backtest_run_specification_schema_version_check' THEN 'specification_schema_version=ANY(ARRAY[1,2,3])'
                  WHEN 'backtest_run_admission_resolution_schema_version_check' THEN 'admission_resolution_schema_version=ANY(ARRAY[1,2])'
                END))").await,
    }
    tx.rollback().await.unwrap();
    drop(client);
    driver.await.unwrap().unwrap();
    Snapshot { ledger, objects }
}

// 在迁移后的实际表上核对驱动绑定。EXPLAIN 不执行 INSERT，不制造 Run 或签发租约。
async fn check_claim_statements(tx: &Transaction<'_>) {
    let attempt = unique_command();
    let run = unique_command();
    let worker = unique_command();
    for kind in [RunCommandKind::Research, RunCommandKind::Backtest] {
        let sql = claim_sql::insert(kind);
        let statement = tx.prepare(&sql).await.unwrap();
        assert_eq!(
            statement.params(),
            [
                Type::TEXT,
                Type::TEXT,
                Type::INT4,
                Type::TEXT,
                Type::INT8,
                Type::INT8
            ]
        );
        assert_eq!(
            statement
                .columns()
                .iter()
                .map(|column| column.type_())
                .collect::<Vec<_>>(),
            [
                &Type::INT8,
                &Type::TIMESTAMPTZ,
                &Type::TIMESTAMPTZ,
                &Type::TIMESTAMPTZ
            ]
        );
        let plan = tx
            .query(
                &format!("EXPLAIN (COSTS OFF) {sql}"),
                &[
                    &attempt.as_str(),
                    &run.as_str(),
                    &1_i32,
                    &worker.as_str(),
                    &1_i64,
                    &1_i64,
                ],
            )
            .await
            .unwrap();
        assert!(!plan.is_empty());
    }
}

async fn assert_true(tx: &Transaction<'_>, statement: &str) {
    assert!(
        tx.query_one(statement, &[])
            .await
            .unwrap()
            .get::<_, bool>(0)
    );
}

// Compare actual definitions, including the references between preparations,
// validations and decisions. Object identifiers differ between databases.
const OBJECTS: &str = r#"
WITH objects(description) AS (
    SELECT format('%s.%s %s %s %s', attrelid::regclass,attname,atttypid::regtype,attnotnull,atthasdef)
    FROM pg_attribute WHERE NOT attisdropped AND (
        (attrelid='public.strategy_validation_publication'::regclass
         AND attname IN ('validation_version','validation_payload','producer_payload'))
        OR (attrelid='public.strategy_catalog'::regclass AND attname IN ('definition_payload','source_payload'))
        OR (attrelid='public.qualification_command_admission'::regclass
            AND attname IN ('preparation_command_id','freeze_record_fingerprint','decision_payload','policy_payload','policy_fingerprint')))
    UNION ALL
    SELECT format('%s.%s %s %s %s',conrelid::regclass,conname,pg_get_constraintdef(oid),convalidated,conenforced)
    FROM pg_constraint WHERE connamespace='public'::regnamespace AND
        (starts_with(conname::text,'manual_') OR (NOT $1::boolean AND conname IN (
            'backtest_run_specification_schema_version_check','backtest_run_admission_resolution_schema_version_check',
            'research_source_history_source_family_check','research_source_closed_cut_source_family_check',
            'backtest_release_issuance_profile_check')))
    UNION ALL
    SELECT format('%s %s %s',relname,reloptions,pg_get_viewdef(oid))
    FROM pg_class WHERE NOT $1::boolean AND relnamespace='public'::regnamespace AND relkind='v'
        AND relname IN ('backtest_source_grant_candidate','backtest_bar_grant_candidate')
    UNION ALL
    SELECT format('%s %s',pg_get_triggerdef(oid), tgenabled) FROM pg_trigger
    WHERE tgrelid IN ('public.qualification_command_admission'::regclass,'public.strategy_catalog'::regclass,
                      'public.strategy_validation_publication'::regclass) AND starts_with(tgname::text,'manual_')
    UNION ALL
    SELECT pg_get_functiondef(oid) FROM pg_proc WHERE pronamespace='public'::regnamespace
        AND (proname IN ('manual_backtest_content_guard','manual_qualification_source_capture')
             OR (NOT $1::boolean AND proname='backtest_source_scope_guard'))
    UNION ALL
    SELECT pg_get_indexdef(indexrelid) FROM pg_index WHERE indexrelid=to_regclass('public.manual_qualification_once')
) SELECT description FROM objects ORDER BY description COLLATE "C"
"#;
