//! Reconstruct only the selected journal prefix. A later Run state must never
//! be used to fill gaps in a historical source cut.
use super::{Error, Result, SourceEvent};
use crate::storage::{
    attempt::{Failure, MAX_ATTEMPTS, advances_heartbeat, retryable},
    uuid4,
};
use onlyalpha_domain::time::OnlyUtcDateTime;
use onlyalpha_json::Value;
use std::collections::BTreeMap;

const RUN_FIELDS: &[&str] = &[
    "run_id",
    "revision",
    "state",
    "specification_schema_version",
    "specification_fingerprint",
    "specification_payload",
    "admission_resolution_fingerprint",
    "queued_at",
    "started_at",
    "cancel_requested_at",
    "finished_at",
    "research_result_fingerprint",
    "artifact_content_fingerprint",
    "failure_phase",
    "failure_code",
    "failure_detail",
    "calculation_execution_evidence_fingerprints",
    "authoring_provenance",
    "strategy_research_composition_fingerprint",
    "origin_kind",
];
const ATTEMPT_FIELDS: &[&str] = &[
    "attempt_id",
    "run_id",
    "attempt_number",
    "worker_instance_id",
    "state",
    "claimed_at",
    "last_heartbeat_at",
    "lease_expires_at",
    "finished_at",
    "failure_phase",
    "failure_code",
    "failure_detail",
];

fn check(valid: bool) -> Result<()> {
    if valid { Ok(()) } else { Err(Error::Invalid) }
}

fn fields(row: &Value, names: &[&str]) -> Result<()> {
    check(row.as_object().is_some_and(|object| {
        object.len() == names.len() && names.iter().all(|name| object.contains_key(*name))
    }))
}

fn text<'a>(row: &'a Value, key: &str) -> Result<&'a str> {
    row[key].as_str().ok_or(Error::Invalid)
}

fn timestamp(row: &Value, field: &str) -> Result<i128> {
    Ok(text(row, field)?
        .parse::<OnlyUtcDateTime>()
        .map_err(|_| Error::Invalid)?
        .timestamp()
        .total_nanoseconds())
}

fn unchanged(previous: &Value, current: &Value, allowed: &[&str]) -> Result<()> {
    check(
        previous
            .as_object()
            .ok_or(Error::Invalid)?
            .iter()
            .all(|(key, value)| allowed.contains(&key.as_str()) || current.get(key) == Some(value)),
    )
}

fn failure(row: &Value, expected: Option<(&str, &str, &str)>) -> Result<()> {
    let actual = (
        &row["failure_phase"],
        &row["failure_code"],
        &row["failure_detail"],
    );
    check(match expected {
        None => actual.0.is_null() && actual.1.is_null() && actual.2.is_null(),
        Some((phase, code, detail)) => actual.0 == phase && actual.1 == code && actual.2 == detail,
    })
}

fn failure_reason(row: &Value) -> Result<(&'static str, &'static str, &'static str)> {
    let code = text(row, "failure_code")?;
    [
        Failure::Start,
        Failure::Process,
        Failure::Handshake,
        Failure::Protocol,
        Failure::Execution,
    ]
    .into_iter()
    .map(Failure::reason)
    .find(|reason| reason.1 == code)
    .ok_or(Error::Invalid)
}

struct Run<'a> {
    current: &'a Value,
    last: Option<&'a Value>,
    count: i32,
}

impl<'a> Run<'a> {
    fn create(row: &'a Value) -> Result<Self> {
        fields(row, RUN_FIELDS)?;
        timestamp(row, "queued_at")?;
        check(
            row["started_at"].is_null()
                && row["cancel_requested_at"].is_null()
                && row["finished_at"].is_null()
                && row["authoring_provenance"].is_null()
                && row["strategy_research_composition_fingerprint"].is_null()
                && row["calculation_execution_evidence_fingerprints"]
                    .as_array()
                    .is_some_and(Vec::is_empty),
        )?;
        failure(row, None)?;
        Ok(Self {
            current: row,
            last: None,
            count: 0,
        })
    }

