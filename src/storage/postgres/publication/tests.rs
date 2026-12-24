use super::*;

fn member(key: &str, value: &str) -> Member {
    Member {
        descriptor: format!(r#"{{"key":"{key}","kind":"{}"}}"#, key.to_ascii_uppercase()),
        key: key.into(),
        content: value.into(),
    }
}

#[test]
fn manifest_binds_exact_original_content_to_the_frozen_job() {
    // 独立按 PG_JOB_RESULT_V1 的 UTF-8 规范正文计算，顺序取 C 字节排序。
    let mut members = [
        member("statistics", "0"),
        member("causal_evidence", "{}"),
        member("calculation_values", "[]"),
        member("research_report", "true"),
    ];
    let binding = "a".repeat(64);
    let published = inventory(&binding, &members).unwrap();
    assert_eq!(
        published.fingerprint,
        "3b14581d0a4a80b78f37de781f19ea1eeabede47e0e7c44f3e775a0e27de4461"
    );
    assert_eq!(
        published.causal,
        "44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a"
    );
    members.swap(1, 2);
    assert_eq!(
        published.fingerprint,
        inventory(&binding, &members).unwrap().fingerprint
    );
    assert_ne!(
        published.fingerprint,
        inventory(&"b".repeat(64), &members).unwrap().fingerprint
    );
    members[0].content = "1".into();
    assert_ne!(
        published.fingerprint,
        inventory(&binding, &members).unwrap().fingerprint
    );
    assert!(matches!(
        inventory(&binding, &members[..3]),
        Err(Error::Integrity)
    ));
    members[3] = member("statistics", "1");
    assert!(matches!(
        inventory(&binding, &members),
        Err(Error::Integrity)
    ));
}

// https://github.com/riverqueue/river/issues/1599
#[test]
fn original_attempt_cannot_supply_evidence_for_the_next_winner() {
    let run = CommandId::parse("00000000-0000-4000-8000-000000000001").unwrap();
    let attempt = CommandId::parse("00000000-0000-4000-8000-000000000002").unwrap();
    let worker = "00000000-0000-4000-8000-000000000003";
    let generation = "a".repeat(64);
    let joined = json!({"run_id":run.as_str(),"attempt_id":attempt.as_str(),"worker_id":worker,
        "attempt_number":2,"fence":5,"generation":generation});
    let matches =
        |evidence: &Value| readback::joined(evidence, &run, &generation, &attempt, worker, 2, 5);
    assert!(matches(&joined));
    for (key, old) in [
        ("run_id", json!(worker)),
        ("worker_id", json!(run.as_str())),
        ("attempt_id", json!(worker)),
        ("attempt_number", json!(1)),
        ("fence", json!(4)),
        ("generation", json!("b".repeat(64))),
    ] {
        let mut changed = joined.clone();
        changed[key] = old;
        assert!(!matches(&changed), "{key}");
    }
}

#[test]
fn cold_reader_configuration_has_no_writer_or_builder_dependency() {
    let input = |key: &str| {
        Some(
            match key {
                "ONLYALPHA_POSTGRES_READER_DSN" => {
                    "host=127.0.0.1 dbname=store_test user=independent_reader sslmode=disable"
                }
                "ONLYALPHA_POSTGRES_DATABASE" => "store_test",
                "ONLYALPHA_POSTGRES_SEMANTIC_STORE_ID" => "00000000-0000-4000-8000-000000000001",
                _ => panic!("独立读取不应索取 {key}"),
            }
            .to_owned(),
        )
    };
    let (dsn, db, _) = PostgresSettings::reader(&input).unwrap();
    assert!(super::super::isolated_config(&dsn, &db).is_ok());
    let (reader, database, _) = PostgresSettings::reader(&|key| {
        input(key).map(|value| value.replace("store_test", "onlyalpha"))
    })
    .unwrap();
    assert!(super::super::isolated_config(&reader, &database).is_ok());
    assert!(super::super::isolated_config(&dsn, &database).is_err());
    for rejected in [
        "",
        " onlyalpha",
        "onlyalpha ",
        "postgres",
        "template0",
        "template1",
        "_test",
    ] {
        assert!(
            PostgresSettings::reader(&|key| if key == "ONLYALPHA_POSTGRES_DATABASE" {
                Some(rejected.into())
            } else {
                input(key)
            })
            .is_err()
        );
    }
}
