// A 在管期间完成 B 的准备，空闲后才受理 B，再从新宿主和低权读者重开两份原发布。
#[tokio::test]
async fn storage_takeover_serves_research() {
    let queue = timeout(WAIT, Queue::open()).await.unwrap();
    let fixtures = [ResearchFixture::new().await, ResearchFixture::new().await];
    let bin = binary("A");
    let actor = "onlyalpha-storage-operator";
    let mut host = Operator::serve(&bin, actor, true).await;
    let owner = queue.writer_sessions().await;
    assert_eq!(owner.len(), 1);
    assert_eq!(
        host.call("register_data_source", &json!({}))
            .await
            .unwrap_err()["code"],
        "DENIED"
    );
    let mut published = Vec::new();
    let first = fixtures[0].prepare(&mut host).await;
    let second = fixtures[1].request();
    for (request, next) in [(&first, Some(&second)), (&second, None)] {
        let preparation = json!({"preparation_command_id":request["preparation_command_id"]});
        let ready = host
            .call("observe_research_preparation", &preparation)
            .await
            .unwrap();
        assert_eq!(ready["state"], "READY");
        assert_eq!(ready["command_id"], request["command_id"]);
        let decision = host.call("issue_research_novelty", request).await.unwrap();
        assert_eq!(decision["outcome"], "ADMIT");
        let receipt = host.call("admit_research", request).await.unwrap();
        admitted("RESEARCH", &receipt);
        let run = receipt["run_id"].as_str().unwrap();
        if let Some(next) = next {
            let binding = &ready["outputs"]["runtime_work_binding"];
            assert_eq!(binding["work_id"], run);
            prepare_during_research(&queue, &mut host, run, binding, next, &owner).await;
        }
        let lookup = json!({"kind":"RESEARCH","command_id":request["command_id"]});
        let accepted = host.call("observe_run", &lookup).await.unwrap();
        assert_eq!(accepted["state"], "ACCEPTED");
        assert_eq!(accepted["receipt"], receipt);
        let identity = json!({"kind":"RESEARCH","run_id":run});
        let current = host.call("read_run", &identity).await.unwrap();
        assert!(matches!(
            current["state"].as_str(),
            Some("QUEUED" | "RUNNING" | "COMPLETED")
        ));
        host.wait_idle().await;
        let status = host.call("read_run", &identity).await.unwrap();
        let attempts = queue.attempts(run, &["SUCCEEDED"]).await;
        assert_eq!(status["state"], "COMPLETED");
        assert_eq!(status["terminal"], true);
        assert_eq!(status["attempt_number"], 1);
        assert_eq!(status["attempt_id"], attempts[0].0);
        assert_eq!(status["attempt_state"], "SUCCEEDED");
        let mut member = json!({"kind":"RESEARCH","run_id":run,
            "key":"statistics","publication_fingerprint":"0".repeat(64)});
        assert_eq!(
            host.call("read_member", &member).await.unwrap_err()["code"],
            "MISMATCH"
        );
        member["publication_fingerprint"] = status["publication_fingerprint"].clone();
        let body = host.call("read_member", &member).await.unwrap();
        assert_eq!(body["attempt_id"], status["attempt_id"]);
        assert_eq!(
            body["publication_fingerprint"],
            status["publication_fingerprint"]
        );
        assert_eq!(host.call("admit_research", request).await.unwrap(), receipt);
        assert_eq!(queue.writer_sessions().await, owner);
        published.push((identity, status, member, body, request));
    }
    host.close().await;
    assert!(queue.writer_sessions().await.is_empty());
    let mut reader = Operator::serve(&bin, actor, false).await;
    for (identity, status, member, body, request) in &published {
        let id = crate::CommandId::parse(identity["run_id"].as_str().unwrap()).unwrap();
        let cold = publication::read(&crate::subject(), RunCommandKind::Research, &id)
            .await
            .unwrap();
        assert_eq!(body["descriptor"], cold.descriptor("statistics").unwrap());
        assert_eq!(body["content"], cold.member("statistics").unwrap());
        assert_eq!(reader.call("read_run", identity).await.unwrap(), *status);
        assert_eq!(reader.call("read_member", member).await.unwrap(), *body);
        assert_eq!(
            reader.call("admit_research", request).await.unwrap_err()["code"],
            "DENIED"
        );
        assert_eq!(queue.attempts(id.as_str(), &["SUCCEEDED"]).await.len(), 1);
    }
    reader.close().await;
    let mut other = Operator::serve(&bin, "unrelated-operator", false).await;
    for (identity, _, member, _, _) in &published {
        assert_eq!(
            other.call("read_run", identity).await.unwrap_err()["code"],
            "DENIED"
        );
        assert_eq!(
            other.call("read_member", member).await.unwrap_err()["code"],
            "DENIED"
        );
    }
    other.close().await;
    let terminal = published
        .iter()
        .map(|(identity, ..)| {
            (
                "RESEARCH",
                identity["run_id"].as_str().unwrap(),
                "COMPLETED",
            )
        })
        .collect::<Vec<_>>();
    queue.verify_all(&terminal).await;
    queue.close().await;
}

