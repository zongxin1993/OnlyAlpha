//! 同一只读快照内，控制角色重开研究命令和来源，Reader 核对原冻结绑定与当前尝试。
use super::*;
use crate::{
    admission::{ResearchRequest, frozen_binding},
    research_dataset::DatasetWindow,
    storage::admission_receipt,
};
use onlyalpha_domain::identifiers::OnlyInstrumentId;

const RESEARCH: RunCommandKind = RunCommandKind::Research;

pub(super) fn valid_instrument(id: &str) -> bool {
    id.parse::<OnlyInstrumentId>()
        .is_ok_and(|parsed| parsed.to_string() == id)
}

pub(crate) fn validate_research_history_query(
    body: &Value,
) -> std::result::Result<(), AdmissionError> {
    Query::for_kind(body, RESEARCH).map(drop)
}

// 只投影原准备中去预热后的观察窗。整份来源原件的起点还包括预热，不能用于时间筛选。
fn project(
    binding: &Value,
    input: &Value,
    status: RunSnapshot,
    queued: &str,
) -> Result<(Value, i64, i64)> {
    let identity = publication::comparison_identity(binding).map_err(|_| Error::Integrity)?;
    let market = &binding["market"];
    let [instrument] = market["instruments"]
        .as_array()
        .ok_or(Error::Integrity)?
        .as_slice()
    else {
        return Err(Error::Integrity);
    };
    let start = input["observations_start_ns"]
        .as_i64()
        .ok_or(Error::Integrity)?;
    let end = input["observations_end_ns"]
        .as_i64()
        .ok_or(Error::Integrity)?;
    let horizon = input["forecast_bars"].as_u64().ok_or(Error::Integrity)?;
    let window = DatasetWindow {
        observations_start_ns: start,
        observations_end_ns: end,
        warmup_rows: market["warmup_rows"]
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .ok_or(Error::Integrity)?,
        forecast_bars: usize::try_from(horizon).map_err(|_| Error::Integrity)?,
    };
    let scopes = market["manifest"]["provenance"]
        .as_array()
        .ok_or(Error::Integrity)?
        .iter()
        .map(|part| &part["source_metadata"]["sealed_input"]["scope"])
        .collect::<Vec<_>>();
    window
        .validate_scopes(&scopes)
        .map_err(|_| Error::Integrity)?;
    if status.kind != RESEARCH
        || binding["scope"]["run_id"] != status.run.as_str()
        || binding["target_expressions"][0]["horizon_bars"] != horizon
        || !instrument.as_str().is_some_and(valid_instrument)
        || scopes[0]["instrument_id"] != *instrument
    {
        return Err(Error::Integrity);
    }
    Ok((
        json!({"run":status.record(),"queued_at":queued,
        "factor_id":identity.factor["factor_id"],"factor_revision_fingerprint":identity.factor["revision_fingerprint"],
        "parameters_fingerprint":identity.parameters,"instrument_id":instrument,
        "start_ns":start.to_string(),"end_ns":end.to_string(),"horizon_bars":horizon.to_string()}),
        start,
        end,
    ))
}

// 先从原命令的授权关系定位本人记录。控制角色不读取 job_frozen_binding，Reader
// 不读取授权正文。每份原回执单独证明唯一的同属绑定，末尾再核对是否遗漏孤立绑定。
const OWNED: &str = r#"
    SELECT a.run_id::text, a.command_id::text
    FROM public.research_factor_study_authorization a
    LEFT JOIN public.research_run r ON r.run_id=a.run_id
    WHERE a.payload::jsonb->>'semantic_store_id'=$1 AND a.payload::jsonb->>'actor_id'=$2
    ORDER BY r.queued_at DESC,a.run_id DESC"#;

