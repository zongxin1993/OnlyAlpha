//! 只列正式凭据可见的封存修订。目录复核 PostgreSQL 原件，实际取数仍走原物理读端。
use super::{MAX_CATALOG_BYTES, load_catalog, recorded};
use crate::{
    admission::{AdmissionError as Error, AuthenticatedSubject, directory::page_rows},
    integration::{SPOT_TYPE, USDM_CONTRACT_TYPE, USDM_INSTRUMENT},
    storage::AuthorityTransaction,
};
use onlyalpha_domain::{base::OnlyDomainModel, market::OnlyBarSemantic};
use onlyalpha_json::{Value, compact_text, json, parse_record};
use tokio_postgres::Row;

type Result<T> = std::result::Result<T, Error>;

// 研究凭据直接绑定行情修订。既不从回测授权推导，也不要求行情来自某个接入类型。
const RESEARCH: &str = r#"
    SELECT r.revision_fingerprint
    FROM public.market_data_revision r
    JOIN public.market_revision_seal s USING (revision_id,revision_fingerprint)
    WHERE r.revision_fingerprint=ANY($1::text[]) AND r.scope->>'data_kind'='BAR'
    ORDER BY r.revision_fingerprint COLLATE "C""#;

// 先取得每个授权范围的最新决定，再过滤撤权。不可按接入当前版本或签发人当前启用状态
// 删除历史版本。永续三类参考可晚于成交柱封存，未齐时不进入目录，齐备后仍复核每份原件。
// COMPLETE 已承诺原采集与成交柱封存，错绑或缺证由 recorded_selection 和 load_catalog 拒绝。
// 现货最短回测长度只约束组合后的窗口，单段允许仅包含一根柱。
const BACKTEST: &str = r#"
    WITH latest AS (
        SELECT DISTINCT ON (a.integration_id,a.integration_revision,a.source_id,a.environment,a.instrument_id)
               a.integration_id,a.integration_revision,a.source_id,a.environment,a.instrument_id,a.authorized
        FROM public.backtest_source_authorization a
        JOIN public.backtest_deployment_issuer i ON (i.semantic_store_id,i.login_oid,i.login_name,i.subject_id)
            =(a.semantic_store_id,a.issuer_oid,a.issuer_login,a.issuer_subject)
        WHERE a.semantic_store_id=$1::text::uuid AND a.subject_id=$2 AND a.purpose='BACKTEST_PREPARATION'
        ORDER BY a.integration_id,a.integration_revision,a.source_id,a.environment,a.instrument_id,a.revision DESC
    ), reference_grants AS (
        SELECT a.integration_id,a.integration_revision,a.environment,a.instrument_id
        FROM latest a
        JOIN public.market_reference_seal s ON s.semantic_store_id=$1::text::uuid
            AND s.integration_id=a.integration_id AND s.integration_revision=a.integration_revision
            AND s.role IN ('MARK','INDEX','FUNDING') AND s.evidence->>'source_id'=a.source_id
        WHERE a.authorized
        GROUP BY a.integration_id,a.integration_revision,a.environment,a.instrument_id
        HAVING count(*)=3
    ), candidates AS (
        SELECT r.revision_fingerprint,g.integration_id::text,g.integration_revision,i.type_id,g.source_id,
               g.environment,g.instrument_id,r.scope->>'market' AS market,
               (r.scope->>'start_ns')::bigint AS first_ns,(r.scope->>'end_ns')::bigint AS last_ns
        FROM latest g
        JOIN public.integration_revision i ON i.integration_id=g.integration_id
            AND i.revision_fingerprint=g.integration_revision
        JOIN public.market_acquisition_source_origin p ON p.integration_id=g.integration_id
            AND p.integration_revision=g.integration_revision
        JOIN public.market_data_acquisition_attempt a USING (acquisition_id)
        JOIN public.market_data_acquisition_attempt_outcome o USING (attempt_id)
        JOIN public.market_data_revision r ON r.revision_id=o.revision_id
        LEFT JOIN reference_grants f ON (f.integration_id,f.integration_revision,f.environment,f.instrument_id)
            =(g.integration_id,g.integration_revision,g.environment,g.instrument_id)
        WHERE ($7::text IS NULL OR r.revision_fingerprint=$7)
          AND g.authorized AND o.outcome='COMPLETE' AND o.detail='EXACT_MARKET_DATA_SEALED'
          AND (i.type_id<>$5 OR f.integration_id IS NOT NULL)
          AND i.configuration_document->'installation'->'profile'->>'source_id'=g.source_id
          AND i.configuration_document->'installation'->'profile'->>'environment'=g.environment
          AND r.scope->>'instrument_id'=g.instrument_id AND r.scope->>'data_kind'='BAR'
          AND r.scope#>'{bar_construction,plan,target_semantic}'=$3::text::jsonb
    )
    SELECT revision_fingerprint,integration_id,integration_revision,type_id,source_id,environment,
           instrument_id,first_ns,last_ns
    FROM candidates
    WHERE first_ns>=0 AND last_ns>first_ns AND first_ns%60000000000=0 AND last_ns%60000000000=0
      AND ((market='SPOT' AND (
              (instrument_id='BTCUSDT.BINANCE' AND type_id NOT LIKE 'binance.usdm.%'
               AND source_id NOT LIKE 'binance.usdm.%' AND last_ns-first_ns<=86400000000000)
              OR (type_id=$4 AND source_id='binance.spot.market_data.live' AND environment='GLOBAL'
                  AND instrument_id COLLATE "C" ~ '^[A-Z0-9]{1,60}USDT[.]BINANCE$'
                  AND instrument_id<>'USDTUSDT.BINANCE')))
           OR (market='USDM' AND type_id=$5 AND source_id=$5 AND environment='GLOBAL'
               AND instrument_id=$6 AND first_ns%86400000000000=0 AND last_ns-first_ns=86400000000000))
    ORDER BY revision_fingerprint COLLATE "C""#;

