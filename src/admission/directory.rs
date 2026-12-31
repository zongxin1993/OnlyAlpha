//! 正式凭据的只读目录。游标只定位原页，每次查询仍按当次授权核实原发布。
use super::{AdmissionError as Error, AuthenticatedSubject, catalog, exact_fields};
use crate::storage::{AuthoritySession, PostgresSettings, canonical};
use onlyalpha_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio_postgres::{Row, Transaction, types::ToSql};

type Result<T> = std::result::Result<T, Error>;

pub(crate) fn page_arguments(limit: u32, cursor: Option<&str>) -> Result<&str> {
    if !(1..=32).contains(&limit) {
        return Err(Error::Invalid);
    }
    let Some(cursor) = cursor else { return Ok("") };
    let (after, binding) = cursor.split_once('.').ok_or(Error::Invalid)?;
    if ![after, binding]
        .into_iter()
        .all(onlyalpha_wasm_host::is_valid_sha256_hex)
    {
        return Err(Error::Invalid);
    }
    Ok(after)
}

// 按 C 排序，默认用不可变修订指纹排序，组合目录用组合 ID 排序。
// 只保留目标页和一条预读记录，
// 其余可见键在同一只读 SQL 快照内逐批纳入集合摘要，避免跨页漏读新增或撤权的版本。
#[derive(Default)]
pub(super) struct VisibleKeys {
    digest: Sha256,
    previous: String,
    found: bool,
}

impl VisibleKeys {
    fn push(&mut self, key: &str, after: &str) -> Result<bool> {
        self.push_ordered(key, key, after)
    }

    // 游标按原修订定位。按业务 ID 排序时，不能按指纹大小判断是否越过上一页。
    pub(super) fn push_ordered(&mut self, order: &str, key: &str, after: &str) -> Result<bool> {
        if !onlyalpha_wasm_host::is_valid_sha256_hex(key) || order <= self.previous.as_str() {
            return Err(Error::Corrupt);
        }
        self.previous.clear();
        self.previous.push_str(order);
        self.digest.update(key.as_bytes());
        let include = after.is_empty() || self.found;
        self.found |= key == after;
        Ok(include)
    }

    pub(super) fn finish(self, after: &str) -> Result<String> {
        if !after.is_empty() && !self.found {
            return Err(Error::Conflict);
        }
        Ok(onlyalpha_domain::execution_history::digest_hex(
            &self.digest.finalize(),
        ))
    }
}

pub(crate) async fn page_rows(
    tx: &Transaction<'_>,
    sql: &str,
    params: &[&(dyn ToSql + Sync)],
    after: &str,
    limit: i64,
) -> Result<(Vec<Row>, String)> {
    let portal = tx.bind(sql, params).await.map_err(|_| Error::Unavailable)?;
    let mut keys = VisibleKeys::default();
    let mut page = Vec::new();
    const BATCH: i32 = 128;
    loop {
        let rows = tx
            .query_portal(&portal, BATCH)
            .await
            .map_err(|_| Error::Unavailable)?;
        let last = rows.len() < BATCH as usize;
        for row in rows {
            let key = row.try_get::<_, &str>(0).map_err(|_| Error::Corrupt)?;
            if keys.push(key, after)? && page.len() < limit as usize {
                page.push(row);
            }
        }
        if last {
            break;
        }
    }
    Ok((page, keys.finish(after)?))
}

struct Query<'a> {
    subject: &'a AuthenticatedSubject,
    op: &'a str,
    purpose: &'a str,
    limit: u32,
    cursor: Option<&'a str>,
    after: &'a str,
}

impl<'a> Query<'a> {
    fn parse(subject: &'a AuthenticatedSubject, op: &'a str, body: &'a Value) -> Result<Self> {
        // 未绑定 HTTP/MCP 凭据的本地管道不能把「未限定」解释成全库目录。
        if !subject.requires_source_check() {
            return Err(Error::Denied);
        }
        let purpose = match op {
            "list_market_data" => {
                exact_fields(body, &["limit", "cursor", "purpose"])?;
                body["purpose"]
                    .as_str()
                    .filter(|v| matches!(*v, "RESEARCH" | "BACKTEST"))
                    .ok_or(Error::Invalid)?
            }
            "list_factors" | "list_strategies" | "list_strategy_drafts" => {
                exact_fields(body, &["limit", "cursor"])?;
                ""
            }
            _ => return Err(Error::Denied),
        };
        let limit = body["limit"]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .ok_or(Error::Invalid)?;
        let cursor = match &body["cursor"] {
            Value::Null => None,
            v => Some(v.as_str().ok_or(Error::Invalid)?),
        };
        let after = page_arguments(limit, cursor)?;
        Ok(Self {
            subject,
            op,
            purpose,
            limit,
            cursor,
            after,
        })
    }

