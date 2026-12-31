//! 本人的回测和研究历史。固定 Run 快照，逐项按原来源查最新授权，不取结果成员。
use super::*;
use crate::{
    admission::{check_backtest_selection, directory::page_arguments, exact_fields, strategy_id},
    market_source::references::run_visible,
    runtime_generation::{BACKTEST_PROFILE, MINUTE_SPOT_PROFILE, MINUTE_USDM_PROFILE},
    storage::{AuthorityTransaction, OriginalPreparation, read_preparation_record},
};
use sha2::{Digest, Sha256};

mod research;
#[cfg(test)]
pub(crate) use research::assert_research_history;
pub(crate) use research::{research_history, validate_research_history_query};

const KIND: RunCommandKind = RunCommandKind::Backtest;

struct Query<'a> {
    kind: RunCommandKind,
    filters: Value,
    start: Option<i64>,
    end: Option<i64>,
    limit: usize,
    after: &'a str,
    cursor: Option<&'a str>,
}

impl<'a> Query<'a> {
    fn parse(body: &'a Value) -> std::result::Result<Self, AdmissionError> {
        Self::for_kind(body, KIND)
    }

    fn fields(kind: RunCommandKind) -> [&'static str; 3] {
        match kind {
            RunCommandKind::Backtest => ["strategy_id", "strategy_revision_fingerprint", "market"],
            RunCommandKind::Research => {
                ["factor_id", "factor_revision_fingerprint", "instrument_id"]
            }
        }
    }

    fn for_kind(
        body: &'a Value,
        kind: RunCommandKind,
    ) -> std::result::Result<Self, AdmissionError> {
        use AdmissionError::Invalid;
        let [asset, revision, market] = Self::fields(kind);
        exact_fields(
            body,
            &[
                asset, revision, market, "state", "start_ns", "end_ns", "limit", "cursor",
            ],
        )?;
        let optional = |key: &str| match &body[key] {
            Value::Null => Ok(None),
            v => v.as_str().map(Some).ok_or(Invalid),
        };
        match kind {
            RunCommandKind::Backtest => {
                if !body[asset].is_null() {
                    strategy_id(&body[asset])?;
                }
                if !matches!(
                    optional(market)?,
                    None | Some("BINANCE_SPOT" | "BINANCE_USDM")
                ) {
                    return Err(Invalid);
                }
            }
            RunCommandKind::Research => {
                if optional(asset)?.is_some_and(|s| !crate::factor_confirmation::valid_factor_id(s))
                    || optional(market)?.is_some_and(|s| !research::valid_instrument(s))
                {
                    return Err(Invalid);
                }
            }
        }
        if optional(revision)?.is_some_and(|s| !onlyalpha_wasm_host::is_valid_sha256_hex(s))
            || !matches!(
                optional("state")?,
                None | Some(
                    "QUEUED"
                        | "RUNNING"
                        | "CANCEL_REQUESTED"
                        | "COMPLETED"
                        | "FAILED"
                        | "CANCELLED"
                )
            )
        {
            return Err(Invalid);
        }
        let time = |key| {
            optional(key)?
                .map(|raw| {
                    raw.parse::<i64>()
                        .ok()
                        .filter(|n| *n >= 0 && n.to_string() == raw)
                        .ok_or(Invalid)
                })
                .transpose()
        };
        let (start, end) = (time("start_ns")?, time("end_ns")?);
        if start.zip(end).is_some_and(|(a, b)| a >= b) {
            return Err(Invalid);
        }
        let limit = body["limit"]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .ok_or(Invalid)?;
        let cursor = optional("cursor")?;
        let after = page_arguments(limit, cursor)?;
        let mut filters = body.clone();
        filters["cursor"] = Value::Null;
        Ok(Self {
            kind,
            filters,
            start,
            end,
            limit: limit as usize,
            after,
            cursor,
        })
    }

    fn matches(&self, item: &Value, start: i64, end: i64) -> bool {
        let filters = &self.filters;
        self.start.is_none_or(|a| a < end)
            && self.end.is_none_or(|b| start < b)
            && (filters["state"].is_null() || filters["state"] == item["run"]["state"])
            && Self::fields(self.kind)
                .iter()
                .all(|&k| filters[k].is_null() || filters[k] == item[k])
    }
}

pub(crate) fn validate_history_query(body: &Value) -> std::result::Result<(), AdmissionError> {
    Query::parse(body).map(drop)
}