async fn prepare_during_research(
    queue: &Queue,
    host: &mut Operator,
    run: &str,
    binding: &Value,
    next: &Value,
    owner: &[i32],
) {
    // 首个派发已经写完，唯一普通位置已释放。只延迟输入 EOF，不改写原请求。
    let eof = host.hold_research_eof().await;
    queue.verify(run, "RUNNING").await;
    let active = queue.attempts(run, &["ACTIVE"]).await;
    let status = json!({"kind":"RESEARCH","run_id":run});
    let original = host.call("read_run", &status).await.unwrap();
    assert_eq!(original["attempt_id"], active[0].0);
    assert_eq!(original["attempt_state"], "ACTIVE");
    assert_eq!(queue.writer_sessions().await, owner);
    let claimed = research_heartbeat(queue, run, &active[0]).await;

    let frozen = host.call("prepare_research", next).await.unwrap();
    let preparation = json!({"preparation_command_id":next["preparation_command_id"]});
    let ready = host
        .call("observe_research_preparation", &preparation)
        .await
        .unwrap();
    assert_eq!(ready["state"], "READY");
    assert_eq!(ready["command_id"], next["command_id"]);
    assert_eq!(ready["outputs"], frozen);
    let work = derived_run("RESEARCH", next["command_id"].as_str().unwrap());
    let generation = required("ONLYALPHA_STORAGE_TEST_RUNTIME_GENERATION");
    let bound = crate::runtime_generation::deployment(
        &binary("A"),
        &["runtime-generation", "observe", &work, &generation],
    )
    .unwrap();
    assert_eq!(bound["binding"], frozen["runtime_work_binding"]);
    assert_eq!(bound["binding"]["work_id"], work);
    assert_eq!(bound["binding"]["generation_fingerprint"], generation);
    assert_eq!(
        bound["binding"]["previous_event_fingerprint"],
        binding["event_fingerprint"]
    );
    assert_eq!(bound["release"], Value::Null);
    queue.verify(run, "RUNNING").await;

    // 必须在 B 的真实绑定之后提交一次 A 的续租。按 ADR 0158 等一轮加调度和事务上限。
    let beat = research_heartbeat(queue, run, &active[0]).await;
    assert!(beat >= claimed);
    timeout(Duration::from_secs(30 + 1 + 5), async {
        let mut poll = tokio::time::interval(Duration::from_millis(50));
        loop {
            poll.tick().await;
            let now = research_heartbeat(queue, run, &active[0]).await;
            assert!(now >= beat);
            if now > beat {
                break;
            }
        }
    })
    .await
    .expect("追加 B 的绑定后 A 未在原控制会话续租");
    assert_eq!(queue.writer_sessions().await, owner);
    assert_eq!(host.call("read_run", &status).await.unwrap(), original);
    drop(eof);
}

async fn research_heartbeat(
    queue: &Queue,
    run: &str,
    active: &(String, String),
) -> std::time::SystemTime {
    let row = queue
        .client
        .query_one(
            "SELECT last_heartbeat_at,pg_catalog.pg_try_advisory_xact_lock(1329199301,5)
         FROM public.research_run_attempt
         WHERE run_id=$1::text::uuid AND attempt_id=$2::text::uuid
           AND worker_instance_id=$3::text::uuid AND attempt_number=1 AND state='ACTIVE'
           AND finished_at IS NULL AND lease_expires_at>clock_timestamp()
           AND lease_expires_at=last_heartbeat_at+interval '120 seconds'",
            &[&run, &active.0, &active.1],
        )
        .await
        .unwrap();
    assert!(!row.get::<_, bool>(1), "另一会话取得了单写权");
    row.get(0)
}
