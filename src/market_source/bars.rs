//! 对目录中一份封存修订按开盘时间分页。游标只定位，每页重新核验来源。
use super::{
    OnlyBar, catalog::Scope, directory::authorized_entry, history::HistoryWindow, recorded::proof,
};
use crate::{
    admission::{
        AdmissionError as Error, AuthenticatedSubject, exact_fields, offset_page_arguments,
    },
    storage::{AuthoritySession, ClickHouseSettings, PostgresSettings, canonical},
};
use onlyalpha_json::{Value, json};
use std::ops::Range;

type Result<T> = std::result::Result<T, Error>;

struct Query<'a> {
    purpose: &'a str,
    pin: &'a str,
    limit: usize,
    cursor: Option<&'a str>,
    offset: usize,
}

impl<'a> Query<'a> {
    fn parse(subject: &AuthenticatedSubject, body: &'a Value) -> Result<Self> {
        exact_fields(
            body,
            &["purpose", "revision_fingerprint", "limit", "cursor"],
        )?;
        let pin = body["revision_fingerprint"]
            .as_str()
            .filter(|p| super::is_digest(p))
            .ok_or(Error::Invalid)?;
        let purpose = body["purpose"].as_str().ok_or(Error::Invalid)?;
        if !matches!(purpose, "RESEARCH" | "BACKTEST") {
            return Err(Error::Invalid);
        }
        if !subject.requires_source_check()
            || (purpose == "RESEARCH" && !subject.allows_research(Some(pin)))
        {
            return Err(Error::Denied);
        }
        let (limit, cursor, offset) = offset_page_arguments(body)?;
        Ok(Self {
            purpose,
            pin,
            limit,
            cursor,
            offset,
        })
    }

    fn page(
        &self,
        store: &str,
        subject: &AuthenticatedSubject,
        entry: &Value,
        total: usize,
    ) -> Result<(Range<usize>, Option<String>)> {
        let token = |position: usize| -> Result<String> {
            let (_, digest) = canonical(&json!([
                "ONLYALPHA_MARKET_BARS_V1",
                store,
                subject.id(),
                self.purpose,
                self.pin,
                entry,
                self.limit,
                position
            ]))?;
            Ok(format!("{position}.{digest}"))
        };
        if self.offset >= total || !self.offset.is_multiple_of(self.limit) {
            return Err(Error::Conflict);
        }
        if let Some(cursor) = self.cursor
            && cursor != token(self.offset)?
        {
            return Err(Error::Conflict);
        }
        let end = self.offset.saturating_add(self.limit).min(total);
        let next = (end < total).then(|| token(end)).transpose()?;
        Ok((self.offset..end, next))
    }
}

fn items(instrument: &str, count: usize, bars: &[OnlyBar], facts: &[String]) -> Result<Vec<Value>> {
    if bars.len() != count || facts.len() != count {
        return Err(Error::Corrupt);
    }
    bars.iter()
        .zip(facts)
        .map(|(bar, fact)| {
            if fact.is_empty() || bar.instrument_id().to_string() != instrument {
                return Err(Error::Corrupt);
            }
            Ok(json!({"fact_id":fact,
            "open_ns":bar.bar_start().timestamp().total_nanoseconds().to_string(),
            "close_ns":bar.bar_end().timestamp().total_nanoseconds().to_string(),
            "open":bar.open().value().to_string(),"high":bar.high().value().to_string(),
            "low":bar.low().value().to_string(),"close":bar.close().value().to_string(),
            "volume":bar.volume().value().to_string()}))
        })
        .collect()
}

pub(crate) async fn read(
    settings: &PostgresSettings,
    subject: &AuthenticatedSubject,
    body: &Value,
) -> Result<Value> {
    let query = Query::parse(subject, body)?;
    read_page(settings, subject, query)
        .await
        .map_err(crate::admission::directory::evidence_error)
}