async fn collect(
    control: &AuthorityTransaction<'_, '_>,
    subject: &AuthenticatedSubject,
    query: &Query<'_>,
) -> Result<Value> {
    let ns = control.semantic_store();
    let tx = control.sql();
    let portal = tx.bind(OWNED, &[&ns, &subject.id()]).await?;
    let mut page = Page::default();
    let mut count = 0_i64;
    loop {
        let batch = tx.query_portal(&portal, 64).await?;
        for key in &batch {
            let run = CommandId::parse(key.try_get(0)?).map_err(|_| Error::Integrity)?;
            let command = CommandId::parse(key.try_get(1)?).map_err(|_| Error::Integrity)?;
            if research_run_id(&command) != run.as_str() {
                return Err(Error::Integrity);
            }
            let row = read_preparation_record(tx, subject, ns, &command, RESEARCH)
                .await
                .map_err(|error| match error {
                    AdmissionError::Denied => Error::MissingEvidence,
                    other => access_error(other),
                })?;
            if row.state != "READY" || row.phase != "INPUT_READY" || row.revision != 2 {
                return Err(Error::Integrity);
            }
            let receipt = admission_receipt(
                control,
                subject,
                &command,
                RESEARCH,
                &row.accepted,
                &row.outputs,
                None,
            )
            .await
            .map_err(access_error)?
            .ok_or(Error::MissingEvidence)?;
            count += 1;
            let input = &row.accepted["input"];
            // 原回执和同属绑定已核验。仅保留输入、没有统计计划的旧回执仍走原命令查证。
            if row.accepted["study"]["schema_version"] == 1 && input.get("sampling").is_none() {
                continue;
            }
            let request =
                ResearchRequest::from_accepted(&row.id, &row.accepted).map_err(access_error)?;
            request.check_stage(subject, &row).map_err(access_error)?;
            if !subject.allows_research_sources(&input["sources"]) {
                continue;
            }
            let binding =
                frozen_binding(subject, ns, run.as_str(), &row.outputs).map_err(access_error)?;
            if receipt["binding_fingerprint"] != canonical(&binding).map_err(access_error)?.1 {
                return Err(Error::Integrity);
            }
            let status = control
                .job_read(async |reader| load(reader, ns, subject, RESEARCH, &run).await)
                .await?;
            let (item, start, end) = project(
                &binding,
                input,
                status,
                receipt["accepted_at"].as_str().ok_or(Error::Integrity)?,
            )?;
            if query.matches(&item, start, end) {
                page.push(query, item)?;
            }
        }
        if batch.len() < 64 {
            break;
        }
    }
    let expected = control
        .job_read(async |reader| {
            let row = reader
                .query_one(
                    "SELECT count(*) FROM public.job_frozen_binding
             WHERE job_kind='RESEARCH' AND namespace_id=$1::text::uuid AND owner_id=$2",
                    &[&ns, &subject.id()],
                )
                .await?;
            Ok::<i64, Error>(row.try_get(0)?)
        })
        .await?;
    if count != expected {
        return Err(Error::MissingEvidence);
    }
    page.finish(query, ns, subject)
}

pub(crate) async fn research_history(
    settings: &PostgresSettings,
    subject: &AuthenticatedSubject,
    body: &Value,
) -> Result<Value> {
    if !subject.requires_source_check() {
        return Err(Error::Denied);
    }
    let query = Query::for_kind(body, RESEARCH).map_err(access_error)?;
    let mut session = AuthoritySession::connect(settings).await?;
    session
        .control_snapshot(async |control| collect(control, subject, &query).await)
        .await
}

