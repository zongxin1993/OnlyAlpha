use onlyalpha_json::{Value, json};

use crate::admission::CommandId;

use super::{Error, Result, digest, pin, signed};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NoveltySubject(Value);

impl NoveltySubject {
    /// Called by the finite Research planner with identities from its resolved input owners.
    pub(crate) fn from_frozen_evaluation(record: Value) -> Result<Self> {
        const PINS: [&str; 8] = [
            "graph_fingerprint",
            "candidate_node_fingerprint",
            "candidate_fingerprint",
            "dataset_snapshot_fingerprint",
            "specification_fingerprint",
            "result_plan_fingerprint",
            "catalog_generation_fingerprint",
            "runtime_generation_fingerprint",
        ];
        if record.as_object().is_none_or(|object| object.len() != 12)
            || record["schema_version"].as_u64() != Some(1)
            || record["output_name"].as_str().is_none_or(str::is_empty)
            || record.get("authoring_generation_fingerprint").is_none()
        {
            return Err(Error::Invalid);
        }
        for key in PINS {
            pin(&record[key])?;
        }
        if !record["authoring_generation_fingerprint"].is_null() {
            pin(&record["authoring_generation_fingerprint"])?;
        }
        let statistics = record["statistics_fingerprints"]
            .as_array()
            .ok_or(Error::Invalid)?;
        if statistics.is_empty() || statistics.len() > 32 {
            return Err(Error::Invalid);
        }
        let digests = statistics.iter().map(pin).collect::<Result<Vec<_>>>()?;
        if digests.windows(2).any(|pair| pair[0] >= pair[1]) {
            return Err(Error::Invalid);
        }
        Ok(Self(record))
    }

    pub(super) fn fingerprint(&self) -> Result<String> {
        let mut value = self.0.clone();
        value["domain"] = json!("ONLYALPHA_EXACT_EVALUATION_INTENT_SUBJECT_V1");
        digest(&value)
    }

    pub(super) fn set_fingerprint(&self) -> Result<String> {
        digest(&json!({
            "domain": "ONLYALPHA_RESEARCH_EVALUATION_SUBJECT_SET_V1",
            "schema_version":1, "specification_fingerprint": self.0["specification_fingerprint"],
            "subjects": [self.0],
        }))
    }

    pub(super) fn guard_key(&self) -> Result<String> {
        subject_guard(&self.fingerprint()?)
    }
}

pub(super) fn subject_guard(subject: &str) -> Result<String> {
    digest(&json!({
        "domain":"onlyalpha.research.novelty-same-subject-guard-v1",
        "evaluation_subject_fingerprint":subject,
    }))
}

pub(super) fn project(source_manifest: Value, records: Vec<Value>) -> Result<Value> {
    // 原 cut 的投影只保留已核对的结果引用。未发布作业由原受理主题锁防重。
    let logical = digest(&json!({
        "projection_schema_version":7, "projector_algorithm_version":7, "records": records,
    }))?;
    let revision = digest(&json!({
        "source_cut_manifest_fingerprint": source_manifest["manifest_fingerprint"],
        "projection_schema_version":7, "projector_algorithm_version":7,
        "logical_digest":logical,
    }))?;
    Ok(json!({
        "projection_schema_version":7, "projector_algorithm_version":7, "records": records,
        "source_manifest":source_manifest, "logical_digest":logical, "revision_fingerprint":revision,
    }))
}

pub(super) fn absence_queries(
    subject: &NoveltySubject,
    projection: &Value,
) -> Result<(Value, Value)> {
    let expected = subject.fingerprint()?;
    for record in projection["records"].as_array().ok_or(Error::Invalid)? {
        if pin(&record["evaluation_subject_fingerprint"])? == expected {
            return Err(Error::Stale);
        }
    }
    let query = signed(
        json!({
            "query_schema_version":3, "projection_revision_fingerprint":projection["revision_fingerprint"],
            "query_kind":"EVALUATION_INTENT_EXACT",
            "exact_selector":{"selector_schema_version":1,"intent_subject":subject.0},
        }),
        "query_fingerprint",
        None,
    )?;
    let proof = signed(
        json!({
            "query_fingerprint":query["query_fingerprint"],
            "projection_revision_fingerprint":projection["revision_fingerprint"],
            "projection_logical_digest":projection["logical_digest"],
            "source_manifest_fingerprint":projection["source_manifest"]["manifest_fingerprint"],
            "proof_status":"CERTIFIED_NO_MATCH", "ordered_matches":[], "failure_code":null,
        }),
        "result_fingerprint",
        None,
    )?;
    Ok((query, proof))
}

