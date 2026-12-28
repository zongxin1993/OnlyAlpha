//! 写者逐件对比已核验的候选，独立读者从同一快照重新构造和校验全部正式内容。
use super::*;
use crate::admission::{CommandId, backtest_result_plan};
use tokio_postgres::Row;

pub(super) struct Scope<'a> {
    namespace: &'a str,
    owner: &'a str,
    kind: RunCommandKind,
    run: &'a CommandId,
}

struct Header {
    sample: Option<Value>,
    binding: Value,
    binding_id: String,
    winner: AttemptIdentity,
    manifest: String,
    fingerprint: String,
    ids: References,
    causal: Option<Vec<String>>,
}

/// 一次快照内已授权的原件，尚未通过正文复核。不能交付给调用方。
pub(super) struct Captured {
    run: CommandId,
    head: Header,
    members: Vec<Member>,
    digests: Vec<String>,
}

impl Captured {
    /// 验算只使用快照内的原件，不再访问数据库，也不占用控制会话或异步执行线程。
    #[cfg(test)]
    pub(super) async fn verify(self) -> Result<Published> {
        Ok(self.verify_retaining(()).await?.0)
    }

    pub(super) async fn verify_retaining<T: Send + 'static>(
        self,
        retained: T,
    ) -> Result<(Published, T)> {
        tokio::task::spawn_blocking(move || {
            let statistics = self
                .head
                .verify_members(&self.run, &self.members, &self.digests)?;
            Ok((
                Published {
                    statistics,
                    binding: self.head.binding,
                    members: self.members,
                    fingerprint: self.head.fingerprint,
                    attempt: self.head.winner.attempt,
                },
                retained,
            ))
        })
        .await
        .map_err(|_| Error::Storage(StorageError::Unavailable))?
    }
}

pub(super) fn joined(
    join: &Value,
    run: &CommandId,
    generation: &str,
    attempt: &CommandId,
    worker: &str,
    number: i32,
    fence: i64,
) -> bool {
    join == &json!({"run_id":run.as_str(),"generation":generation,
        "attempt_id":attempt.as_str(),"worker_id":worker,"attempt_number":number,"fence":fence})
}

fn valid(condition: bool) -> Result<()> {
    if condition {
        Ok(())
    } else {
        Err(Error::Integrity)
    }
}

fn verify_copy(member: &Member, digest: &str, stored: (&str, &str, &str)) -> Result<()> {
    if stored == (member.descriptor.as_str(), member.content.as_str(), digest) {
        Ok(())
    } else {
        Err(Error::Conflict)
    }
}

fn check_closure(
    completed: bool,
    published: bool,
    members: i64,
    winners: i64,
    empty_references: bool,
) -> Result<()> {
    if completed {
        valid(published && members == 4 && winners == 1)
    } else {
        valid(!published && members == 0 && winners == 0 && empty_references)?;
        Err(Error::NotPublished)
    }
}

fn checked(raw: &str, digest: &str, limit: usize) -> Result<Value> {
    let value = parse_record(raw.as_bytes(), limit).map_err(|_| Error::Integrity)?;
    valid(canonical(&value).map_err(|_| Error::Integrity)?.1 == digest)?;
    Ok(value)
}

fn backtest_references(spec: &Value, evidence: String, determinism: String) -> Result<References> {
    // Runtime 的 strategy_definition 对应已冻结的定义摘要，区别于策略发布修订。
    let strategy_definition = spec["strategy_fingerprint"]
        .as_str()
        .filter(|value| onlyalpha_wasm_host::is_valid_sha256_hex(value))
        .ok_or(Error::Integrity)?;
    Ok(References::Backtest {
        evidence,
        determinism,
        strategy_definition: strategy_definition.to_owned(),
    })
}

fn verify_research_snapshot(market: &Value, spec: &Value) -> Result<()> {
    let expected = &spec["dataset_snapshot_fingerprint"];
    let manifest = &market["manifest"];
    let lineage = &market["lineage"];
    let revision = crate::admission::research_source_revision(manifest, lineage)
        .map_err(|_| Error::Integrity)?;
    let seal = &manifest["provenance"][0]["source_metadata"]["sealed_input"]["evidence"]["seal"];
    let seal_hash = seal["seal_id"]
        .as_str()
        .and_then(|id| id.strip_prefix("seal:"))
        .filter(|value| onlyalpha_wasm_host::is_valid_sha256_hex(value))
        .ok_or(Error::Integrity)?;
    valid(
        market["dataset_snapshot"] == *expected
            && lineage["dataset_snapshot_fingerprint"] == *expected
            && market["source_revision"] == revision
            && market["seals"] == json!([seal_hash])
            && market["rows"] == manifest["row_count"]
            && market["content"] == manifest["content_fingerprint"],
    )?;
    crate::research_dataset::verify_snapshot(manifest, expected).map_err(|_| Error::Integrity)
}