#[cfg(test)]
pub(crate) fn assert_research_history(binding: &Value, input: &Value) {
    // 使用实际研究的冻结输入。只模拟排队快照，发布身份由控制事实提供。
    let status = || RunSnapshot {
        kind: RESEARCH,
        run: CommandId::parse(binding["scope"]["run_id"].as_str().unwrap()).unwrap(),
        revision: 0,
        state: "QUEUED".into(),
        cancel_requested: false,
        attempt: None,
        publication_fingerprint: None,
    };
    let inspect =
        |binding: &Value| project(binding, input, status(), "2026-12-06T00:00:00.000000Z");
    let (item, start, end) = inspect(binding).unwrap();
    assert_eq!(item["instrument_id"], input["instrument"]);
    assert_eq!(item["horizon_bars"], input["forecast_bars"].to_string());
    assert_eq!(
        item["factor_id"],
        binding["authoring_generation"]["factor"]["factor_id"]
    );
    assert_eq!(
        item["parameters_fingerprint"],
        binding["factor_bindings"][0]["parameters"]
    );
    assert_eq!(item["start_ns"], input["observations_start_ns"].to_string());
    assert_eq!(item["end_ns"], input["observations_end_ns"].to_string());
    assert!(item["run"]["publication_fingerprint"].is_null());
    let mut filters = tests::body();
    filters["end_ns"] = item["start_ns"].clone();
    assert!(
        !Query::for_kind(&filters, RESEARCH)
            .unwrap()
            .matches(&item, start, end)
    );
    filters["end_ns"] = item["end_ns"].clone();
    assert!(
        Query::for_kind(&filters, RESEARCH)
            .unwrap()
            .matches(&item, start, end)
    );
    let mut wrong = binding.clone();
    wrong["market"]["warmup_rows"] = json!(99999);
    assert!(matches!(inspect(&wrong), Err(Error::Integrity)));
    let mut wrong = binding.clone();
    wrong["target_expressions"][0]["horizon_bars"] = json!(0);
    assert!(matches!(inspect(&wrong), Err(Error::Integrity)));
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn body() -> Value {
        json!({"factor_id":null,"factor_revision_fingerprint":null,"instrument_id":null,"state":null,
        "start_ns":null,"end_ns":null,"limit":1,"cursor":null})
    }

    #[test]
    fn research_filters_reject_cross_kind_and_match_exact_identity() {
        let mut filters = body();
        assert!(validate_history_query(&filters).is_err());
        let item = json!({"run":{"state":"COMPLETED"},"factor_id":"private.factor.sma","factor_revision_fingerprint":"a".repeat(64),"instrument_id":"BTCUSDT.BINANCE"});
        for (key, bad, other) in [
            ("factor_id", "sma", "private.factor.ema".to_owned()),
            ("factor_revision_fingerprint", "ABC", "b".repeat(64)),
            ("instrument_id", "", "ETHUSDT.BINANCE".to_owned()),
            ("state", "ACTIVE", "FAILED".to_owned()),
        ] {
            filters[key] = json!(bad);
            assert!(validate_research_history_query(&filters).is_err());
            filters[key] = json!(other);
            assert!(
                !Query::for_kind(&filters, RESEARCH)
                    .unwrap()
                    .matches(&item, 1, 2)
            );
            filters[key] = if key == "state" {
                item["run"][key].clone()
            } else {
                item[key].clone()
            };
            assert!(
                Query::for_kind(&filters, RESEARCH)
                    .unwrap()
                    .matches(&item, 1, 2)
            );
        }
        filters["owner"] = json!("alice");
        assert!(validate_research_history_query(&filters).is_err());
    }

    #[test]
    fn research_history_cursor_tracks_all_sources_and_attempts() {
        let a = "a".repeat(64);
        let b = "b".repeat(64);
        let page = |body: &Value, all: bool, attempt: u32| {
            let query = Query::for_kind(body, RESEARCH).unwrap();
            let mut pins = std::collections::BTreeSet::from([a.clone()]);
            if all {
                pins.insert(b.clone());
            }
            let subject = AuthenticatedSubject::from_authenticated_identity("alice")
                .unwrap()
                .with_research_sources(pins);
            let mut page = Page::default();
            if subject.allows_research_sources(
                &json!([{"source_revision_fingerprint":a},{"source_revision_fingerprint":b}]),
            ) {
                page.push(&query, json!({"run":{"run_id":"first"}}))?;
            }
            page.push(
                &query,
                json!({"run":{"run_id":"second","attempt_number":attempt}}),
            )?;
            page.finish(&query, "namespace", &subject)
        };
        let mut filters = body();
        assert_eq!(
            page(&filters, false, 1).unwrap()["items"][0]["run"]["run_id"],
            "second"
        );
        let first = page(&filters, true, 1).unwrap();
        filters["cursor"] = first["next_cursor"].clone();
        assert_eq!(
            page(&filters, true, 1).unwrap()["items"][0]["run"]["run_id"],
            "second"
        );
        assert!(matches!(page(&filters, false, 1), Err(Error::Conflict)));
        assert!(matches!(page(&filters, true, 2), Err(Error::Conflict)));
    }
}