async fn read_page(
    settings: &PostgresSettings,
    subject: &AuthenticatedSubject,
    q: Query<'_>,
) -> Result<Value> {
    let mut reader = AuthoritySession::connect(settings).await?;
    let (entry, scope) = reader
        .observe(async |tx| authorized_entry(tx, subject, q.purpose, q.pin).await)
        .await?;
    let grid = Scope::parse(&scope).map_err(proof)?.grid();
    let total = HistoryWindow::<OnlyBar>::new(grid, None)
        .map_err(proof)?
        .count();
    let (range, next) = q.page(settings.semantic_store(), subject, &entry, total)?;
    let clickhouse = ClickHouseSettings::from_env().map_err(Error::Configuration)?;
    let rows =
        super::read_sealed_window(&mut reader, &clickhouse, q.pin, &scope, Some(range.clone()))
            .await
            .map_err(proof)?;
    // 物理读取不占用授权锁。返回前在同一短事务内重查最新决定及原封存证明。
    reader
        .observe(async |tx| {
            let (current, original) = authorized_entry(tx, subject, q.purpose, q.pin).await?;
            if current != entry || original != scope {
                return Err(Error::Corrupt);
            }
            super::recheck_sealed_source(tx, q.pin, &scope, &rows.evidence, &rows.segments)
                .await
                .map_err(proof)
        })
        .await?;
    let instrument = scope["instrument_id"].as_str().ok_or(Error::Corrupt)?;
    let bars = items(instrument, range.len(), &rows.bars, &rows.fact_ids)?;
    Ok(
        json!({"purpose":q.purpose,"revision_fingerprint":q.pin,"instrument_id":instrument,
        "offset":q.offset.to_string(),"total":total.to_string(),"next_cursor":next,"items":bars}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worker::minute::calculation::official_history::research_days;
    use onlyalpha_domain::base::OnlyDomainModel;

    fn identity(id: &str) -> AuthenticatedSubject {
        AuthenticatedSubject::from_authenticated_identity(id)
            .unwrap()
            .with_research_sources(["a".repeat(64)].into())
    }

    #[test]
    fn pages_require_original_purpose_pin_credential_and_limit() {
        let subject = identity("analyst");
        let unbound = AuthenticatedSubject::from_authenticated_identity("analyst").unwrap();
        let entry = json!({"instrument_id":"simulated"});
        let mut body = json!({"purpose":"RESEARCH","revision_fingerprint":"a".repeat(64),"cursor":null,"limit":2});
        assert!(matches!(Query::parse(&unbound, &body), Err(Error::Denied)));
        let (_, next) = Query::parse(&subject, &body)
            .unwrap()
            .page("test", &subject, &entry, 5)
            .unwrap();
        body["cursor"] = json!(next);
        let page = Query::parse(&subject, &body).unwrap();
        assert_eq!(page.page("test", &subject, &entry, 5).unwrap().0, 2..4);
        assert_eq!(
            page.page("test", &identity("other"), &entry, 5),
            Err(Error::Conflict)
        );
        assert_eq!(
            page.page("other", &subject, &entry, 5),
            Err(Error::Conflict)
        );
        assert_eq!(page.page("test", &subject, &entry, 2), Err(Error::Conflict));
        assert_eq!(
            page.page("test", &subject, &Value::Null, 5),
            Err(Error::Conflict)
        );
        for (key, value) in [
            ("purpose", json!("BACKTEST")),
            ("limit", json!(1)),
            ("cursor", json!(format!("1.{}", "b".repeat(64)))),
        ] {
            let mut changed = body.clone();
            changed[key] = value;
            assert_eq!(
                Query::parse(&subject, &changed)
                    .unwrap()
                    .page("test", &subject, &entry, 5),
                Err(Error::Conflict)
            );
        }
        body["revision_fingerprint"] = json!("b".repeat(64));
        assert!(matches!(Query::parse(&subject, &body), Err(Error::Denied)));
        body["purpose"] = json!("BACKTEST");
        assert!(matches!(Query::parse(&unbound, &body), Err(Error::Denied)));
        assert_eq!(
            Query::parse(&subject, &body)
                .unwrap()
                .page("test", &subject, &entry, 5),
            Err(Error::Conflict)
        );
    }

    #[test]
    fn three_official_days_preserve_every_bar_across_pages() {
        let subject = identity("analyst");
        for perpetual in [false, true] {
            let days = research_days(perpetual);
            assert_eq!(days.len(), 3);
            for bars in days {
                assert_eq!(bars.len(), 1440);
                let instrument = bars[0].instrument_id().to_string();
                // 仅模拟目录身份与事实编号，价格、成交量与时间均取自 Binance 日档。
                let entry = json!({"instrument_id":instrument,"start":bars[0].bar_start().timestamp().total_nanoseconds().to_string()});
                let facts: Vec<_> = (0..bars.len()).map(|i| format!("{i:064x}")).collect();
                assert_eq!(items(&instrument, 1, &bars[..1], &[]), Err(Error::Corrupt));
                assert_eq!(
                    items("wrong", 1, &bars[..1], &facts[..1]),
                    Err(Error::Corrupt)
                );
                for purpose in ["RESEARCH", "BACKTEST"] {
                    let mut body = json!({"purpose":purpose,"revision_fingerprint":"a".repeat(64),"cursor":null,"limit":128});
                    let mut seen = 0;
                    loop {
                        let q = Query::parse(&subject, &body).unwrap();
                        let (range, next) = q.page("test", &subject, &entry, bars.len()).unwrap();
                        assert_eq!(range.start, seen);
                        assert_eq!(range.len(), if seen == 1408 { 32 } else { 128 });
                        let rows = items(
                            &instrument,
                            range.len(),
                            &bars[range.clone()],
                            &facts[range],
                        )
                        .unwrap();
                        for row in rows {
                            let original = bars[seen].to_record();
                            assert_eq!(row["fact_id"], facts[seen]);
                            assert_eq!(
                                row["open_ns"],
                                bars[seen]
                                    .bar_start()
                                    .timestamp()
                                    .total_nanoseconds()
                                    .to_string()
                            );
                            assert_eq!(
                                row["close_ns"],
                                bars[seen]
                                    .bar_end()
                                    .timestamp()
                                    .total_nanoseconds()
                                    .to_string()
                            );
                            for field in ["open", "high", "low", "close", "volume"] {
                                assert_eq!(row[field], original[field]["value"]);
                            }
                            seen += 1;
                        }
                        let Some(cursor) = next else {
                            break;
                        };
                        body["cursor"] = json!(cursor);
                    }
                    assert_eq!(seen, 1440);
                }
            }
        }
    }
}