fn verify_research_factor(binding: &Value, spec: &Value) -> Result<()> {
    let [factor] = binding["factor_bindings"]
        .as_array()
        .ok_or(Error::Integrity)?
        .as_slice()
    else {
        return Err(Error::Integrity);
    };
    let authoring = &binding["authoring_generation"];
    let pin = "authoring_generation_fingerprint";
    let unsigned = onlyalpha_json::compact_without_root_member(authoring, pin)
        .map_err(|_| Error::Integrity)?;
    let ready = &authoring["ready"];
    let execution = &authoring["execution_binding"];
    valid(
        authoring["schema_version"] == 2
            && authoring["contract"] == "ONLYALPHA_NATIVE_AUTHORING_GENERATION_V2"
            && authoring[pin] == sha256_hex(&unsigned)
            && authoring[pin] == spec[pin]
            && authoring["factor"] == spec["revision"]
            && authoring["catalog_generation_fingerprint"]
                == spec["catalog_generation_fingerprint"]
            && execution == &spec["execution_binding"]
            && execution["runtime_generation_fingerprint"]
                == spec["runtime_generation_fingerprint"]
            && execution["artifact_sha256"] == spec["algorithm_artifact_fingerprint"]
            && factor["revision"] == spec["revision"]["revision_fingerprint"]
            && factor["expression"] == spec["candidate"]["expression"]
            && factor["expression_fingerprint"] == spec["candidate"]["graph_fingerprint"]
            && [
                ("program", "program_fingerprint"),
                ("parameters", "parameters_fingerprint"),
                ("certificate", "certificate_fingerprint"),
            ]
            .into_iter()
            .all(|(key, reference)| {
                factor[key]
                    .as_str()
                    .is_some_and(onlyalpha_wasm_host::is_valid_sha256_hex)
                    && factor[key] == ready[reference]
            }),
    )
}

impl Header {
    fn matches_execution(&self, run: &CommandId, join: &Value) -> Result<bool> {
        let winner = &self.winner;
        Ok(joined(
            join,
            run,
            self.binding["runtime_generation"]
                .as_str()
                .ok_or(Error::Integrity)?,
            &winner.attempt,
            &winner.worker,
            winner.number,
            winner.fence,
        ))
    }

    // publish 已核对候选与原 Claim。先核对持久赢家，再逐件核对清单和原文。
    fn verify_replay(&self, run: &CommandId, prepared: &Prepared) -> Result<()> {
        if !self.matches_execution(run, &prepared.join)? {
            return Err(Error::OwnershipLost);
        }
        if self.binding_id != prepared.binding_fingerprint
            || !self.matches(&prepared.inventory, &prepared.references)
        {
            return Err(Error::Conflict);
        }
        Ok(())
    }

    fn verify_members(
        &self,
        run: &CommandId,
        members: &[Member],
        digests: &[String],
    ) -> Result<Option<Value>> {
        let index = inventory(&self.binding_id, members)?;
        valid(index.digests == digests)?;
        let (ids, mut statistics) = publication::verify_with_statistics(&self.binding, members)
            .map_err(|_| Error::Integrity)?;
        let join = publication::join(members).map_err(|_| Error::Integrity)?;
        valid(self.matches(&index, &ids) && self.matches_execution(run, &join)?)?;
        match (&mut statistics, &self.sample) {
            (Some(Value::Object(stats)), Some(Value::Object(sample))) => {
                stats.extend(sample.clone())
            }
            (None, None) => {}
            _ => return Err(Error::Integrity),
        }
        Ok(statistics)
    }

    fn matches(&self, index: &Inventory, ids: &References) -> bool {
        self.manifest == index.manifest
            && self.fingerprint == index.fingerprint
            && self.ids == *ids
            && match ids {
                References::Research { .. } => {
                    self.causal.as_deref() == Some(std::slice::from_ref(&index.causal))
                }
                References::Backtest { .. } => self.causal.is_none(),
            }
    }
}

impl<'a> Scope<'a> {
    pub(super) fn new(
        namespace: &'a str,
        owner: &'a str,
        kind: RunCommandKind,
        run: &'a CommandId,
    ) -> Self {
        Self {
            namespace,
            owner,
            kind,
            run,
        }
    }