fn research_pins(subject: &AuthenticatedSubject) -> Result<Vec<&str>> {
    Ok(subject
        .research_sources()
        .ok_or(Error::Denied)?
        .iter()
        .map(String::as_str)
        .collect())
}

fn research_entry(pin: &str, scope: &Value) -> Value {
    json!({"purpose":"RESEARCH","source_revision_fingerprint":pin,"source_scope":{
        "source_id":scope["source_id"],"market":scope["market"],"instrument_id":scope["instrument_id"],
        "data_version":scope["data_version"],"bar_type":scope["bar_type"],
        "start_ns":scope["start_ns"].to_string(),"end_ns":scope["end_ns"].to_string(),
        "bar_construction_json":compact_text(&scope["bar_construction"])}})
}

async fn revision_scope(tx: &AuthorityTransaction<'_, '_>, pin: &str) -> Result<Value> {
    let row = tx
        .sql()
        .query_opt(
            "SELECT CASE WHEN octet_length(scope::text)<=$2 THEN scope::text END
             FROM public.market_data_revision WHERE revision_fingerprint=$1",
            &[&pin, &(MAX_CATALOG_BYTES as i32)],
        )
        .await
        .map_err(|_| Error::Unavailable)?
        .ok_or(Error::MissingEvidence)?;
    let raw = row
        .try_get::<_, Option<&str>>(0)
        .map_err(|_| Error::Corrupt)?
        .ok_or(Error::Unavailable)?;
    parse_record(raw.as_bytes(), MAX_CATALOG_BYTES).map_err(|_| Error::Corrupt)
}

fn backtest_source(row: &Row, semantic: &Value) -> Result<Value> {
    let text = |i: usize| row.try_get::<_, &str>(i).map_err(|_| Error::Corrupt);
    let ns = |i: usize| row.try_get::<_, i64>(i).map_err(|_| Error::Corrupt);
    Ok(
        json!({"kind":"RECORDED_REVISION","market_data_revision_fingerprint":text(0)?,
        "integration_id":text(1)?,"integration_revision_fingerprint":text(2)?,
        "expected_type_id":text(3)?,"source_id":text(4)?,"environment":text(5)?,
        "instrument_id":text(6)?,"start_ns":ns(7)?,"end_ns":ns(8)?,"bar_semantic":semantic}),
    )
}