    fn update(&mut self, row: &'a Value) -> Result<()> {
        fields(row, RUN_FIELDS)?;
        let previous = self.current;
        check(
            previous["revision"].as_u64().and_then(|n| n.checked_add(1))
                == row["revision"].as_u64(),
        )?;
        let from = text(previous, "state")?;
        let to = text(row, "state")?;
        let mut cause = None;
        let edge = match (from, to) {
            ("QUEUED", "RUNNING") => {
                check(timestamp(row, "started_at")? >= timestamp(row, "queued_at")?)?;
                "started_at"
            }
            ("RUNNING", "CANCEL_REQUESTED") => {
                check(
                    self.last
                        .is_some_and(|a| a["state"] == "ACTIVE" || retry_pending(a, self.count))
                        && timestamp(row, "cancel_requested_at")? >= timestamp(row, "started_at")?,
                )?;
                "cancel_requested_at"
            }
            ("QUEUED", "CANCELLED") => {
                check(
                    self.last.is_none()
                        && timestamp(row, "finished_at")? >= timestamp(row, "queued_at")?,
                )?;
                "finished_at"
            }
            ("CANCEL_REQUESTED", "CANCELLED") => {
                let last = self.last.ok_or(Error::Missing)?;
                check(
                    (last["state"] == "CANCELLED"
                        || last["state"] == "EXPIRED"
                        || retry_pending(last, self.count))
                        && timestamp(row, "finished_at")? >= timestamp(row, "cancel_requested_at")?,
                )?;
                "finished_at"
            }
            ("RUNNING", "FAILED") => {
                let last = self.last.ok_or(Error::Missing)?;
                check(timestamp(row, "finished_at")? >= timestamp(row, "started_at")?)?;
                cause = Some(match text(last, "state")? {
                    "FAILED" if !retryable(text(last, "failure_code")?) => failure_reason(last)?,
                    "EXPIRED" | "FAILED" if self.count == MAX_ATTEMPTS => (
                        "OPERATIONAL",
                        "ATTEMPT_LIMIT_EXHAUSTED",
                        "研究作业已用尽尝试次数",
                    ),
                    _ => return Err(Error::Invalid),
                });
                "finished_at"
            }
            ("RUNNING", "COMPLETED") => {
                let last = self.last.ok_or(Error::Missing)?;
                // Run 用业务时钟。Attempt 已在自身的数据库租约窗口内核验。
                check(
                    last["state"] == "SUCCEEDED"
                        && timestamp(row, "finished_at")? >= timestamp(row, "started_at")?,
                )?;
                super::pin(&row["research_result_fingerprint"])?;
                super::pin(&row["artifact_content_fingerprint"])?;
                let [causal] = row["calculation_execution_evidence_fingerprints"]
                    .as_array()
                    .ok_or(Error::Invalid)?
                    .as_slice()
                else {
                    return Err(Error::Invalid);
                };
                super::pin(causal)?;
                unchanged(
                    previous,
                    row,
                    &[
                        "revision",
                        "state",
                        "finished_at",
                        "research_result_fingerprint",
                        "artifact_content_fingerprint",
                        "calculation_execution_evidence_fingerprints",
                    ],
                )?;
                self.current = row;
                return Ok(());
            }
            _ => return Err(Error::Invalid),
        };
        unchanged(
            previous,
            row,
            &[
                "revision",
                "state",
                edge,
                "failure_phase",
                "failure_code",
                "failure_detail",
            ],
        )?;
        failure(row, cause)?;
        self.current = row;
        Ok(())
    }