pub(super) fn decision_group(
    command: &CommandId,
    subject: &NoveltySubject,
    projection: &Value,
    policy: &Value,
) -> Result<Value> {
    let (query, proof) = absence_queries(subject, projection)?;
    let policy_rule = policy["rules"]
        .as_array()
        .and_then(|rules| {
            rules
                .iter()
                .find(|rule| rule["condition"] == proof["proof_status"])
        })
        .ok_or(Error::Invalid)?;
    if policy_rule["outcome"] != "ADMIT" {
        return Err(Error::Unavailable);
    }
    let resolved = json!({
        "subject_type":"EXACT_EVALUATION", "evaluation_subject":subject.0,
        "qualification_binding":null, "related_failures":[],
    });
    let intent = digest(&json!({
        "domain":"onlyalpha.research.novelty-decision-intent-v2", "request_schema_version":2,
        "policy_id":policy["policy_id"], "policy_version":policy["policy_version"],
        "resolved_subject":resolved,
    }))?;
    let mut identity = resolved.clone();
    identity["domain"] = json!("onlyalpha.research.novelty-decision-subject-v2");
    let decision_subject = json!({
        "product_command_id":command.as_str(), "canonical_intent_fingerprint":intent,
        "resolved_subject":resolved, "subject_fingerprint":digest(&identity)?,
    });
    let witness = signed(
        json!({
            "schema_version":2, "subject":decision_subject, "policy_id":policy["policy_id"],
            "policy_version":policy["policy_version"], "policy_fingerprint":policy["policy_fingerprint"],
            "projection_schema_version":projection["projection_schema_version"],
            "projector_algorithm_version":projection["projector_algorithm_version"],
            "projection_revision_fingerprint":projection["revision_fingerprint"],
            "projection_logical_digest":projection["logical_digest"],
            "source_manifest":projection["source_manifest"],
            "proofs":[{"role":"EVALUATION","query":query,"proof":proof}],
            "negative_evidence":null,"negative_evidence_failure_code":null,
        }),
        "witness_fingerprint",
        Some("onlyalpha.research.novelty-decision-witness-v2"),
    )?;
    let decision = signed(
        json!({
            "schema_version":2, "product_command_id":command.as_str(),
            "canonical_intent_fingerprint":intent, "subject_type":"EXACT_EVALUATION",
            "subject_fingerprint":decision_subject["subject_fingerprint"],
            "policy_id":policy["policy_id"], "policy_version":policy["policy_version"],
            "policy_fingerprint":policy["policy_fingerprint"],
            "witness_fingerprint":witness["witness_fingerprint"],
            "derived_policy_condition":policy_rule["condition"], "outcome":policy_rule["outcome"],
            "reason_codes":["CERTIFIED_EVALUATION_ABSENCE"],
            "ordered_proof_references":[proof["result_fingerprint"]],
        }),
        "decision_fingerprint",
        Some("onlyalpha.research.novelty-decision-v2"),
    )?;
    signed(
        json!({
            "schema_version":1, "product_command_id":command.as_str(),
            "specification_fingerprint":subject.0["specification_fingerprint"],
            "subject_set_fingerprint":subject.set_fingerprint()?,
            "members":[{"decision":decision,"witness":witness}], "disposition":"ACTIONABLE",
        }),
        "group_fingerprint",
        Some("onlyalpha.research.novelty-decision-group-v1"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absence_requires_a_distinct_subject_in_the_verified_cut() {
        let a = NoveltySubject(json!({"test_input":"A"}));
        let b = NoveltySubject(json!({"test_input":"B"}));
        let projection = json!({"records":[{
            "evaluation_subject_fingerprint":a.fingerprint().unwrap()
        }]});
        assert_eq!(absence_queries(&a, &projection), Err(Error::Stale));
        let (_, proof) = absence_queries(&b, &projection).unwrap();
        assert_eq!(proof["proof_status"], "CERTIFIED_NO_MATCH");
        assert_eq!(
            absence_queries(&b, &json!({"records":[{}]})),
            Err(Error::Invalid)
        );
    }
}