// 摘要只覆盖通过授权并匹配筛选的完整快照，含 Attempt 和发布身份。
// 按固定顺序流过原集合，跨页新增、撤权或状态变化均要求重建基线。
#[derive(Default)]
struct Page {
    digest: Sha256,
    found: bool,
    items: Vec<Value>,
    last: String,
    more: bool,
}

impl Page {
    fn push(&mut self, query: &Query<'_>, item: Value) -> Result<()> {
        let key = canonical(&item).map_err(access_error)?.1;
        self.digest.update(key.as_bytes());
        if !query.after.is_empty() && !self.found {
            self.found = key == query.after;
        } else if self.items.len() < query.limit {
            self.last = key;
            self.items.push(item);
        } else {
            self.more = true;
        }
        Ok(())
    }

    fn finish(
        self,
        query: &Query<'_>,
        namespace: &str,
        subject: &AuthenticatedSubject,
    ) -> Result<Value> {
        let version = onlyalpha_domain::execution_history::digest_hex(&self.digest.finalize());
        let domain = match query.kind {
            RunCommandKind::Backtest => "BACKTEST_HISTORY_QUEUED_DESC_V1",
            RunCommandKind::Research => "RESEARCH_HISTORY_QUEUED_DESC_V1",
        };
        let token = |anchor: &str| -> Result<String> {
            let hash = canonical(&json!([
                domain,
                namespace,
                subject.id(),
                query.filters,
                version,
                anchor
            ]))
            .map_err(access_error)?
            .1;
            Ok(format!("{anchor}.{hash}"))
        };
        if let Some(cursor) = query.cursor
            && (!self.found || token(query.after)? != cursor)
        {
            return Err(Error::Conflict);
        }
        let next = self.more.then(|| token(&self.last)).transpose()?;
        Ok(json!({"items":self.items,"next_cursor":next}))
    }
}

// 已核验原受理的主体和空间。若另一侧绑定缺失或错属，只报告证据异常，
// 不读取其他主体的尝试、发布或绑定内容。
fn owned_binding(fingerprint: Option<&str>, owner_matches: Option<bool>) -> Result<&str> {
    match owner_matches {
        None => Err(Error::MissingEvidence),
        Some(false) => Err(Error::Integrity),
        Some(true) => fingerprint.ok_or(Error::MissingEvidence),
    }
}

fn project(
    row: &OriginalPreparation,
    source: &Value,
    run: RunSnapshot,
    binding: &str,
    queued: &str,
) -> Result<(Value, i64, i64)> {
    let input = &row.accepted["input"];
    let origin = &input["origin"];
    let receipt = &row.outputs["confirmation"];
    let market = match input["profile"].as_str() {
        Some(BACKTEST_PROFILE) => "BINANCE_SPOT",
        Some(MINUTE_SPOT_PROFILE) if input["market"] == "BINANCE_SPOT" => "BINANCE_SPOT",
        Some(MINUTE_USDM_PROFILE) if input["market"] == "BINANCE_USDM" => "BINANCE_USDM",
        _ => return Err(Error::Integrity),
    };
    let start = source["start_ns"].as_i64().ok_or(Error::Integrity)?;
    let end = source["end_ns"].as_i64().ok_or(Error::Integrity)?;
    if row.state != "READY"
        || row.phase != "CONFIRMED"
        || row.revision != 6
        || receipt["binding_fingerprint"] != binding
        || receipt["command_id"] != input["backtest_command_id"]
        || receipt["run_id"] != run.run.as_str()
        || receipt["preparation_command_id"] != row.id
        || origin["kind"] != "MANUAL_STRATEGY"
        || row.outputs["source"] != *source
        // 早期准备只声明接入和标的。历史仍须核对封存时补入的修订和分钟网格。
        || check_backtest_selection(input, source).is_err()
        || start < 0
    {
        return Err(Error::Integrity);
    }
    Ok((
        json!({"run":run.record(),"strategy_id":origin["strategy_id"],
        "strategy_revision_fingerprint":origin["strategy_revision_fingerprint"],
        "market":market,"profile":input["profile"],"instrument_id":source["instrument_id"],
        "start_ns":start.to_string(),"end_ns":end.to_string(),"queued_at":queued}),
        start,
        end,
    ))
}