    fn attempt(&mut self, event: &'a SourceEvent) -> Result<()> {
        let row = &event.source_row;
        fields(row, ATTEMPT_FIELDS)?;
        let run = text(self.current, "state")?;
        let state = text(row, "state")?;
        let claimed = timestamp(row, "claimed_at")?;
        let beat = timestamp(row, "last_heartbeat_at")?;
        let expires = timestamp(row, "lease_expires_at")?;
        check(
            beat >= claimed
                && expires - beat == 120_000_000_000
                && uuid4(text(row, "worker_instance_id")?),
        )?;
        if event.operation == "INSERT" {
            check(
                run == "RUNNING"
                    && state == "ACTIVE"
                    && self.count < MAX_ATTEMPTS
                    && claimed == beat
                    && row["attempt_number"] == self.count + 1,
            )?;
            if let Some(previous) = self.last {
                check(
                    (previous["state"] == "EXPIRED" || retry_pending(previous, self.count))
                        && timestamp(previous, "finished_at")? <= claimed,
                )?;
            }
            self.count += 1;
        } else {
            let last = self.last.ok_or(Error::Missing)?;
            check(
                event.operation == "UPDATE"
                    && last["state"] == "ACTIVE"
                    && matches!(run, "RUNNING" | "CANCEL_REQUESTED"),
            )?;
            if state == "ACTIVE" {
                unchanged(last, row, &["last_heartbeat_at", "lease_expires_at"])?;
                check(
                    run == "RUNNING"
                        && advances_heartbeat(
                            timestamp(last, "last_heartbeat_at")?,
                            beat,
                            timestamp(last, "lease_expires_at")?,
                        ),
                )?;
            } else {
                unchanged(
                    last,
                    row,
                    &[
                        "state",
                        "finished_at",
                        "failure_phase",
                        "failure_code",
                        "failure_detail",
                    ],
                )?;
            }
        }
        let cause = match (run, state) {
            (_, "ACTIVE") => {
                check(row["finished_at"].is_null())?;
                None
            }
            (_, "EXPIRED") => {
                check(timestamp(row, "finished_at")? >= expires)?;
                Some(("OPERATIONAL", "LEASE_EXPIRED", "租约已过期"))
            }
            ("CANCEL_REQUESTED", "CANCELLED") | ("RUNNING", "SUCCEEDED") => {
                check((beat..expires).contains(&timestamp(row, "finished_at")?))?;
                None
            }
            ("RUNNING", "FAILED") => {
                check((beat..expires).contains(&timestamp(row, "finished_at")?))?;
                Some(failure_reason(row)?)
            }
            _ => return Err(Error::Invalid),
        };
        failure(row, cause)?;
        self.last = Some(row);
        Ok(())
    }

    fn complete(&self) -> Result<()> {
        check(match text(self.current, "state")? {
            "RUNNING" | "CANCEL_REQUESTED" => self
                .last
                .is_some_and(|a| a["state"] == "ACTIVE" || retry_pending(a, self.count)),
            "CANCELLED" | "FAILED" | "QUEUED" => self.last.is_none_or(|a| a["state"] != "ACTIVE"),
            "COMPLETED" => self.last.is_some_and(|a| a["state"] == "SUCCEEDED"),
            _ => false,
        })
    }
}

fn retry_pending(row: &Value, count: i32) -> bool {
    count < MAX_ATTEMPTS
        && row["state"] == "FAILED"
        && row["failure_code"].as_str().is_some_and(retryable)
}

pub(super) fn verify(events: &[SourceEvent]) -> Result<()> {
    let mut runs = BTreeMap::<&str, Run<'_>>::new();
    for event in events {
        let row = &event.source_row;
        match event.family.as_str() {
            "RESEARCH_RUN" if event.operation == "UPDATE" => {
                runs.get_mut(event.locator.as_str())
                    .ok_or(Error::Missing)?
                    .update(row)?;
            }
            "RESEARCH_RUN" => {
                check(runs.insert(&event.locator, Run::create(row)?).is_none())?;
            }
            "RESEARCH_ATTEMPT" => {
                runs.get_mut(text(row, "run_id")?)
                    .ok_or(Error::Missing)?
                    .attempt(event)?;
            }
            _ => {}
        }
    }
    for run in runs.values() {
        run.complete()?;
    }
    Ok(())
}