fn backtest_entry(source: &Value, scope: &Value) -> Result<Value> {
    if source["instrument_id"] != scope["instrument_id"]
        || source["start_ns"] != scope["start_ns"]
        || source["end_ns"] != scope["end_ns"]
    {
        return Err(Error::Corrupt);
    }
    let market = match scope["market"].as_str() {
        Some("SPOT")
            if super::spot_pair(source["instrument_id"].as_str().ok_or(Error::Corrupt)?)
                && !crate::integration::is_usdm_archive(
                    source["expected_type_id"].as_str().ok_or(Error::Corrupt)?,
                )
                && !crate::integration::is_usdm_archive(
                    source["source_id"].as_str().ok_or(Error::Corrupt)?,
                ) =>
        {
            "BINANCE_SPOT"
        }
        Some("USDM")
            if source["instrument_id"] == USDM_INSTRUMENT
                && source["expected_type_id"] == USDM_CONTRACT_TYPE
                && source["source_id"] == USDM_CONTRACT_TYPE
                && source["environment"] == "GLOBAL" =>
        {
            "BINANCE_USDM"
        }
        _ => return Err(Error::Corrupt),
    };
    // 回测选择使用接入的授权来源标识。封存范围的 source_id 可能是原始日档身份摘要。
    Ok(json!({"purpose":"BACKTEST","market":market,"source":{
        "integration_id":source["integration_id"],
        "integration_revision_fingerprint":source["integration_revision_fingerprint"],
        "market_data_revision_fingerprint":source["market_data_revision_fingerprint"],
        "expected_type_id":source["expected_type_id"],"source_id":source["source_id"],
        "instrument_id":source["instrument_id"],"environment":source["environment"],
        "start_ns":scope["start_ns"].to_string(),"end_ns":scope["end_ns"].to_string()}}))
}

pub(crate) async fn list_authorized_revisions(
    tx: &AuthorityTransaction<'_, '_>,
    subject: &AuthenticatedSubject,
    purpose: &str,
    after: &str,
    limit: i64,
) -> Result<(Vec<Value>, String)> {
    let (rows, version) = select(tx, subject, purpose, after, limit, None).await?;
    Ok((rows.into_iter().map(|(item, _)| item).collect(), version))
}

// 单修订读取沿用目录的完整筛选规则，不能以知道指纹代替授权。
pub(super) async fn authorized_entry(
    tx: &AuthorityTransaction<'_, '_>,
    subject: &AuthenticatedSubject,
    purpose: &str,
    pin: &str,
) -> Result<(Value, Value)> {
    let (mut rows, _) = select(tx, subject, purpose, "", 1, Some(pin)).await?;
    rows.pop().ok_or(Error::Denied)
}