const CANDIDATES: &str = r#"
    SELECT r.run_id::text, to_char(r.queued_at AT TIME ZONE 'UTC','YYYY-MM-DD"T"HH24:MI:SS.US"Z"'),
           b.binding_fingerprint, r.admission_resolution_payload->>'command_id',
           r.specification_payload->>'strategy_revision', r.specification_payload->>'profile',
           r.specification_payload->>'market', r.admission_resolution_payload->>'preparation_command_id',
           b.specification_fingerprint, b.admission_fingerprint,
           b.namespace_id=$1::text::uuid AND b.owner_id=$2 AS binding_owned
    FROM public.backtest_run r
    LEFT JOIN public.job_frozen_binding b ON b.run_id=r.run_id AND b.job_kind='BACKTEST'
    WHERE (b.namespace_id=$1::text::uuid AND b.owner_id=$2)
       OR (r.admission_resolution_payload->>'namespace'=$1
           AND r.admission_resolution_payload->>'owner'=$2)
    ORDER BY r.queued_at DESC,r.run_id DESC"#;

async fn collect(
    reader: &Transaction<'_>,
    control: &AuthorityTransaction<'_, '_>,
    subject: &AuthenticatedSubject,
    query: &Query<'_>,
) -> Result<Value> {
    let ns = control.semantic_store();
    let portal = reader.bind(CANDIDATES, &[&ns, &subject.id()]).await?;
    let mut page = Page::default();
    loop {
        let batch = reader.query_portal(&portal, 64).await?;
        for key in &batch {
            let run = CommandId::parse(key.try_get(0)?).map_err(|_| Error::Integrity)?;
            let source = original_source(control.sql(), ns, subject, KIND, &run)
                .await?
                .ok_or(Error::MissingEvidence)?;
            if !run_visible(control, subject, &source)
                .await
                .map_err(access_error)?
            {
                continue;
            }
            let binding = owned_binding(key.try_get(2)?, key.try_get("binding_owned")?)?;
            let command = CommandId::parse(
                key.try_get::<_, Option<&str>>(3)?
                    .ok_or(Error::MissingEvidence)?,
            )
            .map_err(|_| Error::Integrity)?;
            if backtest_run_id(&command) != run.as_str() {
                return Err(Error::Integrity);
            }
            let row = read_preparation_record(control.sql(), subject, ns, &command, KIND)
                .await
                .map_err(access_error)?;
            let input = &row.accepted["input"];
            let receipt = &row.outputs["confirmation"];
            if input["origin"]["strategy_revision_fingerprint"].as_str()
                != key.try_get::<_, Option<&str>>(4)?
                || input["profile"].as_str() != key.try_get::<_, Option<&str>>(5)?
                || input["market"].as_str() != key.try_get::<_, Option<&str>>(6)?
                || Some(row.id.as_str()) != key.try_get::<_, Option<&str>>(7)?
                || receipt["specification_fingerprint"] != key.try_get::<_, &str>(8)?
                || receipt["admission_fingerprint"] != key.try_get::<_, &str>(9)?
            {
                return Err(Error::Integrity);
            }
            let status = load(reader, ns, subject, KIND, &run).await?;
            let (item, start, end) = project(&row, &source, status, binding, key.try_get(1)?)?;
            if query.matches(&item, start, end) {
                page.push(query, item)?;
            }
        }
        if batch.len() < 64 {
            break;
        }
    }
    page.finish(query, ns, subject)
}