    fn key<'b>(&self, item: &'b Value) -> Result<&'b str> {
        let pin = match (self.op, self.purpose) {
            ("list_factors", _) => &item["factor_revision_fingerprint"],
            ("list_strategies", _) => &item["strategy_revision_fingerprint"],
            ("list_strategy_drafts", _) if item["is_unpublished_current_draft"] == true => {
                &item["draft_fingerprint"]
            }
            ("list_strategy_drafts", _) => &item["current_revision_fingerprint"],
            ("list_market_data", purpose) if item["purpose"] == purpose => {
                if purpose == "BACKTEST" {
                    &item["source"]["market_data_revision_fingerprint"]
                } else {
                    &item["source_revision_fingerprint"]
                }
            }
            _ => return Err(Error::Corrupt),
        };
        pin.as_str()
            .filter(|v| onlyalpha_wasm_host::is_valid_sha256_hex(v))
            .ok_or(Error::Corrupt)
    }

    fn page(&self, namespace: &str, mut items: Vec<Value>, version: &str) -> Result<Value> {
        let token = |anchor: &str| -> Result<String> {
            let digest = canonical(&json!([
                "ONLYALPHA_DIRECTORY_ASC_V1",
                namespace,
                self.subject.id(),
                self.op,
                self.purpose,
                self.limit,
                version,
                anchor
            ]))?
            .1;
            Ok(format!("{anchor}.{digest}"))
        };
        if let Some(cursor) = self.cursor
            && cursor != token(self.after)?
        {
            return Err(Error::Conflict);
        }
        let mut previous = self.after;
        for item in &items {
            let key = self.key(item)?;
            if key <= previous {
                return Err(Error::Corrupt);
            }
            previous = key;
        }
        let limit = self.limit as usize;
        let next = if items.len() > limit {
            items.truncate(limit);
            Some(token(self.key(&items[limit - 1])?)?)
        } else {
            None
        };
        Ok(json!({"items":items, "next_cursor":next}))
    }
}

// 页参数已在开库前校验。此后重开的是持久化原件，非法字段不能归咎于客户端。
pub(crate) fn evidence_error(error: Error) -> Error {
    match error {
        Error::Invalid => Error::Corrupt,
        other => other,
    }
}