async fn select(
    tx: &AuthorityTransaction<'_, '_>,
    subject: &AuthenticatedSubject,
    purpose: &str,
    after: &str,
    limit: i64,
    exact: Option<&str>,
) -> Result<(Vec<(Value, Value)>, String)> {
    let semantic = OnlyBarSemantic::fixed_duration(1.into(), None)
        .map_err(|_| Error::Corrupt)?
        .to_record();
    let (rows, version) = match purpose {
        "RESEARCH" => {
            let mut pins = research_pins(subject)?;
            if let Some(pin) = exact {
                pins.retain(|p| *p == pin);
            }
            page_rows(tx.sql(), RESEARCH, &[&pins], after, limit).await?
        }
        "BACKTEST" => {
            page_rows(
                tx.sql(),
                BACKTEST,
                &[
                    &tx.semantic_store(),
                    &subject.id(),
                    &compact_text(&semantic),
                    &SPOT_TYPE,
                    &USDM_CONTRACT_TYPE,
                    &USDM_INSTRUMENT,
                    &exact,
                ],
                after,
                limit,
            )
            .await?
        }
        _ => return Err(Error::Invalid),
    };
    let mut items = Vec::with_capacity(rows.len());
    for row in rows {
        let pin = row.try_get::<_, &str>(0).map_err(|_| Error::Corrupt)?;
        let backtest = if purpose == "RESEARCH" {
            if !subject.allows_research(Some(pin)) {
                return Err(Error::Denied);
            }
            None
        } else {
            let source = backtest_source(&row, &semantic)?;
            // 与准备入口共用撤权屏障。永续还须核实 MARK、INDEX 和资金费的授权及封存。
            super::references::check_run_source_access(tx, subject, &source).await?;
            Some(source)
        };
        let scope = revision_scope(tx, pin).await?;
        // 单修订取数会在读取物理段前和返回前分别核验目录原件。
        if exact.is_none() {
            load_catalog(tx, pin, &scope)
                .await
                .map_err(recorded::proof)?;
        } else if exact != Some(pin) {
            return Err(Error::Corrupt);
        }
        let item = match backtest {
            Some(source) => backtest_entry(&source, &scope)?,
            None => research_entry(pin, &scope),
        };
        items.push((item, scope));
    }
    Ok((items, version))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn research_directory_uses_only_the_current_credential_pins() {
        let identity = AuthenticatedSubject::from_authenticated_identity("analyst").unwrap();
        assert_eq!(research_pins(&identity), Err(Error::Denied));
        let empty = identity.clone().with_research_sources(Default::default());
        assert!(research_pins(&empty).unwrap().is_empty());
        let a = "a".repeat(64);
        let b = "b".repeat(64);
        let first = identity.clone().with_research_sources([a.clone()].into());
        let second = identity.with_research_sources([b.clone()].into());
        assert_eq!(research_pins(&first).unwrap(), [a.as_str()]);
        assert_eq!(research_pins(&second).unwrap(), [b.as_str()]);
        assert!(!first.allows_research(Some(&b)));
    }

    #[test]
    fn research_scope_keeps_the_original_construction_and_decimal_nanoseconds() {
        // 模拟 UTC 分钟网格，只检查原修订身份和传输精度。
        let installation = json!({"configuration":{"day_start_ms":1_796_083_200_000i64},
            "profile":{"frozen_scope":{"calendar_fingerprint":"c".repeat(64),
                "source_id":"d".repeat(64),"data_version":"simulated-v1",
                "market":"USDM","source_definition":"simulated"}}});
        let scope =
            crate::market_source::acquisition::contract_scope(&installation, &"a".repeat(64))
                .unwrap();
        let pin = "e".repeat(64);
        let item = research_entry(&pin, &scope);
        let body = &item["source_scope"];
        let raw = body["bar_construction_json"].as_str().unwrap().as_bytes();
        let construction = parse_record(raw, MAX_CATALOG_BYTES).unwrap();
        assert!(onlyalpha_json::compact_matches(&construction, raw));
        assert_eq!(construction, scope["bar_construction"]);
        assert_eq!(
            item,
            json!({"purpose":"RESEARCH","source_revision_fingerprint":pin,
            "source_scope":{"source_id":"d".repeat(64),"market":"USDM",
                "instrument_id":"BTCUSDT-PERP.BINANCE","data_version":"simulated-v1",
                "bar_type":scope["bar_type"],"bar_construction_json":body["bar_construction_json"],
                "start_ns":"1796083200000000000","end_ns":"1796169600000000000"}})
        );
    }

    #[test]
    fn backtest_directory_keeps_the_authorized_role_and_markets_separate() {
        let mut source = json!({"integration_id":"31e4d89f-f714-4c68-9fe7-0c453ee347b9",
            "integration_revision_fingerprint":"a".repeat(64),"market_data_revision_fingerprint":"b".repeat(64),
            "expected_type_id":USDM_CONTRACT_TYPE,"source_id":USDM_CONTRACT_TYPE,
            "instrument_id":USDM_INSTRUMENT,"environment":"GLOBAL","kind":"RECORDED_REVISION",
            "start_ns":0,"end_ns":86_400_000_000_000i64,"bar_semantic":{},"configuration":{"hidden":true}});
        let mut scope = json!({"market":"USDM","source_id":"d".repeat(64),"instrument_id":USDM_INSTRUMENT,
            "start_ns":0,"end_ns":86_400_000_000_000i64});
        assert_eq!(
            backtest_entry(&source, &scope).unwrap(),
            json!({"purpose":"BACKTEST",
            "market":"BINANCE_USDM","source":{"integration_id":source["integration_id"],
                "integration_revision_fingerprint":"a".repeat(64),"market_data_revision_fingerprint":"b".repeat(64),
                "expected_type_id":USDM_CONTRACT_TYPE,"source_id":USDM_CONTRACT_TYPE,
                "instrument_id":USDM_INSTRUMENT,"environment":"GLOBAL","start_ns":"0","end_ns":"86400000000000"}})
        );
        for role in ["mark", "index", "funding"] {
            source["source_id"] = json!(format!("binance.usdm.{role}.archive"));
            assert_eq!(backtest_entry(&source, &scope), Err(Error::Corrupt));
        }
        source["instrument_id"] = json!("ETHUSDT.BINANCE");
        source["expected_type_id"] = json!(SPOT_TYPE);
        source["source_id"] = json!("binance.spot.market_data.live");
        scope["instrument_id"] = json!("ETHUSDT.BINANCE");
        assert_eq!(backtest_entry(&source, &scope), Err(Error::Corrupt));
        scope["market"] = json!("SPOT");
        assert_eq!(
            backtest_entry(&source, &scope).unwrap()["market"],
            "BINANCE_SPOT"
        );
    }
}
