use super::*;

const RUN: &str = "00000000-0000-4000-8000-000000000001";
const ATTEMPT: &str = "00000000-0000-4000-8000-000000000002";
const WORKER: &str = "00000000-0000-4000-8000-000000000003";
const FINISH: &str = "2026-01-01T00:00:03Z";

fn completed() -> Vec<SourceEvent> {
    let queued = json!({
        "run_id":RUN, "revision":0, "state":"QUEUED", "specification_schema_version":6,
        "specification_fingerprint":"0".repeat(64), "specification_payload":"{}",
        "admission_resolution_fingerprint":"1".repeat(64), "queued_at":"2026-01-01T00:00:00Z",
        "started_at":null, "cancel_requested_at":null, "finished_at":null,
        "research_result_fingerprint":null, "artifact_content_fingerprint":null,
        "failure_phase":null, "failure_code":null, "failure_detail":null,
        "calculation_execution_evidence_fingerprints":[], "authoring_provenance":null,
        "strategy_research_composition_fingerprint":null, "origin_kind":"GENERAL"
    });
    let mut running = queued.clone();
    running["state"] = json!("RUNNING");
    running["revision"] = json!(1);
    running["started_at"] = json!("2026-01-01T00:00:01Z");
    let active = json!({
        "attempt_id":ATTEMPT, "run_id":RUN, "attempt_number":1, "worker_instance_id":WORKER,
        "state":"ACTIVE", "claimed_at":"2026-01-01T00:00:01Z",
        "last_heartbeat_at":"2026-01-01T00:00:01Z", "lease_expires_at":"2026-01-01T00:02:01Z",
        "finished_at":null, "failure_phase":null, "failure_code":null, "failure_detail":null
    });
    let mut success = active.clone();
    success["state"] = json!("SUCCEEDED");
    success["finished_at"] = json!(FINISH);
    let mut done = running.clone();
    done["state"] = json!("COMPLETED");
    done["revision"] = json!(2);
    done["finished_at"] = json!(FINISH);
    done["research_result_fingerprint"] = json!("2".repeat(64));
    done["artifact_content_fingerprint"] = json!("3".repeat(64));
    done["calculation_execution_evidence_fingerprints"] = json!(["4".repeat(64)]);
    [
        ("RESEARCH_RUN", RUN, queued, "INSERT"),
        ("RESEARCH_RUN", RUN, running, "UPDATE"),
        ("RESEARCH_ATTEMPT", ATTEMPT, active, "INSERT"),
        ("RESEARCH_ATTEMPT", ATTEMPT, success, "UPDATE"),
        ("RESEARCH_RUN", RUN, done, "UPDATE"),
    ]
    .into_iter()
    .enumerate()
    .map(
        |(i, (family, locator, source_row, operation))| SourceEvent {
            index: i as i64 + 1,
            family: family.into(),
            locator: locator.into(),
            source_row,
            operation: operation.into(),
        },
    )
    .collect()
}

#[test]
fn completed_history_accepts_only_the_original_successful_attempt_and_finished_run() {
    let events = completed();
    lifecycle::verify(&events[..3]).unwrap();
    assert!(lifecycle::verify(&events[..4]).is_err());
    lifecycle::verify(&events).unwrap();
    for (event, key, value) in [
        (3, "worker_instance_id", json!(RUN)),
        (3, "state", json!("ACTIVE")),
        (4, "finished_at", json!("2026-01-01T00:00:00Z")),
        (3, "finished_at", json!("2026-01-01T00:00:00Z")),
        (3, "finished_at", json!("2026-01-01T00:02:01Z")),
        (4, "specification_fingerprint", json!("9".repeat(64))),
        (4, "research_result_fingerprint", Value::Null),
        (4, "artifact_content_fingerprint", Value::Null),
        (4, "calculation_execution_evidence_fingerprints", json!([])),
        (
            4,
            "calculation_execution_evidence_fingerprints",
            json!(["a".repeat(64), "a".repeat(64)]),
        ),
    ] {
        let mut broken = completed();
        broken[event].source_row[key] = value;
        assert!(lifecycle::verify(&broken).is_err(), "{event} {key}");
    }
}

#[test]
fn run_business_time_is_independent_of_the_winners_lease_clock() {
    for time in ["2026-01-01T00:00:02Z", "2026-01-01T00:03:00Z"] {
        let mut events = completed();
        events[4].source_row["finished_at"] = json!(time);
        lifecycle::verify(&events).unwrap();
    }
}

#[test]
fn projection_requires_the_frozen_binding_the_winner_and_all_four_original_members() {
    const PUBLICATION: &str = "8035eb75667f5fc9d55ab14c17068868312ecf1f5f8b4b58c23eb8f4da6aa4eb";
    let mut events = completed();
    events[4].source_row["artifact_content_fingerprint"] = json!(PUBLICATION);
    let success = publication::Success {
        run: &events[4].source_row,
        winner: &events[3].source_row,
        admission: AdmissionIdentity {
            subject: "b".repeat(64),
            binding: "a".repeat(64),
        },
    };
    // 四个预置描述符和正文摘要按 PG_JOB_RESULT_V1 独立计算清单 golden。
    let members = [
        ("calculation_values","6","3"),("causal_evidence","7","4"),
        ("research_report","8","5"),("statistics","9","6"),
    ].into_iter().map(|(key, descriptor, body)| json!({
        "key":key,"descriptor_fingerprint":descriptor.repeat(64),"content_fingerprint":body.repeat(64),
    })).collect::<Vec<_>>();
    let receipt = json!({
        "run_id":RUN,"revision":2,"winner":events[3].source_row,"finished_at":FINISH,
        "research_result_fingerprint":"2".repeat(64),"publication_fingerprint":PUBLICATION,
        "binding_fingerprint":"a".repeat(64),"members":members,
    });
    let record = success.record(&receipt).unwrap();
    assert_eq!(record["attempt_id"], ATTEMPT);
    assert_eq!(record["evaluation_subject_fingerprint"], "b".repeat(64));
    assert_eq!(record["causal_evidence_fingerprint"], "4".repeat(64));
    let mut wrong = receipt.clone();
    wrong["winner"]["attempt_id"] = json!(WORKER);
    assert_eq!(success.record(&wrong), Err(Error::Invalid));
    let mut wrong = receipt.clone();
    wrong["finished_at"] = json!("2026-01-01T00:00:04Z");
    assert_eq!(success.record(&wrong), Err(Error::Invalid));
    for key in [
        "binding_fingerprint",
        "publication_fingerprint",
        "research_result_fingerprint",
    ] {
        let mut wrong = receipt.clone();
        wrong[key] = json!("e".repeat(64));
        assert_eq!(success.record(&wrong), Err(Error::Invalid));
    }
    for index in 0..4 {
        let mut wrong = receipt.clone();
        wrong["members"][index]["content_fingerprint"] = json!("d".repeat(64));
        assert_eq!(success.record(&wrong), Err(Error::Invalid));
        wrong["members"].as_array_mut().unwrap().remove(index);
        assert_eq!(success.record(&wrong), Err(Error::Invalid));
    }
}