pub(super) async fn list(
    settings: &PostgresSettings,
    subject: &AuthenticatedSubject,
    op: &str,
    body: &Value,
) -> Result<Value> {
    let q = Query::parse(subject, op, body)?;
    let limit = i64::from(q.limit) + 1;
    let mut connection = AuthoritySession::connect(settings).await?;
    let read = async |tx: &mut crate::storage::AuthorityTransaction<'_, '_>| {
        let (items, version) = match q.op {
            "list_factors" => catalog::list_factor_revisions(tx, subject, q.after, limit).await?,
            "list_strategy_drafts" => {
                super::strategy::editor::list(tx, subject, q.after, limit).await?
            }
            "list_strategies" => {
                catalog::list_strategy_revisions(tx, subject, q.after, limit).await?
            }
            "list_market_data" => {
                crate::market_source::list_authorized_revisions(
                    tx, subject, q.purpose, q.after, limit,
                )
                .await?
            }
            _ => return Err(Error::Denied),
        };
        q.page(tx.semantic_store(), items, &version)
    };
    let result = if q.purpose == "BACKTEST" {
        // 取原授权共享锁后的查询须能看到最新决定。
        connection.observe(read).await
    } else {
        connection.control_snapshot(read).await
    };
    result.map_err(evidence_error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directory_requires_explicit_page_and_market_purpose() {
        let first = json!({"limit":32,"cursor":null});
        let pipe = AuthenticatedSubject::from_authenticated_identity("user").unwrap();
        for op in ["list_factors", "list_strategies", "list_market_data"] {
            assert!(matches!(
                Query::parse(&pipe, op, &first),
                Err(Error::Denied)
            ));
        }
        let user = pipe.with_research_sources(Default::default());
        assert_eq!(
            Query::parse(&user, "list_factors", &first).unwrap().after,
            ""
        );
        assert!(matches!(
            Query::parse(&user, "list_market_data", &first),
            Err(Error::Invalid)
        ));
        for invalid in [
            json!({"limit":1}),
            json!({"limit":0,"cursor":null}),
            json!({"limit":33,"cursor":null}),
            json!({"limit":1,"cursor":null,"owner":"other"}),
            json!({"limit":1,"cursor":format!("{}.{}", "A".repeat(64),"a".repeat(64))}),
            json!({"limit":1,"cursor":null,"purpose":"BACKTEST"}),
        ] {
            assert!(matches!(
                Query::parse(&user, "list_strategies", &invalid),
                Err(Error::Invalid)
            ));
        }
        assert!(matches!(
            Query::parse(
                &user,
                "list_market_data",
                &json!({"limit":1,"cursor":null,"purpose":"LIVE"})
            ),
            Err(Error::Invalid)
        ));
    }

    #[test]
    fn directory_keeps_missing_and_unreadable_evidence_distinct() {
        assert_eq!(evidence_error(Error::Invalid), Error::Corrupt);
        for error in [
            Error::Denied,
            Error::Conflict,
            Error::Unavailable,
            Error::MissingEvidence,
            Error::Corrupt,
        ] {
            assert_eq!(evidence_error(error), error);
        }
    }

    #[test]
    fn directory_cursor_binds_visible_revisions_and_authority() {
        let a = "a".repeat(64);
        let b = "b".repeat(64);
        let identity = |name| {
            AuthenticatedSubject::from_authenticated_identity(name)
                .unwrap()
                .with_research_sources([a.clone(), b.clone()].into())
        };
        let analyst = identity("analyst");
        let other = identity("other");
        let mut keys = VisibleKeys::default();
        assert!(!keys.push(&a, &a).unwrap());
        assert!(keys.push(&b, &a).unwrap());
        let version = keys.finish(&a).unwrap();
        let first = json!({"limit":1,"cursor":null,"purpose":"RESEARCH"});
        let q = Query::parse(&analyst, "list_market_data", &first).unwrap();
        let item = |pin: &str| json!({"purpose":"RESEARCH","source_revision_fingerprint":pin});
        let page = q.page("store", vec![item(&a), item(&b)], &version).unwrap();
        assert_eq!(page["items"], json!([item(&a)]));
        let next = json!({"limit":1,"cursor":page["next_cursor"],"purpose":"RESEARCH"});
        let q = Query::parse(&analyst, "list_market_data", &next).unwrap();
        assert_eq!(q.after, a);
        assert_eq!(
            q.page("store", vec![item(&b)], &version).unwrap(),
            json!({"items":[item(&b)],"next_cursor":null})
        );
        for (store, subject, visible) in [
            ("store", &other, version.as_str()),
            ("other", &analyst, &version),
            ("store", &analyst, &crate::storage::sha256_hex(a.as_bytes())),
        ] {
            assert_eq!(
                Query::parse(subject, "list_market_data", &next)
                    .unwrap()
                    .page(store, vec![], visible),
                Err(Error::Conflict)
            );
        }
        for (op, body) in [
            (
                "list_factors",
                json!({"limit":1,"cursor":page["next_cursor"]}),
            ),
            (
                "list_market_data",
                json!({"limit":2,"cursor":page["next_cursor"],"purpose":"RESEARCH"}),
            ),
            (
                "list_market_data",
                json!({"limit":1,"cursor":page["next_cursor"],"purpose":"BACKTEST"}),
            ),
        ] {
            assert_eq!(
                Query::parse(&analyst, op, &body)
                    .unwrap()
                    .page("store", vec![], &version),
                Err(Error::Conflict)
            );
        }
        assert_eq!(
            q.page("store", vec![item(&a)], &version),
            Err(Error::Corrupt)
        );
    }

    #[test]
    fn directory_rejects_missing_anchor_duplicates_and_reordered_keys() {
        let a = "a".repeat(64);
        let b = "b".repeat(64);
        let mut keys = VisibleKeys::default();
        keys.push(&b, &a).unwrap();
        assert_eq!(keys.push(&b, &a), Err(Error::Corrupt));
        assert_eq!(keys.push(&a, &a), Err(Error::Corrupt));
        assert_eq!(keys.finish(&a), Err(Error::Conflict));
        let user = AuthenticatedSubject::from_authenticated_identity("user")
            .unwrap()
            .with_research_sources(Default::default());
        let body = json!({"limit":1,"cursor":null});
        let q = Query::parse(&user, "list_factors", &body).unwrap();
        let empty = VisibleKeys::default().finish("").unwrap();
        assert_eq!(
            q.page("store", vec![], &empty).unwrap(),
            json!({"items":[],"next_cursor":null})
        );
    }
}