    async fn header(
        &self,
        tx: &Transaction<'_>,
        reader: Option<&mut MemoryReservation>,
    ) -> Result<Header> {
        let (table, job) = attempt::tables(self.kind);
        let fields = match self.kind {
            RunCommandKind::Research =>
                "r.origin_kind='GENERAL' AND r.specification_schema_version=6 AND r.revision=2
                    AND r.artifact_content_fingerprint=p.publication_fingerprint AS consistent,
                 r.research_result_fingerprint IS NULL AND r.artifact_content_fingerprint IS NULL
                    AND cardinality(r.calculation_execution_evidence_fingerprints)=0 AS empty_references,
                 r.research_result_fingerprint AS scientific, r.calculation_execution_evidence_fingerprints AS causal",
            RunCommandKind::Backtest =>
                "r.specification_schema_version=4 AND r.admission_resolution_schema_version=3
                    AND r.last_attempt_number=p.attempt_number AND r.revision=p.attempt_number::bigint+1
                    AND r.result_fingerprint=p.publication_fingerprint AS consistent,
                 r.result_fingerprint IS NULL AND r.evidence_fingerprint IS NULL
                    AND r.determinism_fingerprint IS NULL AS empty_references,
                 r.evidence_fingerprint AS evidence, r.determinism_fingerprint AS determinism,
                 CASE WHEN octet_length(r.admission_resolution_payload::text)<=8388608
                    THEN r.admission_resolution_payload::text END AS admission",
        };
        let row = tx
            .query_opt(
                &format!(
                    "SELECT b.binding_fingerprint,b.payload,b.specification_fingerprint,b.admission_fingerprint,
            r.state,(SELECT count(*) FROM public.{table}_attempt a
                WHERE a.run_id=r.run_id AND a.state='SUCCEEDED') AS winners,
            r.specification_fingerprint=b.specification_fingerprint
              AND r.admission_resolution_fingerprint=b.admission_fingerprint
              AND r.cancel_requested_at IS NULL AND r.failure_phase IS NULL
              AND r.failure_code IS NULL AND r.failure_detail IS NULL
              AND isfinite(r.queued_at) AND isfinite(r.started_at) AND isfinite(r.finished_at)
              AND r.queued_at<=r.started_at AND r.started_at<=r.finished_at
              AND p.binding_fingerprint=b.binding_fingerprint AS linked,
            CASE WHEN octet_length(r.specification_payload::text)<=8388608
                THEN r.specification_payload::text END AS spec,
            p.attempt_id::text,p.worker_id::text,p.attempt_number,p.fence,p.manifest_payload,
            p.publication_fingerprint,{fields}
            FROM public.job_frozen_binding b
            JOIN public.{table} r ON r.run_id=b.run_id
            LEFT JOIN public.job_publication p ON p.job_kind=b.job_kind AND p.run_id=b.run_id
            WHERE b.job_kind=$1 AND b.run_id=$2::text::uuid
              AND b.owner_id=$3 AND b.namespace_id=$4::text::uuid"
                ),
                &[&job, &self.run.as_str(), &self.owner, &self.namespace],
            )
            .await?;
        let Some(row) = row else {
            let exists = tx
                .query_one(
                    "SELECT EXISTS(SELECT FROM public.job_frozen_binding
                WHERE job_kind=$1 AND run_id=$2::text::uuid)",
                    &[&job, &self.run.as_str()],
                )
                .await?;
            return Err(if exists.try_get(0)? {
                Error::Denied
            } else {
                Error::MissingEvidence
            });
        };
        let count = tx
            .query_one(
                "SELECT COALESCE(sum(headers),0)::bigint,COALESCE(max(physical),0)::bigint,
                    COALESCE(bool_and(consistent),true),COALESCE(sum(bytes),0)::bigint,
                    COALESCE(max(bytes),0)::bigint
                 FROM (
                     SELECT count(*) FILTER (WHERE block_index=0) AS headers,
                            max(octet_length(content)) AS physical,
                            count(*)=COALESCE(sum(1::bigint+block_count) FILTER(WHERE block_index=0),0) AS consistent,
                            sum(octet_length(content)) AS bytes
                     FROM public.job_result_member WHERE job_kind=$1 AND run_id=$2::text::uuid
                     GROUP BY member_key
                 ) AS sizes",
                &[&job, &self.run.as_str()],
            )
            .await?;
        let n: i64 = count.try_get(0)?;
        let size = |index: usize| {
            usize::try_from(count.try_get::<_, i64>(index)?).map_err(|_| Error::Integrity)
        };
        let largest = size(1)?;
        valid(count.try_get(2)?)?;
        if n > 1024 || largest > publication::ROW_BYTES {
            return Err(Error::BudgetExceeded);
        }
        // 发布者已持有候选及物理传输额度，仅逐块比对。独立读者才会重建全文。
        if let Some(held) = reader {
            publication::charge_report(held, size(3)?, largest, size(4)?)
                .map_err(|_| Error::BudgetExceeded)?;
        }
        check_closure(
            row.try_get::<_, &str>("state")? == "COMPLETED",
            row.try_get::<_, Option<&str>>("attempt_id")?.is_some(),
            n,
            row.try_get("winners")?,
            row.try_get::<_, Option<bool>>("empty_references")? == Some(true),
        )?;
        valid(
            row.try_get::<_, Option<bool>>("consistent")? == Some(true)
                && row.try_get::<_, Option<bool>>("linked")? == Some(true),
        )?;
        let binding_id: String = row.try_get("binding_fingerprint")?;
        let (binding, ids, sample) = self.binding(&row, &binding_id)?;
        let winner = AttemptIdentity {
            attempt: CommandId::parse(row.try_get("attempt_id")?).map_err(|_| Error::Integrity)?,
            worker: row.try_get("worker_id")?,
            number: row.try_get("attempt_number")?,
            fence: row.try_get("fence")?,
        };
        winner.verify_winner(tx, self.kind, self.run).await?;
        let causal = match self.kind {
            RunCommandKind::Research => Some(row.try_get("causal")?),
            RunCommandKind::Backtest => None,
        };
        Ok(Header {
            sample,
            binding,
            binding_id,
            winner,
            ids,
            causal,
            manifest: row.try_get("manifest_payload")?,
            fingerprint: row.try_get("publication_fingerprint")?,
        })
    }

    fn binding(&self, row: &Row, id: &str) -> Result<(Value, References, Option<Value>)> {
        let body: &str = row.try_get("payload")?;
        let binding = checked(body, id, attempt::BINDING_LIMIT)?;
        let spec_id: &str = row.try_get("specification_fingerprint")?;
        let raw = row
            .try_get::<_, Option<&str>>("spec")?
            .ok_or(Error::BudgetExceeded)?;
        let spec = checked(raw, spec_id, 8 << 20)?;
        let work = &binding["runtime_work_binding"];
        valid(
            sha256_hex(body.as_bytes()) == id
                && binding["schema_version"] == 1
                && binding["scope"]
                    == json!({"namespace":self.namespace,"owner":self.owner,"run_id":self.run.as_str()})
                && binding["kind"] == attempt::tables(self.kind).1
                && binding["specification_fingerprint"] == spec_id
                && binding["runtime_generation"] == spec["runtime_generation_fingerprint"]
                && work["generation_fingerprint"] == binding["runtime_generation"]
                && work["actor"] == self.owner
                && work["work_id"] == self.run.as_str(),
        )?;
        let ids = match self.kind {
            RunCommandKind::Research => {
                valid(
                    sha256_hex(raw.as_bytes()) == spec_id
                        && spec["schema_version"] == 6
                        && spec["kind"] == "TIME_SERIES_FACTOR_RESEARCH"
                        && work["reason"] == "research"
                        && binding["target_expressions"] == json!([spec["target_expression"]])
                        && binding["execution_configuration"]
                            == canonical(&spec["study"]).map_err(|_| Error::Integrity)?.1
                        && binding["kernel_artifact"] == spec["algorithm_artifact_fingerprint"],
                )?;
                verify_research_snapshot(&binding["market"], &spec)?;
                verify_research_factor(&binding, &spec)?;
                References::Research {
                    scientific: row.try_get("scientific")?,
                }
            }
            RunCommandKind::Backtest => {
                let admission_id: &str = row.try_get("admission_fingerprint")?;
                let auth = checked(
                    row.try_get::<_, Option<&str>>("admission")?
                        .ok_or(Error::BudgetExceeded)?,
                    admission_id,
                    8 << 20,
                )?;
                valid(
                    spec["schema_version"] == 4
                        && spec["contract"] == "ONLYALPHA_BACKTEST_SPECIFICATION_V4"
                        && binding["contract"] == "ONLYALPHA_FROZEN_BACKTEST_V1"
                        && binding["admission_fingerprint"] == admission_id
                        && auth["contract"] == "ONLYALPHA_BACKTEST_ADMISSION_V3"
                        && (if spec["profile"] == "BTC_SPOT_NEXT_OPEN_BACKTEST_V1" {
                            binding.get("profile").is_none()
                                && spec.get("market").is_none()
                                && auth.get("profile").is_none()
                        } else {
                            (matches!((spec["profile"].as_str(),spec["market"].as_str(),spec["source"]["instrument_id"].as_str()),
                                (Some("BTC_SPOT_MINUTE_BACKTEST_V1"),Some("BINANCE_SPOT"),Some(id)) if crate::market_source::spot_pair(id))
                                || matches!(
                                    (
                                        spec["profile"].as_str(),
                                        spec["market"].as_str(),
                                        spec["source"]["instrument_id"].as_str()
                                    ),
                                    (
                                        Some("BTC_USDM_MINUTE_BACKTEST_V1"),
                                        Some("BINANCE_USDM"),
                                        Some("BTCUSDT-PERP.BINANCE")
                                    )
                                ))
                                && binding["profile"] == spec["profile"]
                                && binding["market"] == spec["market"]
                                && auth["profile"] == spec["profile"]
                                && auth["market"] == spec["market"]
                                && binding["strategy_fingerprint"] == spec["strategy_fingerprint"]
                                && binding["release_manifest_fingerprint"]
                                    == spec["release_manifest_fingerprint"]
                        })
                        && auth["schema_version"] == 3
                        && auth["specification_fingerprint"] == spec_id
                        && auth["owner"] == self.owner
                        && auth["namespace"] == self.namespace
                        && auth["run_id"] == self.run.as_str()
                        && auth["command_id"] == binding["command_id"]
                        && auth["runtime_work_binding"] == *work
                        && auth["preparation_command_id"] == binding["preparation_command_id"]
                        && auth["preparation_fingerprint"] == binding["preparation_fingerprint"]
                        && spec["preparation_fingerprint"] == binding["preparation_fingerprint"]
                        && binding["input_fingerprint"] == spec["input_fingerprint"]
                        && work["reason"] == "backtest"
                        && binding["result_plan"]
                            == backtest_result_plan(&spec["source"])
                                .map_err(|_| Error::Integrity)?,
                )?;
                backtest_references(&spec, row.try_get("evidence")?, row.try_get("determinism")?)?
            }
        };
        let sample = if self.kind == RunCommandKind::Backtest {
            let source = &spec["source"];
            Some(json!({
                "specification_fingerprint":spec_id,
                "strategy_revision_fingerprint":spec["strategy_revision"],
                "market_data_revision_fingerprint":crate::market_source::replay_revision(source).map_err(|_|Error::Integrity)?,
                "release_manifest_fingerprint":spec["release_manifest_fingerprint"],
                "instrument_id":source["instrument_id"],
                "start_ns":source["start_ns"].as_i64().ok_or(Error::Integrity)?.to_string(),
                "end_ns":source["end_ns"].as_i64().ok_or(Error::Integrity)?.to_string()
            }))
        } else {
            None
        };
        Ok((binding, ids, sample))
    }

    // 同一快照按主键读取，单次只接收一条有界原件。
    async fn member(&self, tx: &Transaction<'_>, key: &str, index: i32) -> Result<Row> {
        tx.query_opt(
            "SELECT descriptor,content,content_fingerprint,block_count FROM public.job_result_member
            WHERE job_kind=$1 AND run_id=$2::text::uuid AND member_key=$3 AND block_index=$4",
            &[&attempt::tables(self.kind).1, &self.run.as_str(), &key,&index],
        )
        .await?
        .ok_or(Error::Integrity)
    }

    pub(super) async fn verify_candidate(
        &self,
        tx: &Transaction<'_>,
        prepared: &Prepared,
    ) -> Result<()> {
        let head = self.header(tx, None).await?;
        head.verify_replay(self.run, prepared)?;
        for ((member, digest), layout) in prepared
            .members
            .iter()
            .zip(&prepared.inventory.digests)
            .zip(&prepared.inventory.layouts)
        {
            let header = (0i32, layout.header(&member.content), digest.as_str());
            for (index, body, pin) in std::iter::once(header).chain(layout.blocks(&member.content))
            {
                let row = self.member(tx, &member.key, index).await?;
                valid(row.try_get::<_, i32>("block_count")? == layout.count())?;
                let stored = (
                    row.try_get("descriptor")?,
                    row.try_get("content")?,
                    row.try_get("content_fingerprint")?,
                );
                if layout.count() == 0 {
                    verify_copy(member, digest, stored)?;
                } else if stored != (member.descriptor.as_str(), body, pin) {
                    return Err(Error::Conflict);
                }
            }
        }
        Ok(())
    }

    pub(super) async fn capture(
        &self,
        tx: &Transaction<'_>,
        held: &mut MemoryReservation,
    ) -> Result<Captured> {
        let head = self.header(tx, Some(held)).await?;
        let plan = head.binding["result_plan"]["members"]
            .as_array()
            .ok_or(Error::Integrity)?;
        valid(plan.len() == 4)?;
        let mut members = Vec::with_capacity(4);
        let mut digests = Vec::with_capacity(4);
        for descriptor in plan {
            let key = descriptor["key"].as_str().ok_or(Error::Integrity)?;
            valid(members.iter().all(|member: &Member| member.key != key))?;
            let row = self.member(tx, key, 0).await?;
            let count: i32 = row.try_get("block_count")?;
            let descriptor: String = row.try_get("descriptor")?;
            let stored: &str = row.try_get("content")?;
            let digest: String = row.try_get("content_fingerprint")?;
            let content = if count == 0 {
                stored.to_owned()
            } else {
                valid(
                    self.kind == RunCommandKind::Backtest
                        && sha256_hex(stored.as_bytes()) == digest,
                )?;
                let mut reader = blocks::Reader::new(stored, count)?;
                for i in 1..=count {
                    let part = self.member(tx, key, i).await?;
                    valid(
                        part.try_get::<_, i32>("block_count")? == count
                            && part.try_get::<_, &str>("descriptor")? == descriptor,
                    )?;
                    reader.push(
                        i,
                        part.try_get("content")?,
                        part.try_get("content_fingerprint")?,
                    )?;
                }
                reader.finish()?
            };
            members.push(Member {
                key: key.to_owned(),
                descriptor,
                content,
            });
            digests.push(digest);
        }
        Ok(Captured {
            run: self.run.clone(),
            head,
            members,
            digests,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::publication::research_candidate;

    fn research_row(binding: Value, prepared: &Prepared) -> Header {
        let References::Research { scientific } = &prepared.references else {
            panic!("expected research");
        };
        Header {
            sample: None,
            binding,
            binding_id: prepared.binding_fingerprint.clone(),
            winner: AttemptIdentity {
                attempt: CommandId::parse(&prepared.attempt).unwrap(),
                worker: prepared.join["worker_id"].as_str().unwrap().to_owned(),
                fence: 1,
                number: 1,
            },
            manifest: prepared.inventory.manifest.clone(),
            fingerprint: prepared.inventory.fingerprint.clone(),
            ids: References::Research {
                scientific: scientific.clone(),
            },
            causal: Some(vec![prepared.inventory.causal.clone()]),
        }
    }

    #[test]
    fn research_snapshot_rejects_a_consistently_replaced_source_revision() {
        let (binding, _) = research_candidate(&"a".repeat(64));
        let mut market = binding["market"].clone();
        let digest = |v: &Value| canonical(v).unwrap().1;
        let source = &mut market["manifest"]["provenance"][0];
        source["instrument_id"] = json!("PROBE.ONLYALPHA");
        source["source_metadata"]["bar_construction_fingerprint"] = json!("1".repeat(64));
        let construction = |revision: &str, seal: &str| {
            digest(&json!([[
                "PROBE.ONLYALPHA",
                "1".repeat(64),
                revision,
                format!("seal:{seal}")
            ]]))
        };
        let original = construction(&"e".repeat(64), &"c".repeat(64));
        let manifest = &mut market["manifest"];
        manifest["definition_fingerprint"] = json!(digest(&manifest["definition"]));
        manifest["schema_version"] = json!(2);
        manifest["dataset_schema"] = json!({"columns":["instrument","close"]});
        manifest["dataset_schema_fingerprint"] = json!(digest(&manifest["dataset_schema"]));
        manifest["content_fingerprint"] = json!("3".repeat(64));
        manifest["construction_fingerprint"] = json!(original);
        let snapshot = digest(&json!({
            "schema_version":2,"definition_fingerprint":manifest["definition_fingerprint"],
            "dataset_schema_fingerprint":manifest["dataset_schema_fingerprint"],
            "content_fingerprint":manifest["content_fingerprint"],"row_count":12,
            "construction_fingerprint":original
        }));
        manifest["snapshot_fingerprint"] = json!(snapshot);
        market["content"] = json!("3".repeat(64));
        market["dataset_snapshot"] = json!(snapshot);
        market["lineage"]["dataset_snapshot_fingerprint"] = json!(snapshot);
        let spec = json!({"dataset_snapshot_fingerprint":snapshot});
        verify_research_snapshot(&market, &spec).unwrap();
        for key in ["definition", "dataset_schema"] {
            let mut changed = market.clone();
            changed["manifest"][key] = json!({});
            assert!(matches!(
                verify_research_snapshot(&changed, &spec),
                Err(Error::Integrity)
            ));
            changed["manifest"].as_object_mut().unwrap().remove(key);
            assert!(matches!(
                verify_research_snapshot(&changed, &spec),
                Err(Error::Integrity)
            ));
        }

        for (revision, seal) in [
            ("f".repeat(64), "c".repeat(64)),
            ("e".repeat(64), "b".repeat(64)),
        ] {
            let mut changed = market.clone();
            let id = format!("market-data-revision:{revision}");
            let evidence = &mut changed["manifest"]["provenance"][0]["source_metadata"]["sealed_input"]
                ["evidence"];
            evidence["revision"] = json!({"revision_id":id,"fingerprint":revision});
            evidence["seal"] = json!({"revision_id":id,"revision_fingerprint":revision,"seal_id":format!("seal:{seal}")});
            changed["source_revision"] = json!(revision);
            changed["seals"] = json!([seal]);
            changed["lineage"]["market_data_revision_bindings"][0] =
                json!({"revision_id":id,"revision_fingerprint":revision});
            changed["manifest"]["construction_fingerprint"] = json!(construction(&revision, &seal));
            crate::admission::research_source_revision(&changed["manifest"], &changed["lineage"])
                .unwrap();
            assert!(matches!(
                verify_research_snapshot(&changed, &spec),
                Err(Error::Integrity)
            ));
        }
    }

    #[test]
    fn resealed_research_must_match_the_original_authoring_generation() {
        let (mut binding, mut prepared) = research_candidate(&"a".repeat(64));
        let run = CommandId::parse(binding["scope"]["run_id"].as_str().unwrap()).unwrap();
        let factor = &mut binding["factor_bindings"][0];
        factor["program"] = json!("b".repeat(64));
        factor["certificate"] = json!("c".repeat(64));
        let mut authoring = json!({
            "schema_version":2, "contract":"ONLYALPHA_NATIVE_AUTHORING_GENERATION_V2",
            "factor":{"factor_id":"mean","revision_fingerprint":factor["revision"]},
            "ready":{"program_fingerprint":factor["program"],"parameters_fingerprint":factor["parameters"],
                "certificate_fingerprint":factor["certificate"],"proof_fingerprint":"e".repeat(64),
                "interface_fingerprint":"f".repeat(64)},
            "catalog_generation_fingerprint":"1".repeat(64),
            "execution_binding":{"runtime_generation_fingerprint":"d".repeat(64),"artifact_sha256":"2".repeat(64)}
        });
        let pin = "authoring_generation_fingerprint";
        authoring[pin] = json!(canonical(&authoring).unwrap().1);
        let spec = json!({
            "revision":authoring["factor"],"authoring_generation_fingerprint":authoring[pin],
            "catalog_generation_fingerprint":authoring["catalog_generation_fingerprint"],
            "execution_binding":authoring["execution_binding"],"algorithm_artifact_fingerprint":"2".repeat(64),
            "runtime_generation_fingerprint":"d".repeat(64),
            "candidate":{"expression":factor["expression"],"graph_fingerprint":factor["expression_fingerprint"]}
        });
        binding["authoring_generation"] = authoring;
        binding["specification_fingerprint"] = json!(canonical(&spec).unwrap().1);

        // 重新计算绑定、因果正文、清单及 Run 引用，确保拒绝来自原规格与 READY 的关联。
        let check = |binding: Value, prepared: &mut Prepared| {
            let id = canonical(&binding).unwrap().1;
            let member = &mut prepared.members[1];
            let mut cause =
                parse_record(member.content.as_bytes(), publication::ROW_BYTES).unwrap();
            cause["binding"] = json!(id);
            member.content = canonical(&cause).unwrap().0;
            prepared.binding_fingerprint = id;
            prepared.inventory =
                inventory(&prepared.binding_fingerprint, &prepared.members).unwrap();
            let row = research_row(binding, prepared);
            row.verify_members(&run, &prepared.members, &prepared.inventory.digests)
                .unwrap();
            verify_research_factor(&row.binding, &spec)
        };
        check(binding.clone(), &mut prepared).unwrap();
        for key in ["program", "certificate"] {
            let mut changed = binding.clone();
            changed["factor_bindings"][0][key] = json!("9".repeat(64));
            assert!(
                matches!(check(changed, &mut prepared), Err(Error::Integrity)),
                "{key}"
            );
        }
        // 参数属于科学计划，连同报告和科学结果一并换成另一套内部自洽的原件。
        let mut changed = binding.clone();
        changed["factor_bindings"][0]["parameters"] = json!("9".repeat(64));
        let (_, mut other) = research_candidate(&"9".repeat(64));
        assert!(matches!(check(changed, &mut other), Err(Error::Integrity)));
        let mut missing = binding.clone();
        missing["factor_bindings"][0]
            .as_object_mut()
            .unwrap()
            .remove("certificate");
        assert!(matches!(
            check(missing, &mut prepared),
            Err(Error::Integrity)
        ));
        let mut changed = binding.clone();
        changed["authoring_generation"]["ready"]["proof_fingerprint"] = json!("9".repeat(64));
        assert!(matches!(
            check(changed.clone(), &mut prepared),
            Err(Error::Integrity)
        ));
        let authoring = &mut changed["authoring_generation"];
        authoring.as_object_mut().unwrap().remove(pin);
        authoring[pin] = json!(canonical(authoring).unwrap().1);
        assert!(matches!(
            check(changed, &mut prepared),
            Err(Error::Integrity)
        ));
        binding
            .as_object_mut()
            .unwrap()
            .remove("authoring_generation");
        assert!(matches!(
            check(binding, &mut prepared),
            Err(Error::Integrity)
        ));
    }

    #[tokio::test]
    async fn captured_snapshot_requires_valid_originals_before_delivery() {
        let original = || {
            let (binding, prepared) = research_candidate(&"a".repeat(64));
            Captured {
                run: CommandId::parse(binding["scope"]["run_id"].as_str().unwrap()).unwrap(),
                head: research_row(binding, &prepared),
                members: prepared.members,
                digests: prepared.inventory.digests,
            }
        };
        let good = original();
        let expected = good.head.fingerprint.clone();
        assert_eq!(good.verify().await.unwrap().fingerprint, expected);
        let mut bad = original();
        bad.members[0].content.push(' ');
        assert!(matches!(bad.verify().await, Err(Error::Integrity)));
    }

    #[test]
    fn abandoned_reader_keeps_its_reservation_until_the_verifier_exits() {
        use crate::memory::{MemoryCharge, MemoryManager};
        use tokio::sync::oneshot;

        // 占住唯一的验算线程，确保读者放弃等待时原件仍在工作队列里。
        let runtime = tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        let (binding, prepared) = research_candidate(&"a".repeat(64));
        let captured = Captured {
            run: CommandId::parse(binding["scope"]["run_id"].as_str().unwrap()).unwrap(),
            head: research_row(binding, &prepared),
            members: prepared.members,
            digests: prepared.inventory.digests,
        };
        let manager = MemoryManager::new(1).unwrap();
        let held = manager.try_reserve(MemoryCharge::workspace(1)).unwrap();
        runtime.block_on(async {
            let (entered, ready) = oneshot::channel();
            let (release, wait) = oneshot::channel();
            let occupied = tokio::task::spawn_blocking(move || {
                entered.send(()).unwrap();
                let _ = wait.blocking_recv();
            });
            ready.await.unwrap();
            let (done, returned) = oneshot::channel::<()>();
            let mut read = Box::pin(captured.verify_retaining((held, done)));
            tokio::select! {
                biased;
                _ = &mut read => panic!("验算线程尚不可用"),
                _ = std::future::ready(()) => {}
            }
            drop(read);
            assert_eq!(manager.usage().available_bytes(), 0);
            release.send(()).unwrap();
            occupied.await.unwrap();
            assert!(returned.await.is_err());
            assert_eq!(manager.usage().available_bytes(), 1);
        });
    }

    #[test]
    fn cold_read_binds_all_four_research_members_to_the_original_winner_and_run() {
        let (binding, mut original) = research_candidate(&"a".repeat(64));
        let run = CommandId::parse(binding["scope"]["run_id"].as_str().unwrap()).unwrap();
        let mut row = research_row(binding, &original);
        let members = &mut original.members;
        let digests = &original.inventory.digests;
        row.verify_members(&run, members, digests).unwrap();
        assert!(
            row.verify_members(&run, &members[..3], &digests[..3])
                .is_err()
        );
        assert!(
            row.verify_members(&row.winner.attempt, members, digests)
                .is_err()
        );
        row.winner.fence += 1;
        assert!(row.verify_members(&run, members, digests).is_err());
        row.winner.fence -= 1;
        let (_, other) = research_candidate(&"b".repeat(64));
        assert_ne!(row.ids, other.references);
        let expected = std::mem::replace(&mut row.ids, other.references);
        assert!(row.verify_members(&run, members, digests).is_err());
        row.ids = expected;
        // 连同成员摘要、清单和总摘要一起替换，仍要校验正文与原因果链。
        members[0].content = members[3].content.clone();
        let replaced = inventory(&row.binding_id, members).unwrap();
        row.manifest = replaced.manifest;
        row.fingerprint = replaced.fingerprint;
        assert!(
            row.verify_members(&run, members, &replaced.digests)
                .is_err()
        );
    }

    #[test]
    fn late_attempt_cannot_replay_another_winners_publication() {
        // River #1599：同一个 Run 再次运行时，原结果不能获得新 Attempt 的执行权。
        let (binding, original) = research_candidate(&"a".repeat(64));
        let run = CommandId::parse(binding["scope"]["run_id"].as_str().unwrap()).unwrap();
        let mut row = research_row(binding, &original);
        row.winner.number += 1;
        assert!(matches!(
            row.verify_replay(&run, &original),
            Err(Error::OwnershipLost)
        ));
        row.winner.number -= 1;
        row.winner.fence += 1;
        assert!(matches!(
            row.verify_replay(&run, &original),
            Err(Error::OwnershipLost)
        ));
    }

    #[test]
    fn same_winner_replay_requires_the_original_manifest_and_run_references() {
        let (binding, original) = research_candidate(&"a".repeat(64));
        let (_, other) = research_candidate(&"b".repeat(64));
        assert_eq!(other.join, original.join);
        let run = CommandId::parse(binding["scope"]["run_id"].as_str().unwrap()).unwrap();
        let mut row = research_row(binding, &original);
        row.verify_replay(&run, &original).unwrap();
        for (member, digest) in original.members.iter().zip(&original.inventory.digests) {
            verify_copy(
                member,
                digest,
                (&member.descriptor, &member.content, digest),
            )
            .unwrap();
            let changed = format!("{} ", member.content);
            assert!(matches!(
                verify_copy(member, digest, (&member.descriptor, &changed, digest)),
                Err(Error::Conflict)
            ));
        }
        assert!(matches!(
            row.verify_replay(&run, &other),
            Err(Error::Conflict)
        ));
        let expected = std::mem::replace(&mut row.ids, other.references);
        assert!(matches!(
            row.verify_replay(&run, &original),
            Err(Error::Conflict)
        ));
        row.ids = expected;
        row.fingerprint = other.inventory.fingerprint;
        assert!(matches!(
            row.verify_replay(&run, &original),
            Err(Error::Conflict)
        ));
    }

    #[test]
    fn incomplete_or_duplicate_success_is_not_an_absent_publication() {
        let check = check_closure;
        assert!(matches!(
            check(false, false, 0, 0, true),
            Err(Error::NotPublished)
        ));
        assert!(check(true, true, 4, 1, false).is_ok());
        for result in [
            check(false, false, 0, 1, true),
            check(false, false, 0, 0, false),
            check(false, false, 1, 0, true),
            check(false, true, 0, 0, true),
            check(true, false, 4, 1, false),
            check(true, true, 3, 1, false),
            check(true, true, 4, 2, false),
        ] {
            assert!(matches!(result, Err(Error::Integrity)));
        }
    }

    #[test]
    fn backtest_references_reject_another_definition_even_with_the_same_result_digests() {
        let actual = References::Backtest {
            evidence: "a".repeat(64),
            determinism: "b".repeat(64),
            strategy_definition: "c".repeat(64),
        };
        let expected = |spec: &Value| backtest_references(spec, "a".repeat(64), "b".repeat(64));
        let mut spec =
            json!({"strategy_fingerprint":"c".repeat(64),"strategy_revision":"d".repeat(64)});
        assert_eq!(expected(&spec).unwrap(), actual);
        spec["strategy_fingerprint"] = json!("e".repeat(64));
        assert_ne!(expected(&spec).unwrap(), actual);
        for bad in [Value::Null, json!("xx"), json!("A".repeat(64))] {
            spec["strategy_fingerprint"] = bad;
            assert!(matches!(expected(&spec), Err(Error::Integrity)));
        }
        assert!(matches!(expected(&json!({})), Err(Error::Integrity)));
    }

    #[test]
    fn published_references_must_match_verified_content_even_when_well_formed() {
        let (binding, original) = research_candidate(&"a".repeat(64));
        let mut row = research_row(binding, &original);
        let index = original.inventory;
        let scientific = original.references;
        assert!(row.matches(&index, &scientific));
        assert!(!row.matches(
            &index,
            &References::Research {
                scientific: "d".repeat(64)
            }
        ));
        row.causal = Some(vec![index.causal.clone(), "f".repeat(64)]);
        assert!(!row.matches(&index, &scientific));
        row.causal = None;
        assert!(!row.matches(&index, &scientific));
        row.ids = References::Backtest {
            evidence: "a".repeat(64),
            determinism: "b".repeat(64),
            strategy_definition: "c".repeat(64),
        };
        assert!(row.matches(&index, &row.ids));
        let changed = backtest_references(
            &json!({"strategy_fingerprint":"d".repeat(64)}),
            "a".repeat(64),
            "b".repeat(64),
        )
        .unwrap();
        assert!(!row.matches(&index, &changed));
        assert!(!row.matches(
            &index,
            &References::Backtest {
                evidence: "b".repeat(64),
                determinism: "a".repeat(64),
                strategy_definition: "c".repeat(64),
            }
        ));
        row.fingerprint = "f".repeat(64);
        assert!(!row.matches(&index, &row.ids));
    }
}