pub(crate) async fn history(
    settings: &PostgresSettings,
    subject: &AuthenticatedSubject,
    body: &Value,
) -> Result<Value> {
    if !subject.requires_source_check() {
        return Err(Error::Denied);
    }
    let query = Query::parse(body).map_err(access_error)?;
    // reader 固定 Run、Attempt 和发布引用，控制端持有原件授权共享锁至整页完成。
    // 锁后的授权查询必须用 READ COMMITTED，不能在 reader 的旧快照里重查。
    let mut reader = AuthoritySession::connect(settings).await?;
    let mut control = AuthoritySession::connect(settings).await?;
    control
        .observe(async |current| {
            reader
                .snapshot(async |frozen| collect(frozen.sql(), current, subject, &query).await)
                .await
        })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body() -> Value {
        json!({"strategy_id":null,"strategy_revision_fingerprint":null,"market":null,"state":null,
             "start_ns":null,"end_ns":null,"limit":1,"cursor":null})
    }

    #[test]
    fn history_filters_are_exact_and_windows_intersect_half_open() {
        let mut request = body();
        let item = json!({"market":"BINANCE_SPOT","strategy_id":"private.strategy.test",
            "strategy_revision_fingerprint":"a".repeat(64),"run":{"state":"CANCEL_REQUESTED"}});
        for (key, other) in [
            ("market", json!("BINANCE_USDM")),
            ("strategy_id", json!("private.strategy.other")),
            ("strategy_revision_fingerprint", json!("b".repeat(64))),
            ("state", json!("CANCELLED")),
        ] {
            request[key] = other;
            assert!(!Query::parse(&request).unwrap().matches(&item, 10, 20));
            request[key] = if key == "state" {
                item["run"]["state"].clone()
            } else {
                item[key].clone()
            };
        }
        for (a, b, expected) in [
            (None, None, true),
            (None, Some("10"), false),
            (Some("20"), None, false),
            (Some("19"), Some("21"), true),
            (Some("0"), Some("11"), true),
            (Some("10"), Some("20"), true),
        ] {
            request["start_ns"] = json!(a);
            request["end_ns"] = json!(b);
            assert_eq!(
                Query::parse(&request).unwrap().matches(&item, 10, 20),
                expected
            );
        }
        for (key, bad) in [
            ("strategy_id", json!("test")),
            ("strategy_revision_fingerprint", json!("A".repeat(64))),
            ("state", json!("SUCCEEDED")),
            ("market", json!("SPOT")),
            ("start_ns", json!("20")),
            ("start_ns", json!("-1")),
            ("end_ns", json!("020")),
            ("end_ns", json!(25)),
            ("limit", json!(0)),
            ("limit", json!(33)),
            ("cursor", json!("1.invalid")),
            ("owner", json!("other")),
        ] {
            let mut changed = request.clone();
            changed[key] = bad;
            assert_eq!(
                validate_history_query(&changed),
                Err(AdmissionError::Invalid)
            );
        }
    }

    #[test]
    fn history_cursor_rechecks_scope_authorization_and_attempts() {
        let first = json!({"run":{"run_id":"b","attempt_number":1},"queued_at":"2026-12-03T00:00:00.000000Z"});
        let second =
            json!({"run":{"run_id":"a","attempt_number":1},"queued_at":first["queued_at"]});
        let denied = Ok(false);
        let page = |request: &Value,
                    user: &str,
                    access: std::result::Result<bool, AdmissionError>,
                    last: &Value|
         -> Result<Value> {
            let subject = AuthenticatedSubject::from_authenticated_identity(user)
                .unwrap()
                .with_research_sources(Default::default());
            let query = Query::parse(request).unwrap();
            let mut page = Page::default();
            if access.map_err(access_error)? {
                page.push(&query, first.clone())?;
            }
            page.push(&query, last.clone())?;
            page.finish(&query, "store", &subject)
        };
        let mut request = body();
        let hidden = page(&request, "alice", denied, &second).unwrap();
        assert_eq!(hidden, json!({"items":[second],"next_cursor":null}));
        let begin = page(&request, "alice", Ok(true), &second).unwrap();
        assert_eq!(begin["items"], json!([first]));
        request["cursor"] = begin["next_cursor"].clone();
        assert_eq!(page(&request, "alice", Ok(true), &second).unwrap(), hidden);
        assert!(matches!(
            page(&request, "bob", Ok(true), &second),
            Err(Error::Conflict)
        ));
        assert!(matches!(
            page(&request, "alice", denied, &second),
            Err(Error::Conflict)
        ));
        // 重新授权一条此前不可见的历史，即使原页锚点仍可读也不能沿用旧页。
        let subject = AuthenticatedSubject::from_authenticated_identity("alice")
            .unwrap()
            .with_research_sources(Default::default());
        let query = Query::parse(&request).unwrap();
        let mut granted = Page::default();
        granted.push(&query, first.clone()).unwrap();
        granted.push(&query, second.clone()).unwrap();
        granted.push(&query, json!({"run":{"run_id":"0"}})).unwrap();
        assert!(matches!(
            granted.finish(&query, "store", &subject),
            Err(Error::Conflict)
        ));
        let mut takeover = second.clone();
        takeover["run"]["attempt_number"] = json!(2);
        assert!(matches!(
            page(&request, "alice", Ok(true), &takeover),
            Err(Error::Conflict)
        ));
        for (key, bad) in [("limit", json!(2)), ("state", json!("QUEUED"))] {
            let mut changed = request.clone();
            changed[key] = bad;
            assert!(matches!(
                page(&changed, "alice", Ok(true), &second),
                Err(Error::Conflict)
            ));
        }
        assert!(matches!(
            page(
                &request,
                "alice",
                Err(AdmissionError::MissingEvidence),
                &second
            ),
            Err(Error::MissingEvidence)
        ));
        assert!(matches!(
            page(&request, "alice", Err(AdmissionError::Unavailable), &second),
            Err(Error::Storage(StorageError::Unavailable))
        ));
    }

    #[test]
    fn history_refuses_missing_or_foreign_binding() {
        assert!(matches!(
            owned_binding(None, None),
            Err(Error::MissingEvidence)
        ));
        assert!(matches!(
            owned_binding(Some("foreign"), Some(false)),
            Err(Error::Integrity)
        ));
        assert_eq!(
            owned_binding(Some("original"), Some(true)).unwrap(),
            "original"
        );
    }

    #[test]
    fn history_requires_confirmed_original_and_keeps_next_open_profile() {
        use onlyalpha_domain::{base::OnlyDomainModel, market::OnlyBarSemantic};
        let id = "0458000f-9248-4bfd-8bfb-96e2c7e9dc36";
        let run = || RunSnapshot {
            kind: KIND,
            run: CommandId::parse(id).unwrap(),
            revision: 0,
            state: "QUEUED".into(),
            cancel_requested: false,
            attempt: None,
            publication_fingerprint: None,
        };
        let source = json!({"kind":"RECORDED_REVISION","start_ns":0,"end_ns":60000000000_i64,
            "instrument_id":"BTCUSDT.BINANCE","market_data_revision_fingerprint":"b".repeat(64),
            "bar_semantic":OnlyBarSemantic::fixed_duration(1.into(),None).unwrap().to_record()});
        let binding = "f".repeat(64);
        let mut row = OriginalPreparation {
            state: "READY".into(),
            phase: "CONFIRMED".into(),
            revision: 6,
            id: "prep".into(),
            cancellation: None,
            accepted: json!({"input":{"schema_version":2,"backtest_command_id":"create","profile":BACKTEST_PROFILE,
                "source":{"instrument_id":"BTCUSDT.BINANCE"},
                "origin":{"kind":"MANUAL_STRATEGY","strategy_id":"private.strategy.test","strategy_revision_fingerprint":"a".repeat(64)}}}),
            outputs: json!({"source":source,"confirmation":{"preparation_command_id":"prep","command_id":"create",
                "binding_fingerprint":binding,"run_id":id}}),
        };
        let inspect = |record: &OriginalPreparation| {
            project(
                record,
                &source,
                run(),
                &binding,
                "2026-12-03T00:00:00.000000Z",
            )
        };
        let item = inspect(&row).unwrap().0;
        assert_eq!(item["market"], "BINANCE_SPOT");
        assert_eq!(item["profile"], BACKTEST_PROFILE);
        assert_eq!(item["end_ns"], "60000000000");
        assert!(item["run"]["publication_fingerprint"].is_null());
        // 即使两份损坏的存量完全一致，也不允许把未封存来源当作正常历史。
        for field in ["kind", "market_data_revision_fingerprint", "bar_semantic"] {
            let mut broken = source.clone();
            broken.as_object_mut().unwrap().remove(field);
            row.outputs["source"] = broken.clone();
            assert!(matches!(
                project(
                    &row,
                    &broken,
                    run(),
                    &binding,
                    "2026-12-03T00:00:00.000000Z"
                ),
                Err(Error::Integrity)
            ));
        }
        row.outputs["source"] = source.clone();
        row.accepted["input"]["schema_version"] = json!(3);
        row.accepted["input"]["source"] = source.clone();
        assert!(inspect(&row).is_ok());
        row.accepted["input"]["source"]["end_ns"] = json!(120000000000_i64);
        assert!(matches!(inspect(&row), Err(Error::Integrity)));
        row.accepted["input"]["source"] = source.clone();
        row.phase = "INPUT_READY".into();
        assert!(matches!(inspect(&row), Err(Error::Integrity)));
        row.phase = "CONFIRMED".into();
        row.outputs["confirmation"]["binding_fingerprint"] = Value::Null;
        assert!(matches!(inspect(&row), Err(Error::Integrity)));
    }
}
